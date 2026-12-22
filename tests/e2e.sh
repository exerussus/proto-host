#!/usr/bin/env bash
# Сквозная проверка хоста и ph на Linux (WSL или сервер для тестов), от root — так проверяется и изоляция модулей.
# Caddy не нужен: маршруты проверяются по caddy.json, модуль — напрямую по его порту.
#   sudo tests/e2e.sh            (из корня репозитория; нужны cargo и python3)
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --offline -q -p protohost -p ph -p echo-rs 2>/dev/null || cargo build -q -p protohost -p ph -p echo-rs
BIN="$PWD/target/debug"
T="$(mktemp -d /tmp/ph-e2e.XXXX)"; chmod 711 "$T"   # как /var/lib: модулям можно пройти к своим папкам
export PROTOHOST_ROOT="$T/data" PH_CONFIG="$T/ph.json"
PORT=5180
HOST_PID=""
cleanup() { [ -n "$HOST_PID" ] && kill "$HOST_PID" 2>/dev/null; wait 2>/dev/null || true; }
trap cleanup EXIT

step() { printf '\n== %s\n' "$*"; }
fail() { printf '\nПРОВАЛ: %s\n' "$*" >&2; echo "--- лог хоста"; tail -n 40 "$T/host.log" >&2 || true; exit 1; }
ph() { "$BIN/ph" "$@"; }
grep_q() { grep "$@" >/dev/null; }
# команда должна упасть с текстом $1; иначе — провал $2
expect_fail() { local want="$1" why="$2"; shift 2; local out; if out="$("$@" 2>&1)"; then fail "$why"; fi; echo "$out" | grep_q -- "$want" || fail "$why: $out"; }
js() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
http_get() { python3 - "$1" <<'PY'
import sys, urllib.request
try:
    with urllib.request.urlopen(sys.argv[1], timeout=5) as r: print(r.status); print(r.read().decode(errors="replace"))
except Exception as e: print("ERR", e)
PY
}
wait_running() {
  for _ in $(seq 1 40); do
    s="$(ph status --json | js "[m['state'] for m in d['modules'] if m['id']=='$1'][0]")"
    [ "$s" = running ] && return 0; sleep 0.25
  done
  fail "модуль $1 не запустился (состояние $s)"
}

step "init"
INIT="$("$BIN/protohost" init --domain api.test)"
KEY="$(echo "$INIT" | sed -n 's/^ADMIN_KEY=//p')"
[ -n "$KEY" ] || fail "init не выдал ключ"
python3 - "$PROTOHOST_ROOT/host.json" "$PORT" <<'PY'
import json, sys
p = sys.argv[1]; c = json.load(open(p))
c["listenPort"] = int(sys.argv[2]); c["caddyAdmin"] = "localhost:29999"
json.dump(c, open(p, "w"), indent=2)
PY

step "запуск хоста"
"$BIN/protohost" run > "$T/host.log" 2>&1 &
HOST_PID=$!
for _ in $(seq 1 40); do [ -S "$PROTOHOST_ROOT/admin.sock" ] && break; sleep 0.25; done
[ -S "$PROTOHOST_ROOT/admin.sock" ] || fail "нет админ-сокета"
[ "$(stat -c %a "$PROTOHOST_ROOT/admin.sock")" = 600 ] || fail "сокет доступен не только владельцу"
http_get "http://127.0.0.1:$PORT/healthz" | grep_q '^200' || fail "/healthz"

step "ph на самом сервере: без входа, прямо в сокет"
PH_CONFIG="$T/empty.json" "$BIN/ph" status | grep_q 'модулей нет' || fail "ph на сервере без профиля"

step "ph по HTTP с ключом (как прежний ph login)"
ph login "http://127.0.0.1:$PORT" "$KEY" --name old | grep_q 'на связи' || fail "login"
ph status | grep_q 'модулей нет' || fail "status по ключу"
expect_fail '401' "чужой ключ принят" "$BIN/ph" login "http://127.0.0.1:$PORT" PHK-wrong --name bad

