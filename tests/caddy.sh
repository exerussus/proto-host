#!/usr/bin/env bash
# Маршруты на настоящем Caddy: заголовки, кэш, перенаправления, модули, откат плохого конфига. Нужны root, curl и
# caddy в PATH (или CADDY=<путь>); занимает порты 80 и 8443. Обычный прогон без Caddy — tests/e2e.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
CADDY="${CADDY:-$(command -v caddy || true)}"
[ -x "$CADDY" ] || { echo "нет caddy — пропуск"; exit 0; }
[ "$(id -u)" = 0 ] || { echo "нужен root"; exit 1; }
cargo build --quiet --workspace
BIN="$PWD/target/debug"
T="$(mktemp -d)"
chmod 755 "$T"
export PROTOHOST_ROOT="$T/root" PH_CONFIG="$T/ph.json" XDG_DATA_HOME="$T/caddy" XDG_CONFIG_HOME="$T/caddy"
ADMIN=localhost:29998
PIDS=()
trap 'for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; rm -rf "$T"' EXIT
fail() { echo "ПРОВАЛ: $*"; tail -n 5 "$T/host.log" "$T/caddy.log" 2>/dev/null | cut -c1-600; exit 1; }
step() { echo; echo "== $*"; }
ph() { "$BIN/ph" "$@"; }

step "caddy и хост"
echo "{\"admin\":{\"listen\":\"$ADMIN\"}}" > "$T/first.json"
"$CADDY" run --config "$T/first.json" > "$T/caddy.log" 2>&1 & PIDS+=($!)
"$BIN/protohost" init --domain api.test >/dev/null
python3 - "$PROTOHOST_ROOT/host.json" "$ADMIN" <<'PY'
import json, sys
c = json.load(open(sys.argv[1])); c["listenPort"] = 25080; c["caddyAdmin"] = sys.argv[2]
json.dump(c, open(sys.argv[1], "w"))
PY
"$BIN/protohost" run > "$T/host.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 40); do [ -S "$PROTOHOST_ROOT/admin.sock" ] && break; sleep 0.25; done

M="$T/mod"; mkdir -p "$M/www"
echo '{"id":"api","name":"api","cmd":"run.py","memoryMb":64,"static":"www"}' > "$M/module.json"
cat > "$M/run.py" <<'PY'
#!/usr/bin/env python3
import http.server, os
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b = f"{self.path} prefix={self.headers.get('X-Forwarded-Prefix')}".encode()
        self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["PROTO_PORT"])), H).serve_forever()
PY
chmod +x "$M/run.py"
S="$T/site"; mkdir -p "$S/Build" "$S/assets" "$S/files"
H=0123456789abcdef0123456789abcdef
# console.log("unity"); 20 раз, сжато brotli
BR64=G6MB+J0HNi7Uu5E7TrxO2WGr0yIoaXnK7S1dzuiqEAaLBF68JGmyHgQ=
echo "$BR64" | base64 -d | tee "$S/Build/$H.framework.js.br" "$S/Build/$H.wasm.br" "$S/Build/$H.data.br" "$S/Build/game.symbols.json.br" > "$M/www/x.wasm.br"
python3 -c "print('var a=1;' * 300)" | tee "$S/Build/$H.loader.js" "$S/assets/app.1a2b3c4d.js" "$S/plain.js" | gzip -9 | tee "$S/Build/old.wasm.gz" "$S/files/data.json.gz" > "$S/files/backup.tar.gz"
echo '<h1>игра</h1>' > "$S/index.html"; echo '<h1>нет такой</h1>' > "$S/404.html"
echo '{"redirects":[{"from":"/old","to":"/"}],"headers":{"X-Json":"{\"a\":1}"}}' > "$S/proto-site.json"
ph deploy api "$M" >/dev/null
ph site publish game "$S" >/dev/null
ph site publish bare "$S" >/dev/null
ph site domain game game.test >/dev/null
ph site alias game www.game.test >/dev/null
ph site route game /api api >/dev/null
sleep 2
grep -q '"/s/game/\*"' <(curl -fsS --noproxy '*' "http://$ADMIN/config/") || fail "Caddy не принял конфиг хоста"

# сертификаты — от своего центра Caddy: домены выдуманные. Остальное — ровно то, что построил хост
load() {
  python3 - "$PROTOHOST_ROOT/caddy.json" "$T/local.json" <<'PY'
import json, sys
c = json.load(open(sys.argv[1]))
c["apps"].setdefault("tls", {})["automation"] = {"policies": [{"issuers": [{"module": "internal"}]}]}
c["apps"]["pki"] = {"certificate_authorities": {"local": {"install_trust": False}}}
json.dump(c, open(sys.argv[2], "w"))
PY
  curl -fsS --noproxy '*' -H 'Content-Type: application/json' --data-binary "@$T/local.json" "http://$ADMIN/load" || fail "Caddy не принял конфиг"
  sleep 2
}
load

