#!/usr/bin/env bash
# Установка или обновление proto-host 1.x на Ubuntu/Debian (от root):
#   curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh | bash -s -- api.example.com
#   … | bash -s -- api.example.com --port 443          публичный порт (по умолчанию 8443)
#   … | bash -s -- api.example.com --archive <путь|URL>  своя сборка proto-host-linux-x64.tar.gz
#   … | bash -s -- api.example.com --skip-dns          не сверять адрес домена (плавающий IP, прокси перед сервером)
# Повторный запуск безопасен: обновляет хост; данные, модули, сайты и админ-ключ сохраняются. Не поднялась новая
# версия — возвращается прежняя. Caddy ставится проверенной версии CADDY_VERSION; уже
# стоящий заменяется, только если он старше нужного (PROTOHOST_UPDATE_CADDY=1 — всегда).
# В конце печатается машиночитаемая строка RESULT=ok|… (по ней работает Deck).
set -euo pipefail
export LC_ALL=C.UTF-8 LANGUAGE=

# всё — в функции: оборванная загрузка скрипта не выполнится наполовину
main() {
DOMAIN=""
SKIP_DNS=0
PORT="${PROTOHOST_PORT:-}"
ARCHIVE="https://github.com/${PROTOHOST_REPO:-exerussus/proto-host}/releases/latest/download/proto-host-linux-x64.tar.gz"
while [ $# -gt 0 ]; do
  case "$1" in
    --port) PORT="$2"; shift 2 ;;
    --archive) ARCHIVE="$2"; shift 2 ;;
    --skip-dns) SKIP_DNS=1; shift ;;
    -*) echo "неизвестный ключ $1" >&2; exit 2 ;;
    *) DOMAIN="$1"; shift ;;
  esac
done

CADDY_VERSION=2.11.7
BASE=/opt/proto-host
DATA=/var/lib/proto-host
say() { printf '\n== %s\n' "$*"; }
die() { printf '\nОШИБКА: %s\n' "$*" >&2; echo "RESULT=error"; exit 1; }

[ -n "$DOMAIN" ] || die "укажите домен: install.sh api.example.com [--port 443]"
[ "$(id -u)" = 0 ] || die "нужен root"
command -v curl >/dev/null || { apt-get update -qq && apt-get install -y -qq curl; }

# порт: явный, иначе прежний из host.json, иначе 8443
if [ -z "$PORT" ] && [ -f "$DATA/host.json" ]; then
  PORT="$(sed -n 's/.*"publicPort": *\([0-9]*\).*/\1/p' "$DATA/host.json" | head -n 1)"
fi
PORT="${PORT:-8443}"

# обновление под тем же доменом: он уже работает (возможно, за прокси) — расхождение только сообщается
dns_problem() {
  if grep -qsF "\"domain\": \"$DOMAIN\"" "$DATA/host.json"; then echo "ВНИМАНИЕ: $1"; else die "$1"; fi
}

say "Проверяю домен $DOMAIN"
MY_IP="$(curl -4 -fsS --max-time 10 https://ifconfig.me || true)"
if [ "$SKIP_DNS" = 0 ]; then
  # своё имя сервер часто находит в /etc/hosts как 127.0.1.1 — это не адрес из DNS
  ALL_IP="$(getent ahostsv4 "$DOMAIN" | awk '{print $1}' | sort -u || true)"
  DNS_IP="$(echo "$ALL_IP" | grep -v '^127\.' || true)"
  if [ -n "$DNS_IP" ]; then
    if [ -n "$MY_IP" ] && ! echo "$DNS_IP" | grep -xF "$MY_IP" >/dev/null; then
      dns_problem "домен $DOMAIN указывает на $(echo $DNS_IP), а этот сервер — $MY_IP. Исправьте A-запись (или --skip-dns, если перед сервером прокси)"
    else
      echo "ок: $DOMAIN → $(echo $DNS_IP)"
    fi
  elif [ -n "$ALL_IP" ]; then
    echo "ВНИМАНИЕ: $DOMAIN записан в /etc/hosts этого сервера, адрес в DNS не проверен"
  else
    dns_problem "домен $DOMAIN пока не находится в DNS — подождите, пока заработает A-запись"
  fi
fi