step "ph через ssh (подставной ssh запускает protohost api здесь же)"
cat > "$T/fake-ssh" <<SH
#!/bin/sh
# последние аргументы: <цель> protohost api
exec "$BIN/protohost" api
SH
chmod +x "$T/fake-ssh"
export PH_SSH="$T/fake-ssh"
ph connect s1 root@203.0.113.5 | grep_q 'на связи' || fail "connect"
ph profiles | grep_q '^\* s1' || fail "текущий сервер не s1"
python3 -c "import json;c=json.load(open('$PH_CONFIG'));assert c['server']=='' or 'server' not in c" 2>/dev/null || true

step "модуль: выкатка"
MOD="$T/echo"
mkdir -p "$MOD"
cat > "$MOD/module.json" <<'J'
{ "id": "", "name": "Эхо", "cmd": "run.sh", "memoryMb": 128, "static": "www" }
J
cat > "$MOD/run.sh" <<'SH'
#!/bin/sh
echo "старт $PROTO_MODULE порт $PROTO_PORT секрет ${GREETING:-нет}"
echo "привет" > "$PROTO_DATA/hello.txt"
id -un > "$PROTO_DATA/whoami.txt"
[ -n "${CHILD:-}" ] && { (trap '' TERM; exec sleep 98765) & (setsid sh -c "trap '' TERM; exec sleep 98765" &) ; }
[ -n "${CRASH:-}" ] && { echo "падаю"; exit 3; }
[ -n "${HOG:-}" ] && exec python3 -c "import time; b = bytearray(300 * 1024 * 1024); time.sleep(600)"
exec python3 -m http.server "$PROTO_PORT" --bind 127.0.0.1 --directory "$PROTO_DATA"
SH
mkdir -p "$MOD/www" && echo '<h1>www</h1>' > "$MOD/www/index.html"
OUT="$(ph deploy echo "$MOD" 2>&1)" || fail "deploy: $OUT"; echo "$OUT"
wait_running echo
MPORT="$(ph status --json | js "[m for m in d['modules'] if m['id']=='echo'][0]['url']" >/dev/null; python3 -c "import json;print(json.load(open('$PROTOHOST_ROOT/modules/echo/state.json'))['port'])")"
sleep 1
http_get "http://127.0.0.1:$MPORT/hello.txt" | grep_q 'привет' || fail "модуль не отвечает на своём порту"

step "изоляция: модуль под своим пользователем, чужое ему недоступно"
[ "$(cat "$PROTOHOST_ROOT/modules/echo/data/whoami.txt")" = ph-echo ] || fail "модуль не под ph-echo"
[ "$(stat -c %U "$PROTOHOST_ROOT/modules/echo/data")" = ph-echo ] || fail "данные не принадлежат модулю"
[ "$(stat -c %a "$PROTOHOST_ROOT/modules/echo/data")" = 700 ] || fail "данные доступны другим"
if runuser -u ph-echo -- cat "$PROTOHOST_ROOT/host.json" >/dev/null 2>&1; then fail "модуль читает host.json"; fi
[ "$(stat -c %a "$PROTOHOST_ROOT/modules/echo/releases/1/www/index.html")" = 644 ] || fail "статика не читается Caddy"

step "маршруты Caddy"
python3 - "$PROTOHOST_ROOT/caddy.json" "$MPORT" <<'PY' || fail "caddy.json"
import json, sys
c = json.load(open(sys.argv[1])); t = json.dumps(c)
assert '"/m/echo/*"' in t and '"/m/echo/www/*"' in t, "нет маршрутов модуля"
assert f'"127.0.0.1:{sys.argv[2]}"' in t, "нет порта модуля"
assert '"api.test"' in t
PY
ph status --json >/dev/null
"$BIN/ph" -s s1 status --json | js "d['modules'][0]['id']" | grep_q echo || fail "-s s1"

step "секреты"
ph secret echo GREETING=здравствуй | grep_q 'GREETING' || fail "secret set"
wait_running echo; sleep 0.5
ph logs echo 50 | grep_q 'секрет здравствуй' || fail "секрет не дошёл до модуля"
expect_fail 'имя секрета' "PROTO_ принят" "$BIN/ph" secret echo PROTO_X=1
[ "$(stat -c %a "$PROTOHOST_ROOT/modules/echo/secrets.json")" = 600 ] || fail "secrets.json открыт"

