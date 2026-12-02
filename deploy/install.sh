#!/usr/bin/env bash
# Установка proto-host на Ubuntu/Debian (запускать от root — по SSH или в консоли хостинга):
#   curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh | bash -s -- api.example.com
# Повторный запуск безопасен: обновит хост и Caddy, настройки и данные модулей не трогает.
# Второй аргумент (необязательно) — адрес или путь архива proto-host-linux-x64.tar.gz.
set -euo pipefail

DOMAIN="${1:-}"
ARCHIVE="${2:-https://github.com/${PROTOHOST_REPO:-exerussus/proto-host}/releases/latest/download/proto-host-linux-x64.tar.gz}"
PUBLIC_PORT="${PROTOHOST_PORT:-8443}"
BASE=/opt/proto-host
DATA=/var/lib/proto-host

say() { printf '\n== %s\n' "$*"; }
die() { printf '\nОШИБКА: %s\n' "$*" >&2; exit 1; }

[ -n "$DOMAIN" ] || die "укажите домен: install.sh api.example.com"
[ "$(id -u)" = 0 ] || die "нужен root"
command -v curl >/dev/null || { apt-get update -qq && apt-get install -y -qq curl; }

say "Проверяю домен $DOMAIN"
MY_IP="$(curl -4 -fsS --max-time 10 https://ifconfig.me || true)"
DNS_IP="$(getent ahostsv4 "$DOMAIN" | awk 'NR==1{print $1}' || true)"
[ -n "$DNS_IP" ] || die "домен $DOMAIN пока не находится в DNS — подождите, пока заработает A-запись"
if [ -n "$MY_IP" ] && [ "$MY_IP" != "$DNS_IP" ]; then
  die "домен $DOMAIN указывает на $DNS_IP, а этот сервер — $MY_IP. Исправьте A-запись"
fi
echo "ок: $DOMAIN → $DNS_IP"

say "Пользователи"
id protohost >/dev/null 2>&1 || useradd --system --home-dir "$DATA" --shell /usr/sbin/nologin protohost
id caddy >/dev/null 2>&1 || useradd --system --home-dir /var/lib/caddy --shell /usr/sbin/nologin caddy
mkdir -p "$BASE/releases" "$DATA" /etc/caddy /var/lib/caddy
chown caddy:caddy /var/lib/caddy

say "Скачиваю proto-host"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
if [ -f "$ARCHIVE" ]; then cp "$ARCHIVE" "$TMP/host.tgz"; else curl -fL --progress-bar "$ARCHIVE" -o "$TMP/host.tgz"; fi
REL="$BASE/releases/$(date -u +%Y%m%d%H%M%S)"
mkdir -p "$REL"
tar -xzf "$TMP/host.tgz" -C "$REL"
[ -f "$REL/ProtoHost" ] || die "в архиве нет ProtoHost"
chmod +x "$REL/ProtoHost" "$REL/ph"
ln -sfn "$REL" "$BASE/current"
ln -sfn "$BASE/current/ph" /usr/local/bin/ph
chown -R protohost:protohost "$BASE" "$DATA"

say "Настройки хоста"
INIT_OUT="$(runuser -u protohost -- env PROTOHOST_ROOT="$DATA" "$BASE/current/ProtoHost" init --domain "$DOMAIN" --public-port "$PUBLIC_PORT")"
echo "$INIT_OUT" | grep -v '^ADMIN_KEY=' || true
ADMIN_KEY="$(echo "$INIT_OUT" | sed -n 's/^ADMIN_KEY=//p')"

cat > /etc/systemd/system/proto-host.service <<UNIT
[Unit]
Description=proto-host
After=network-online.target
Wants=network-online.target

[Service]
User=protohost
Group=protohost
Environment=PROTOHOST_ROOT=$DATA
WorkingDirectory=$DATA
ExecStart=$BASE/current/ProtoHost run
Restart=always
RestartSec=2
KillSignal=SIGTERM
TimeoutStopSec=30
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
UNIT

say "Caddy (HTTPS и сертификат Let's Encrypt)"
if [ ! -x /usr/local/bin/caddy ] || [ "${PROTOHOST_UPDATE_CADDY:-0}" = 1 ]; then
  curl -fL --progress-bar "https://caddyserver.com/api/download?os=linux&arch=amd64" -o "$TMP/caddy"
  install -m 0755 "$TMP/caddy" /usr/local/bin/caddy
fi
/usr/local/bin/caddy version

# свои домены модулей (ph domain): сертификат выпускается при первом заходе, если хост подтвердит, что домен его
cat > /etc/caddy/Caddyfile <<CADDY
{
	http_port 80
	https_port $PUBLIC_PORT
	on_demand_tls {
		ask http://127.0.0.1:5080/internal/tls-ask
	}
}

$DOMAIN {
	reverse_proxy 127.0.0.1:5080
}

https:// {
	tls {
		on_demand
	}
	reverse_proxy 127.0.0.1:5080
}
CADDY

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
ExecStart=/usr/local/bin/caddy run --environ --config /etc/caddy/Caddyfile
ExecReload=/usr/local/bin/caddy reload --config /etc/caddy/Caddyfile --force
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
  ufw allow "$PUBLIC_PORT"/tcp >/dev/null
  echo "ufw: открыты 80/tcp и $PUBLIC_PORT/tcp"
else
  echo "ufw не включён — пропускаю"
fi

say "Запуск"
systemctl daemon-reload
systemctl enable --now proto-host >/dev/null
systemctl restart proto-host
systemctl enable --now caddy >/dev/null
systemctl restart caddy

URL="https://$DOMAIN:$PUBLIC_PORT"
[ "$PUBLIC_PORT" = 443 ] && URL="https://$DOMAIN"
echo "жду сертификат…"
for _ in $(seq 1 30); do
  if curl -fsS --max-time 5 "$URL/healthz" >/dev/null 2>&1; then OK=1; break; fi
  sleep 2
done

echo
if [ "${OK:-0}" = 1 ]; then
  echo "ГОТОВО: $URL"
else
  echo "Хост запущен, но $URL пока не отвечает. Проверьте:"
  echo "  journalctl -u caddy -n 50      (сертификат: порт 80 должен быть открыт и в панели хостинга)"
  echo "  journalctl -u proto-host -n 50"
fi
if [ -n "$ADMIN_KEY" ]; then
  echo
  echo "АДМИН-КЛЮЧ (сохраните, повторно он не показывается):"
  echo "  $ADMIN_KEY"
  echo
  echo "На ПК:  ph login $URL $ADMIN_KEY"
else
  echo "Админ-ключ прежний. Новый: runuser -u protohost -- env PROTOHOST_ROOT=$DATA $BASE/current/ProtoHost admin-key --new"
fi