# чужие службы: проверка до любых изменений
caddy_unit() { systemctl cat caddy 2>/dev/null || true; }
OUR_CADDY=0
if caddy_unit | grep -F "$DATA/caddy.json" >/dev/null; then OUR_CADDY=1; fi
# установка 0.x: свой Caddyfile, который ведёт к хосту
if caddy_unit | grep -F /etc/caddy/Caddyfile >/dev/null && grep -qsF 'reverse_proxy 127.0.0.1:5080' /etc/caddy/Caddyfile; then OUR_CADDY=1; fi
if [ "$OUR_CADDY" = 0 ] && systemctl is-active --quiet caddy 2>/dev/null; then
  die "на сервере уже работает свой Caddy (служба caddy) — его сайты перестали бы открываться. Перенесите их или возьмите другой сервер"
fi
for p in 80 "$PORT"; do
  busy="$(ss -ltnpH "sport = :$p" 2>/dev/null || true)"
  [ -n "$busy" ] || continue
  if [ "$OUR_CADDY" = 1 ] && echo "$busy" | grep '"caddy"' >/dev/null; then continue; fi
  if [ "$p" = 80 ]; then
    die "порт 80 занят другой программой, а он нужен для сертификатов: $busy"
  fi
  die "порт $p занят другой программой — укажите другой: --port 8443. $busy"
done

TMP="$(mktemp -d)"
# что бы ни прервало установку между переключением и ответом новой версии (ошибка, обрыв ssh) — вернуть прежнюю
SWITCHED=0
PREVIOUS=""
use_release() { ln -sfn "$1" "$BASE/current.new" && mv -Tf "$BASE/current.new" "$BASE/current"; }
rollback() {
  [ "$SWITCHED" = 1 ] && [ -n "$PREVIOUS" ] || return 0
  SWITCHED=0
  use_release "$PREVIOUS"
  systemctl reset-failed proto-host >/dev/null 2>&1
  systemctl restart proto-host >/dev/null 2>&1
}
trap 'set +e; rollback; rm -rf "$TMP"' EXIT

say "Скачиваю proto-host"
case "$ARCHIVE" in
  http://*|https://*) curl -fL --progress-bar "$ARCHIVE" -o "$TMP/host.tgz" ;;
  *) [ -f "$ARCHIVE" ] || die "нет файла $ARCHIVE"; cp "$ARCHIVE" "$TMP/host.tgz" ;;
esac
mkdir -p "$TMP/x"
tar -xzf "$TMP/host.tgz" -C "$TMP/x"
[ -f "$TMP/x/protohost" ] && [ -f "$TMP/x/ph" ] || die "в архиве нет protohost и ph"
NEW_VERSION="$("$TMP/x/protohost" version 2>/dev/null || true)"
[ -n "$NEW_VERSION" ] || die "сборка не запускается на этом сервере"
echo "версия $NEW_VERSION"

# до любых изменений: испорченный host.json — ошибка, а не настройки по умолчанию
say "Настройки"
mkdir -p "$DATA"
INIT_OUT="$(PROTOHOST_ROOT="$DATA" "$TMP/x/protohost" init --domain "$DOMAIN" --public-port "$PORT")" || die "настройки хоста: $DATA/host.json"
echo "$INIT_OUT" | grep -v '^ADMIN_KEY=' || true
ADMIN_KEY="$(echo "$INIT_OUT" | sed -n 's/^ADMIN_KEY=//p')"
if [ -n "$ADMIN_KEY" ]; then
  # сразу, а не в конце: если установка дальше прервётся, ключ не потеряется
  echo "Админ-ключ для входа по HTTPS (сохраните, повторно не показывается):"
  echo "  $ADMIN_KEY"
  echo "ADMIN_KEY=$ADMIN_KEY"
fi

say "Хост"
REL="$BASE/releases/$(date -u +%Y%m%d%H%M%S)"
# прежняя — та, что на деле работала: ссылка могла остаться на версии, которая так и не поднялась
host_port() { sed -n 's/.*"listenPort": *\([0-9]*\).*/\1/p' "$DATA/host.json" | head -n 1; }
LISTEN="$(host_port)"
answers() { systemctl is-active --quiet proto-host && curl -fsS --max-time 3 "http://127.0.0.1:${LISTEN:-5080}/healthz" >/dev/null 2>&1; }
if answers; then
  pid="$(systemctl show -p MainPID --value proto-host 2>/dev/null || true)"
  PREVIOUS="$(dirname "$(readlink "/proc/${pid:-0}/exe" 2>/dev/null || echo "$BASE/current/x")")"
  PREVIOUS="$(readlink -f "$PREVIOUS" 2>/dev/null || true)"
  # shellcheck disable=SC2015
  [ -x "$PREVIOUS/protohost" ] && touch "$PREVIOUS/.good" || PREVIOUS=""