step "свои домены"
ph domain echo echo.example.com | grep_q 'echo.example.com:8443' || fail "domain add"
grep -q '"echo.example.com"' "$PROTOHOST_ROOT/caddy.json" || fail "домен не в caddy.json"
expect_fail 'адрес самого хоста' "домен хоста принят" "$BIN/ph" domain echo api.test
ph domain echo --remove echo.example.com >/dev/null
grep -q '"echo.example.com"' "$PROTOHOST_ROOT/caddy.json" && fail "домен не снят"

step "бэкап и восстановление"
ph backup echo "$T/b.zip" | grep_q 'сохранено' || fail "backup"
python3 -c "import zipfile;n=zipfile.ZipFile('$T/b.zip').namelist();assert 'hello.txt' in n,n" || fail "в бэкапе нет данных"
echo "испорчено" > "$PROTOHOST_ROOT/modules/echo/data/hello.txt"
rm -rf "$PROTOHOST_ROOT/trash"   # корзину могли удалить ради места
expect_fail 'нужен --yes' "restore --json без --yes" "$BIN/ph" --json restore echo "$T/b.zip"
ph restore echo "$T/b.zip" --yes | grep_q 'работает' || fail "restore"
grep -q 'привет' "$PROTOHOST_ROOT/modules/echo/data/hello.txt" || fail "данные не восстановлены"
ls "$PROTOHOST_ROOT/trash" | grep_q 'echo-data-' || fail "прежние данные не в корзине"

step "второй выпуск и откат"
ph deploy echo "$MOD" | grep_q 'выпуск 2' || fail "deploy 2"
ph rollback echo | grep_q 'выпуск 1' || fail "rollback"

[ -d "$PROTOHOST_ROOT/modules/echo/releases/2" ] || fail "откат удалил выпуск"

step "потомки модуля не переживают остановку"
ph secret echo CHILD=1 >/dev/null; wait_running echo; sleep 0.5
pgrep -u ph-echo -f 'sleep 98765' >/dev/null || fail "потомки не запустились"
ph off echo >/dev/null
ALIVE="$(ps -u ph-echo -o stat=,args= | grep -v '^Z' || true)"
[ -z "$ALIVE" ] || fail "после off живы процессы модуля: $ALIVE"
ph secret echo CHILD= >/dev/null; ph on echo >/dev/null; wait_running echo

step "остановка: каждый процесс получает просьбу завершиться один раз и успевает дописать"
SAVE="$T/saver"; mkdir -p "$SAVE"
echo '{"id":"saver","name":"saver","cmd":"run.sh","memoryMb":64}' > "$SAVE/module.json"
cat > "$SAVE/run.sh" <<'SH'
#!/bin/sh
save='import os,signal,sys,time
def f(*a):
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    time.sleep(1); open(os.environ["PROTO_DATA"]+"/"+sys.argv[1],"w").write("ok"); sys.exit()
signal.signal(signal.SIGTERM,f)
open(os.environ["PROTO_DATA"]+"/ready-"+sys.argv[1],"w").close()
while True: time.sleep(5)'
setsid python3 -c "$save" own &
python3 -c "$save" same &
wait
SH
chmod +x "$SAVE/run.sh"
ph deploy saver "$SAVE" >/dev/null
D="$PROTOHOST_ROOT/modules/saver/data"
for _ in $(seq 1 40); do [ -e "$D/ready-own" ] && [ -e "$D/ready-same" ] && break; sleep 0.25; done
ph off saver >/dev/null
[ -e "$D/same" ] || fail "потомок из той же группы не успел сохраниться"
[ -e "$D/own" ] || fail "потомок из своей группы не успел сохраниться"
ph remove saver --yes >/dev/null