R=(); for d in api.test game.test www.game.test; do R+=(--resolve "$d:8443:127.0.0.1"); done
get() { curl -sk --noproxy '*' --max-time 10 "${R[@]}" -D "$T/h" -o "$T/b" "$@" "https://$URL" || fail "нет ответа: $URL"; }
# адрес, затем ожидания: «заголовок: значение» есть, «!заголовок» нет, число — код
want() {
  URL="$1"; shift
  get "${OPT[@]}"
  local w
  for w in "$@"; do
    case "$w" in
      [0-9][0-9][0-9]) grep -q "^HTTP/[0-9.]* $w" "$T/h" ;;
      !*) ! grep -qi "^${w#!}:" "$T/h" ;;
      *) grep -qiF "$w" "$T/h" ;;
    esac || fail "$URL: ждали «$w»: $(tr -d '\r' < "$T/h" | paste -sd'|')"
  done
  echo "ок $URL"
}
OPT=(-H 'Accept-Encoding: gzip, br, zstd')
YEAR='max-age=31536000, immutable'

step "сборка Unity"
B="game.test:8443/Build"
want "$B/$H.framework.js.br" 200 'content-encoding: br' 'content-type: application/javascript' "$YEAR" 'x-content-type-options: nosniff'
[ "$(base64 -w0 "$T/b")" = "$BR64" ] || fail "файл сжат второй раз или изменён"
want "$B/$H.wasm.br" 200 'content-encoding: br' 'content-type: application/wasm' "$YEAR"
want "$B/$H.data.br" 200 'content-encoding: br' 'content-type: application/octet-stream' "$YEAR"
want "$B/game.symbols.json.br" 200 'content-encoding: br' 'content-type: application/json' 'cache-control: no-cache'
want "$B/old.wasm.gz" 200 'content-encoding: gzip' 'content-type: application/wasm' 'cache-control: no-cache'
want "$B/$H.loader.js" 200 'javascript' "$YEAR"
want "$B/fedcba9876543210fedcba9876543210.data.br" 404 '!content-encoding' 'cache-control: no-cache'
want "api.test:8443/m/api/www/x.wasm.br" 200 'content-encoding: br' 'content-type: application/wasm'

step "остальные файлы сайта"
want game.test:8443/files/backup.tar.gz 200 '!content-encoding'
want game.test:8443/files/data.json.gz 200 '!content-encoding'
want game.test:8443/ 200 'text/html' 'cache-control: no-cache' 'x-json: {"a":1}' 'x-frame-options: SAMEORIGIN'
want game.test:8443/assets/app.1a2b3c4d.js 200 "$YEAR" 'content-encoding:'
want game.test:8443/plain.js 200 'cache-control: no-cache' 'content-encoding:'
want game.test:8443/none 404 'text/html'
want game.test:8443/old 308 'location: /'
for p in '/%7Benv.HOME%7D' '/..%2f..%2f..%2fhost.json' '/.%2e/.%2e/host.json' '/proto-site.json'; do OPT+=(--path-as-is); want "game.test:8443$p" 404; done
OPT=()
want game.test:8443/plain.js 200 '!content-encoding'
ETAG="$(tr -d '\r' < "$T/h" | sed -n 's/^etag: //Ip')"
OPT=(-H "If-None-Match: $ETAG")
want game.test:8443/plain.js 304
OPT=()

step "адреса"
want www.game.test:8443/a?b=1 308 'location: https://game.test:8443/a?b=1'
want api.test:8443/s/game/Build/x?y=1 308 'location: https://game.test:8443/Build/x?y=1'
want api.test:8443/s/bare/ 404
want api.test:8443/healthz 200
want game.test:8443/api/x?q=1 200; grep -q '^/api/x?q=1 prefix=None' "$T/b" || fail "путь к модулю: $(cat "$T/b")"
OPT=(-H 'X-Forwarded-Prefix: /evil')
want game.test:8443/api/x 200; grep -q 'prefix=None' "$T/b" || fail "чужой X-Forwarded-Prefix прошёл"
want api.test:8443/m/api/y 200; grep -q '^/y prefix=/m/api$' "$T/b" || fail "адрес модуля: $(cat "$T/b")"
OPT=()
ph off api >/dev/null; sleep 1; load
want game.test:8443/api/x 503 'cache-control: no-store'
want api.test:8443/m/api/y 503
want game.test:8443/ 200

echo
echo "ВСЁ ПРОШЛО"