fi
if [ -z "$PREVIOUS" ]; then
  # отметка .good — версия хотя бы раз ответила
  PREVIOUS="$(ls -1d "$BASE"/releases/*/.good 2>/dev/null | sort -r | head -n 1 || true)"
  PREVIOUS="${PREVIOUS%/.good}"
fi
[ -n "$PREVIOUS" ] || PREVIOUS="$(readlink -f "$BASE/current" 2>/dev/null || true)"
[ -x "$PREVIOUS/protohost" ] || PREVIOUS=""
mkdir -p "$REL"
cp "$TMP/x/protohost" "$TMP/x/ph" "$REL/"
chmod 755 "$REL/protohost" "$REL/ph"
chown -R root:root "$BASE"
# хозяйство хоста — root (после 0.x — от другого пользователя). Папки внутри модулей не трогать: модули сейчас
# работают и пишут туда, права на них хост ставит сам при запуске модуля
find "$DATA" -path "$DATA/modules/*/*" -prune -o -exec chown -h root:root {} + 2>/dev/null || true # файл мог исчезнуть за время обхода

# модули работают под своими пользователями ph-<id>; хост — root с собственной веткой cgroup (лимиты памяти)
cat > /etc/systemd/system/proto-host.service <<UNIT
[Unit]
Description=proto-host
After=network-online.target caddy.service
Wants=network-online.target

[Service]
Environment=PROTOHOST_ROOT=$DATA
WorkingDirectory=$DATA
ExecStart=$BASE/current/protohost run
Restart=always
RestartSec=2
KillSignal=SIGTERM
TimeoutStopSec=30
Delegate=yes
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
UNIT

say "Caddy (HTTPS, сертификаты Let's Encrypt)"
id caddy >/dev/null 2>&1 || useradd --system --home-dir /var/lib/caddy --shell /usr/sbin/nologin caddy
mkdir -p /var/lib/caddy && chown caddy:caddy /var/lib/caddy
need_caddy=0
if [ ! -x /usr/local/bin/caddy ] || [ "${PROTOHOST_UPDATE_CADDY:-0}" = 1 ]; then
  need_caddy=1
else
  # нужен 2.8+: админка на unix-сокете, precompressed_order
  v="$( (/usr/local/bin/caddy version 2>/dev/null || true) | sed -n 's/^v\([0-9]*\)\.\([0-9]*\).*/\1 \2/p')"
  set -- $v
  if [ "${1:-0}" -lt 2 ] || { [ "${1:-0}" = 2 ] && [ "${2:-0}" -lt 8 ]; }; then need_caddy=1; fi
fi
if [ "$need_caddy" = 1 ]; then
  caddy_url="https://github.com/caddyserver/caddy/releases/download/v$CADDY_VERSION"
  caddy_file="caddy_${CADDY_VERSION}_linux_amd64.tar.gz"
  curl -fL --progress-bar "$caddy_url/$caddy_file" -o "$TMP/$caddy_file"
  curl -fsSL "$caddy_url/caddy_${CADDY_VERSION}_checksums.txt" -o "$TMP/caddy.sums"
  sum="$(awk -v f="$caddy_file" '$2 == f {print $1}' "$TMP/caddy.sums")"
  case "${#sum}" in 128) tool=sha512sum ;; 64) tool=sha256sum ;; *) die "нет контрольной суммы Caddy $CADDY_VERSION" ;; esac
  [ "$($tool "$TMP/$caddy_file" | cut -d' ' -f1)" = "$sum" ] || die "Caddy скачан с ошибкой — прежний оставлен"
  tar -xzf "$TMP/$caddy_file" -C "$TMP" caddy
  chmod +x "$TMP/caddy"
  # пустой файл bash «выполняет» успешно, поэтому важен вывод
  [ -n "$("$TMP/caddy" version 2>/dev/null || true)" ] || die "скачанный Caddy не запускается — прежний оставлен"
  install -m 0755 "$TMP/caddy" /usr/local/bin/caddy.new
  mv -f /usr/local/bin/caddy.new /usr/local/bin/caddy