step "ссылки в данных и кэше модуля не уводят root наружу"
mkdir -p "$T/foreign" && echo тайна > "$T/foreign/key" && chmod 600 "$T/foreign/key"
ln -s "$T/foreign" "$PROTOHOST_ROOT/modules/echo/cache/link"; ln -s "$T/foreign/key" "$PROTOHOST_ROOT/modules/echo/data/link"
chown root:root "$PROTOHOST_ROOT/modules/echo/cache"
ph restart echo >/dev/null; wait_running echo
[ "$(stat -c %U "$T/foreign")$(stat -c %U "$T/foreign/key")" = rootroot ] || fail "chown вышел за папку модуля"
[ "$(stat -c %U "$PROTOHOST_ROOT/modules/echo/cache")" = ph-echo ] || fail "кэш не отдан модулю"
ph backup echo "$T/b2.zip" >/dev/null
python3 -c "import zipfile;z=zipfile.ZipFile('$T/b2.zip');assert 'link' not in z.namelist()" || fail "ссылка попала в бэкап"
[ -z "$(ls -A "$PROTOHOST_ROOT/incoming")" ] || fail "в incoming остались файлы"

step "падения: перезапуск с задержкой"
ph secret echo CRASH=1 >/dev/null
sleep 4
R="$(ph status --json | js "[m['restarts'] for m in d['modules'] if m['id']=='echo'][0]")"
[ "$R" -ge 2 ] || fail "нет перезапусков после падений ($R)"
ph status | grep_q 'последняя ошибка: процесс завершился с кодом 3' || fail "нет причины падения"
ph secret echo CRASH= >/dev/null
wait_running echo

step "лимит памяти (без cgroup — замером раз в 5 с)"
ph secret echo HOG=1 >/dev/null
for _ in $(seq 1 30); do
  ph status | grep_q 'последняя ошибка: превышен лимит памяти' && break; sleep 0.5
done
ph status | grep_q 'последняя ошибка: превышен лимит памяти' || fail "лимит памяти не сработал"
ph secret echo HOG= >/dev/null
wait_running echo

step "испорченный host.json не заменяется настройками по умолчанию"
cp "$PROTOHOST_ROOT/host.json" "$T/host.bak"; echo '{ испорчен' > "$PROTOHOST_ROOT/host.json"
if "$BIN/protohost" init --domain api.test >/dev/null 2>&1; then fail "init принял испорченный host.json"; fi
grep -q 'испорчен' "$PROTOHOST_ROOT/host.json" || fail "init переписал host.json"
cat "$T/host.bak" > "$PROTOHOST_ROOT/host.json"

step "самообновление вне /opt/proto-host отклоняется"
mkdir -p "$T/upd" && cp "$BIN/protohost" "$BIN/ph" "$T/upd/"
expect_fail 'не из /opt/proto-host/releases' "самообновление вне выпусков" "$BIN/ph" self-update "$T/upd"

step "сайт: публикация, повтор без изменений, релизы"
SITE="$T/site"
mkdir -p "$SITE/assets"
echo '<h1>главная</h1>' > "$SITE/index.html"
echo '<h1>нет такой</h1>' > "$SITE/404.html"
python3 -c "print('console.log(1);' * 200)" > "$SITE/assets/app.1a2b3c4d.js"
echo '{ "redirects": [{ "from": "/old", "to": "/" }], "headers": { "X-Site": "land" } }' > "$SITE/proto-site.json"
OUT="$(ph site publish land "$SITE")" || fail "site publish: $OUT"; echo "$OUT"
echo "$OUT" | grep_q 'релиз 1: файлов 4' || fail "первая публикация"
echo "$OUT" | grep_q 'отправлено 4' || fail "отправлено не 4"
OUT="$(ph site publish land "$SITE")"; echo "$OUT" | grep_q 'отправлено 0 ' || fail "повтор отправил файлы: $OUT"
R2="$PROTOHOST_ROOT/sites/land/releases/2"
[ -f "$R2/index.html" ] && [ -f "$R2/assets/app.1a2b3c4d.js.gz" ] || fail "в релизе нет файлов или сжатой копии"
[ -e "$R2/proto-site.json" ] && fail "proto-site.json попал на сайт"
[ "$(stat -c %h "$R2/index.html")" -ge 3 ] || fail "релизы не делят файлы (нет жёстких ссылок)"
[ "$(stat -c %a "$R2/index.html")" = 644 ] && [ "$(stat -c %a "$R2/assets")" = 755 ] || fail "права релиза"
python3 - "$PROTOHOST_ROOT/caddy.json" "$R2" <<'PY' || fail "сайт в caddy.json"
import json, sys
t = json.dumps(json.load(open(sys.argv[1])), ensure_ascii=False)
assert '"/s/land/*"' in t and "у сайта нет домена" in t and sys.argv[2] not in t
PY
echo "$OUT" | grep_q 'ph site domain land' || fail "сайт без домена: нет подсказки"
echo '<h1>главная 2</h1>' > "$SITE/index.html"
ph site publish land "$SITE" | grep_q 'релиз 3: .*отправлено 1 ' || fail "изменённый файл"
mkdir -p "$T/site-add/v2" && echo v2 > "$T/site-add/v2/index.html"
ph site publish land "$T/site-add" --add | grep_q 'релиз 4: файлов 1' || fail "--add"
[ -f "$PROTOHOST_ROOT/sites/land/releases/4/index.html" ] && [ -f "$PROTOHOST_ROOT/sites/land/releases/4/v2/index.html" ] || fail "--add удалил старое"
ph site rollback land | grep_q 'релиз 3' || fail "site rollback"
ph site rollback land 1 | grep_q 'релиз 1' || fail "site rollback 1"

