#!/usr/bin/env bash
# Установка или обновление proto-host 1.x на Ubuntu/Debian (от root):
#   curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh | bash -s -- api.example.com
#   … | bash -s -- api.example.com --port 443          публичный порт (по умолчанию 8443)
#   … | bash -s -- api.example.com --archive <путь|URL>  своя сборка proto-host-linux-x64.tar.gz
# Повторный запуск безопасен: обновляет хост и Caddy, данные, модули, сайты и админ-ключ сохраняются.
# Переезд с хоста 0.x (.NET): перед заменой делается снимок /var/lib/proto-host и /etc/caddy в /root.
# В конце печатается машиночитаемая строка RESULT=ok|… (по ней работает Deck).
set -euo pipefail

DOMAIN=""
PORT="${PROTOHOST_PORT:-}"
ARCHIVE="https://github.com/${PROTOHOST_REPO:-exerussus/proto-host}/releases/latest/download/proto-host-linux-x64.tar.gz"
while [ $# -gt 0 ]; do
  case "$1" in
    --port) PORT="$2"; shift 2 ;;
    --archive) ARCHIVE="$2"; shift 2 ;;
    -*) echo "неизвестный ключ $1" >&2; exit 2 ;;
    *) DOMAIN="$1"; shift ;;
  esac
done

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

say "Проверяю домен $DOMAIN"
MY_IP="$(curl -4 -fsS --max-time 10 https://ifconfig.me || true)"
DNS_IP="$(getent ahostsv4 "$DOMAIN" | awk 'NR==1{print $1}' || true)"
[ -n "$DNS_IP" ] || die "домен $DOMAIN пока не находится в DNS — подождите, пока заработает A-запись"
if [ -n "$MY_IP" ] && [ "$MY_IP" != "$DNS_IP" ]; then
  die "домен $DOMAIN указывает на $DNS_IP, а этот сервер — $MY_IP. Исправьте A-запись"
fi
echo "ок: $DOMAIN → $DNS_IP"

if [ "$PORT" = 443 ] && ss -ltnp 2>/dev/null | grep -q ':443 ' && ! ss -ltnp 2>/dev/null | grep ':443 ' | grep -q caddy; then
  die "порт 443 занят другой программой — укажите --port 8443"
fi

OLD_DOTNET=0
[ -x "$BASE/current/ProtoHost" ] && [ ! -x "$BASE/current/protohost" ] && OLD_DOTNET=1

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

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

if [ "$OLD_DOTNET" = 1 ]; then
  say "Переезд с хоста 0.x: снимок данных"
  SNAP="/root/proto-host-before-1.0-$(date +%Y%m%d-%H%M%S).tar.gz"
  systemctl stop proto-host 2>/dev/null || true
  tar -czf "$SNAP" -C / var/lib/proto-host etc/caddy 2>/dev/null || tar -czf "$SNAP" -C / var/lib/proto-host
  chmod 600 "$SNAP"
  echo "снимок: $SNAP (откат: распаковать в / и поставить хост 0.x установщиком 0.x)"
fi

say "Хост"
REL="$BASE/releases/$(date -u +%Y%m%d%H%M%S)"
mkdir -p "$REL" "$DATA"
cp "$TMP/x/protohost" "$TMP/x/ph" "$REL/"
chmod 755 "$REL/protohost" "$REL/ph"
ln -sfn "$REL" "$BASE/current"
ln -sfn "$BASE/current/ph" /usr/local/bin/ph
ln -sfn "$BASE/current/protohost" /usr/local/bin/protohost
chown -R root:root "$BASE"
# всё хозяйство хоста — root; данные модулей хост сам отдаёт их пользователям ph-<id> при запуске
chown -R root:root "$DATA"
# старые выпуски: оставить 3
ls -1d "$BASE"/releases/*/ 2>/dev/null | sort -r | tail -n +4 | xargs -r rm -rf --

INIT_OUT="$(PROTOHOST_ROOT="$DATA" "$BASE/current/protohost" init --domain "$DOMAIN" --public-port "$PORT")"
echo "$INIT_OUT" | grep -v '^ADMIN_KEY=' || true
ADMIN_KEY="$(echo "$INIT_OUT" | sed -n 's/^ADMIN_KEY=//p')"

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
  v="$(/usr/local/bin/caddy version | sed -n 's/^v\([0-9]*\)\.\([0-9]*\).*/\1 \2/p')"
  set -- $v
  if [ "${1:-0}" -lt 2 ] || { [ "${1:-0}" = 2 ] && [ "${2:-0}" -lt 8 ]; }; then need_caddy=1; fi
fi
if [ "$need_caddy" = 1 ]; then
  curl -fL --progress-bar "https://caddyserver.com/api/download?os=linux&arch=amd64" -o "$TMP/caddy"
  install -m 0755 "$TMP/caddy" /usr/local/bin/caddy
fi
/usr/local/bin/caddy version

# маршруты собирает хост: caddy.json для старта, дальше — через админку Caddy (unix-сокет, только root)
PROTOHOST_ROOT="$DATA" "$BASE/current/protohost" caddy-config >/dev/null
[ -f /etc/caddy/Caddyfile ] && mv -f /etc/caddy/Caddyfile /etc/caddy/Caddyfile.before-1.0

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
if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
  ufw allow 80/tcp >/dev/null
  ufw allow "$PORT"/tcp >/dev/null
  echo "ufw: открыты 80/tcp и $PORT/tcp"
else
  echo "ufw не включён — пропускаю"
fi

say "Запуск"
systemctl daemon-reload
systemctl enable caddy proto-host >/dev/null 2>&1
systemctl restart caddy
systemctl restart proto-host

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
if [ -n "$ADMIN_KEY" ]; then
  echo "Админ-ключ для входа по HTTPS (сохраните, повторно не показывается):"
  echo "  $ADMIN_KEY"
  echo "ADMIN_KEY=$ADMIN_KEY"
fi
echo "URL=$URL"
if [ "$OK" = 1 ]; then echo "RESULT=ok"; else echo "RESULT=started"; fi