fi
/usr/local/bin/caddy version

# маршруты собирает хост: caddy.json для старта, дальше — через админку Caddy (unix-сокет, только root)
PROTOHOST_ROOT="$DATA" "$REL/protohost" caddy-config >/dev/null

cat > /etc/systemd/system/caddy.service <<UNIT
[Unit]
Description=Caddy
After=network-online.target
Wants=network-online.target

[Service]
User=caddy
Group=caddy
Environment=XDG_DATA_HOME=/var/lib/caddy
Environment=XDG_CONFIG_HOME=/var/lib/caddy
RuntimeDirectory=caddy
RuntimeDirectoryMode=0750
ExecStart=/usr/local/bin/caddy run --environ --config $DATA/caddy.json
Restart=on-failure
TimeoutStopSec=5s
AmbientCapabilities=CAP_NET_BIND_SERVICE
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
UNIT

say "Брандмауэр"
if command -v ufw >/dev/null && ufw status | grep "Status: active" >/dev/null; then
  ufw allow 80/tcp >/dev/null
  ufw allow "$PORT"/tcp >/dev/null
  echo "ufw: открыты 80/tcp и $PORT/tcp"
else
  echo "ufw не включён — пропускаю"
fi

say "Запуск"
systemctl daemon-reload
systemctl enable caddy proto-host >/dev/null 2>&1
systemctl reset-failed caddy proto-host 2>/dev/null || true

# хост отвечает у себя на 127.0.0.1 — без участия домена и сертификата; с большими модулями старт небыстрый
host_alive() {
  local _
  for _ in $(seq 1 90); do
    if answers; then return 0; fi
    sleep 2
  done
  return 1
}
# обрыв ssh с этого места не прерывает работу на полпути: дальше либо новая версия, либо возврат
trap '' HUP PIPE
SWITCHED=1
use_release "$REL"
ln -sfn "$BASE/current/ph" /usr/local/bin/ph
ln -sfn "$BASE/current/protohost" /usr/local/bin/protohost
systemctl restart caddy || true
systemctl restart proto-host || true
if ! host_alive; then
  journalctl -u proto-host -n 20 --no-pager || true
  if [ -n "$PREVIOUS" ]; then
    echo "версия $NEW_VERSION не поднялась — возвращаю прежнюю"
    rollback || true
    if host_alive; then die "версия $NEW_VERSION не поднялась, работает прежняя"; fi
  fi
  die "хост не запустился — смотрите journalctl -u proto-host -n 50"
fi
SWITCHED=0
touch "$REL/.good"
sleep 1
if ! systemctl is-active --quiet caddy; then
  journalctl -u caddy -n 20 --no-pager || true
  die "Caddy не запустился — сайты и модули снаружи не открываются"
fi
# старые выпуски — когда новый уже работает: оставить 3 и прежний
{ ls -1d "$BASE"/releases/*/ 2>/dev/null | sort -r | tail -n +4 | grep -vxF "$PREVIOUS/" || true; } | xargs -r rm -rf --

URL="https://$DOMAIN:$PORT"
[ "$PORT" = 443 ] && URL="https://$DOMAIN"
echo "жду сертификат…"
OK=0
for _ in $(seq 1 45); do
  if curl -fsS --max-time 5 "$URL/healthz" >/dev/null 2>&1; then OK=1; break; fi
  sleep 2
done

echo
if [ "$OK" = 1 ]; then
  echo "ГОТОВО: $URL   (proto-host $NEW_VERSION)"
else
  echo "Хост запущен, но $URL пока не отвечает. Проверьте:"
  echo "  journalctl -u caddy -n 50       (сертификат: порт 80 должен быть открыт и в панели хостинга)"
  echo "  journalctl -u proto-host -n 50"
fi
echo
echo "Управление с ПК через ssh (ключ не нужен):  ph connect <имя> root@$MY_IP"
if [ -n "$ADMIN_KEY" ]; then echo "Админ-ключ — выше, в разделе «Настройки»"; fi
echo "URL=$URL"
if [ "$OK" = 1 ]; then echo "RESULT=ok"; else echo "RESULT=started"; fi
}

main "$@"