step "сайт: домены, путь к модулю, конфликты"
ph site domain land land.example.com | grep_q 'land.example.com:8443' || fail "site domain"
ph site alias land www.land.example.com | grep_q 'www.land.example.com → land.example.com' || fail "site alias"
expect_fail 'уже занят: сайт land' "домен сайта отдан модулю" "$BIN/ph" domain echo land.example.com
ph site route land /api echo | grep_q '/api → модуль echo' || fail "site route"
expect_fail 'модуля nope нет' "путь к несуществующему модулю" "$BIN/ph" site route land /x nope
python3 - "$PROTOHOST_ROOT/caddy.json" "$MPORT" <<'PY' || fail "домены сайта в caddy.json"
import json, sys
c = json.load(open(sys.argv[1])); routes = c["apps"]["http"]["servers"]["proto-host"]["routes"]
hosts = [r["match"][0]["host"] for r in routes if "match" in r and "host" in r["match"][0]]
t = json.dumps(c)
assert '/releases/1' in t and '"X-Site"' in t and '"/old"' in t and '"/404.html"' in t
assert ["land.example.com"] in hosts and ["www.land.example.com"] in hosts, hosts
assert f'127.0.0.1:{sys.argv[2]}' in json.dumps(routes[[h for h in hosts].index(["land.example.com"])])
PY

step "сайт: публикация по ключу без доступа к серверу"
KEYOUT="$(ph site key land new ci)"; SKEY="$(echo "$KEYOUT" | tail -n 1 | tr -d ' ')"
[ "${SKEY#PHS-}" != "$SKEY" ] || fail "ключ сайта: $KEYOUT"
echo '<h1>по ключу</h1>' > "$SITE/index.html"
PH_CONFIG="$T/nobody.json" "$BIN/ph" site publish land "$SITE" --key "$SKEY" --url "http://127.0.0.1:$PORT" | grep_q 'отправлено 1 ' || fail "публикация по ключу"
ph site status land | grep_q '(ci)' || fail "автор публикации не записан"
expect_fail '401' "чужой ключ сайта принят" env PH_CONFIG="$T/nobody.json" "$BIN/ph" site publish land "$SITE" --key PHS-wrong --url "http://127.0.0.1:$PORT"
ph site key land revoke ci >/dev/null
expect_fail '401' "отозванный ключ работает" env PH_CONFIG="$T/nobody.json" "$BIN/ph" site publish land "$SITE" --key "$SKEY" --url "http://127.0.0.1:$PORT"

step "сайт: выгрузка и удаление"
ph site download land "$T/site.zip" | grep_q 'сохранено' || fail "site download"
python3 -c "import zipfile;n=zipfile.ZipFile('$T/site.zip').namelist();assert 'index.html' in n and 'proto-site.json' in n,n" || fail "в выгрузке не всё"
for i in 1 2 3 4 5; do echo "v$i" > "$SITE/index.html"; ph site publish land "$SITE" >/dev/null; done
[ "$(ls "$PROTOHOST_ROOT/sites/land/releases" | grep -c '\.json$')" = 5 ] || fail "хранится не 5 релизов"
[ "$(ls "$PROTOHOST_ROOT/sites/land/blobs" | grep -vc '\.gz$')" -le 9 ] || fail "старые файлы не убраны"
ph site remove land --yes | grep_q 'удалён' || fail "site remove"
grep_q '"/s/land/\*"' "$PROTOHOST_ROOT/caddy.json" && fail "удалённый сайт в маршрутах"

step "выкл/вкл и удаление"
ph off echo | grep_q 'остановлен' || fail "off"
python3 - "$PROTOHOST_ROOT/caddy.json" "$MPORT" <<'PY' || fail "выключенный модуль: нужен ответ 503"
import json, sys
t = json.dumps(json.load(open(sys.argv[1])))
assert '"/m/echo/*"' in t and '"status_code": 503' in t and f'127.0.0.1:{sys.argv[2]}' not in t
PY
ph on echo >/dev/null; wait_running echo
ph remove echo --yes | grep_q 'удалён' || fail "remove"
ls "$PROTOHOST_ROOT/trash" | grep_q '^echo-2' || fail "модуль не в корзине"

step "серверы: доступ по ключу за один шаг (ph server add)"
export DECK_SSH_DIR="$T/sshdir" DECK_CONFIG="$T/deck.json"
mkdir -p "$DECK_SSH_DIR"
echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTests deck@test' > "$DECK_SSH_DIR/id_ed25519.pub"
touch "$DECK_SSH_DIR/id_ed25519"
cat > "$T/deck-ssh" <<SH
#!/bin/bash
# подставной ssh: «сервер» — эта же машина; вход по ключу работает после установки ключа
export PATH="$BIN:\$PATH"
args=("\$@"); n=\${#args[@]}
[ "\${args[n-2]}" = protohost ] && [ "\${args[n-1]}" = api ] && exec protohost api
cmd="\${args[n-1]}"
case "\$cmd" in
  *DECK_KEY_OK*) touch "$T/key-installed"; bash -c "\$cmd" >/dev/null; echo DECK_KEY_OK ;;
  true) [ -f "$T/key-installed" ] || { echo 'root@x: Permission denied (publickey,password).' >&2; exit 255; } ;;
  *) [ -f "$T/key-installed" ] || exit 255; exec bash -c "\$cmd" ;;
esac
SH
chmod +x "$T/deck-ssh"
export DECK_SSH="$T/deck-ssh"
HOME_BAK="$HOME"; export HOME="$T/home"; mkdir -p "$HOME"
OUT="$(ph server add s9 203.0.113.9 --domain api.test 2>&1)" || fail "server add: $OUT"
echo "$OUT"
echo "$OUT" | grep_q 'вход по ключу работает: ssh s9' || fail "ключ не установлен"
echo "$OUT" | grep_q 'профиль ph «s9»' || fail "профиль ph не создан"
grep_q -- "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTests deck@test" "$HOME/.ssh/authorized_keys" || fail "ключ не в authorized_keys"
grep_q '^Host s9$' "$DECK_SSH_DIR/config" && grep_q 'HostName 203.0.113.9' "$DECK_SSH_DIR/config" || fail "алиас ssh"
OUT="$(ph server add s9 203.0.113.9 2>&1)"; echo "$OUT" | grep_q 'ключ уже работает' || fail "повтор add: $OUT"
[ "$(grep -c '^Host s9$' "$DECK_SSH_DIR/config")" = 1 ] || fail "алиас задвоился"
grep_q 'proto-host' "$DECK_CONFIG" || fail "набор proto-host не добавлен"
ph -s s9 status | grep_q 'api.test' || fail "ph -s s9"
ph server actions s9 | grep_q 'restart-host' || fail "кнопки proto-host"
OUT="$(ph server action s9 state 2>&1 || true)"; echo "$OUT" | grep_q 'load average' || fail "кнопка «Состояние»: $OUT"
expect_fail 'отменено' "опасная кнопка без подтверждения" bash -c "echo нет | '$BIN/ph' server action s9 reboot"
echo 'echo "свой рецепт: $1"; echo RESULT=ok' > "$T/my.sh"
python3 - "$DECK_CONFIG" <<'PY'
import json, sys
p = sys.argv[1]; c = json.load(open(p))
c["recipes"] = [{"id": "my", "title": "Мой", "script": "my.sh", "sets": ["mine"]}]
json.dump(c, open(p, "w"), ensure_ascii=False, indent=2)
PY
ph server setup s9 my привет | grep_q 'свой рецепт: привет' || fail "свой рецепт"
grep_q '"mine"' "$DECK_CONFIG" || fail "набор после рецепта"
ph server remove s9 >/dev/null && ! grep_q '^Host s9$' "$DECK_SSH_DIR/config" || fail "server remove"
export HOME="$HOME_BAK"

step "модуль на Rust (SDK proto-module) под хостом"
RS="$T/echo-rs"; mkdir -p "$RS"
cp "$BIN/echo-rs" "$RS/" && cp samples/echo-rs/module.json "$RS/"
ph -s s1 deploy echo-rs "$RS" >/dev/null || fail "deploy echo-rs"
wait_running echo-rs
RPORT="$(python3 -c "import json;print(json.load(open('$PROTOHOST_ROOT/modules/echo-rs/state.json'))['port'])")"
python3 - "$RPORT" <<'PY' || fail "Rust-модуль: вход и ключ-значение"
import json, sys, time, urllib.request
base = f"http://127.0.0.1:{sys.argv[1]}"
def req(method, path, body=None, token=None):
    r = urllib.request.Request(base + path, method=method, data=body.encode() if body is not None else None)
    r.add_header("Content-Type", "application/json")
    if token: r.add_header("Authorization", "Bearer " + token)
    with urllib.request.urlopen(r, timeout=5) as resp: return resp.status, resp.read().decode()
for _ in range(40):
    try: req("GET", "/"); break
    except Exception: time.sleep(0.25)
st, body = req("POST", "/auth/anon", json.dumps({"deviceId": "e2e-device-0123456789"}))
tok = json.loads(body)["token"]
assert req("PUT", "/kv/me/save", '{"a":1}', tok)[0] == 204
assert req("GET", "/kv/me/save", token=tok)[1] == '{"a":1}'
assert req("POST", "/echo", "эхо", tok)[1].endswith(": эхо")
PY
[ -f "$PROTOHOST_ROOT/modules/echo-rs/data/module.db" ] || fail "база Rust-модуля не в PROTO_DATA"

step "подстановки Caddy и незнакомые ключи"
EVIL="$T/evil"; mkdir -p "$EVIL"; echo x > "$EVIL/index.html"
echo '{ "headers": { "X-Key": "{file./etc/passwd}" } }' > "$EVIL/proto-site.json"
expect_fail 'подстановки' "подстановка в настройках сайта принята" "$BIN/ph" site publish evil "$EVIL"
rm "$EVIL/proto-site.json"
expect_fail 'незнакомый ключ' "опечатка в ключе не замечена" "$BIN/ph" site publish evil "$EVIL" --ad
expect_fail 'открытым текстом' "ключ ушёл бы по http" "$BIN/ph" login http://203.0.113.1 PHK-x --name bad

step "профили"
ph use old >/dev/null && ph status | grep_q 'echo-rs' || fail "use old"
# прежний формат с открытым ключом: первая же команда переносит его в профиль
echo "{\"server\":\"http://127.0.0.1:$PORT\",\"key\":\"$KEY\"}" > "$T/legacy.json"
PH_CONFIG="$T/legacy.json" "$BIN/ph" status | grep_q 'echo-rs' || fail "прежний ph.json не читается"
python3 -c "import json;d=json.load(open('$T/legacy.json'));assert 'key' not in d and d['profiles']['main']['key'],d" || fail "открытый ключ остался в ph.json"
ph forget old >/dev/null && ph profiles | grep_q 's1' || fail "forget"

printf '\nВСЁ ПРОШЛО\n'
