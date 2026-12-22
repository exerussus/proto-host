#!/usr/bin/env bash
# Подготовка свежего сервера Ubuntu/Debian (root): обновления, автообновления безопасности, swap, брандмауэр, fail2ban.
# Повторный запуск безопасен. В конце — RESULT=ok.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8 LANGUAGE=
say() { printf '\n== %s\n' "$*"; }
PROBLEMS=""

say "Обновления"
apt-get update -qq
apt-get -y -qq -o Dpkg::Options::=--force-confold upgrade
apt-get -y -qq install ufw fail2ban unattended-upgrades curl ca-certificates

say "Автообновления безопасности"
cat > /etc/apt/apt.conf.d/20auto-upgrades <<'CONF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
CONF
systemctl enable --now unattended-upgrades >/dev/null 2>&1 || true

say "Swap"
if [ "$(swapon --show --noheadings | wc -l)" = 0 ]; then
  mem_mb=$(awk '/MemTotal/ {print int($2/1024)}' /proc/meminfo)
  size_mb=$(( mem_mb < 2048 ? mem_mb : 2048 ))
  free_mb=$(df -Pm / | awk 'NR==2 {print $4}')
  # swap — удобство, а не условие: не вышло — убрать за собой и идти дальше, к брандмауэру
  if [ "$free_mb" -lt $(( size_mb + 2048 )) ]; then
    echo "мало места на диске ($free_mb МБ) — swap не создан"
  elif { fallocate -l "${size_mb}M" /swapfile 2>/dev/null || dd if=/dev/zero of=/swapfile bs=1M count="$size_mb" status=none; } \
    && chmod 600 /swapfile && mkswap -q /swapfile && swapon /swapfile; then
    grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
    echo 'vm.swappiness=10' > /etc/sysctl.d/90-swappiness.conf
    sysctl -q vm.swappiness=10 || true
    echo "swap ${size_mb} МБ"
  else
    rm -f /swapfile
    echo "swap не включился (на этом виде сервера бывает) — пропускаю"
  fi
else
  echo "swap уже есть"
fi

say "Брандмауэр"
ufw allow OpenSSH >/dev/null 2>&1 || ufw allow 22/tcp >/dev/null
# порт, на котором ssh работает на самом деле, — иначе владелец останется снаружи: из настроек sshd, из ssh.socket
# и тот, через который идёт это подключение
SSH_PORTS="$(
  { sshd -T 2>/dev/null || /usr/sbin/sshd -T 2>/dev/null || true; } | awk '$1 == "port" {print $2}'
  { systemctl cat ssh.socket 2>/dev/null || true; } | sed -n 's/^ListenStream=.*[^0-9]\([0-9][0-9]*\)$/\1/p; s/^ListenStream=\([0-9][0-9]*\)$/\1/p'
  { ss -ltnpH 2>/dev/null || true; } | awk '/"sshd?"/ {n = split($4, a, ":"); print a[n]}'
  echo "${SSH_CONNECTION:-}" | awk '{print $4}'
)"
for p in $(echo "$SSH_PORTS" | grep -E '^[0-9]+$' | sort -un); do ufw allow "$p"/tcp >/dev/null; done
HOST_PORT="$(sed -n 's/.*"publicPort": *\([0-9]*\).*/\1/p' /var/lib/proto-host/host.json 2>/dev/null | head -n 1 || true)"
for p in 80 443 8443 $HOST_PORT; do ufw allow "$p"/tcp >/dev/null; done
WAS_ACTIVE="$(ufw status | grep -c 'Status: active' || true)"
ufw --force enable >/dev/null
ufw status | head -n 20
if [ "$WAS_ACTIVE" = 0 ]; then
  # что слушает наружу, но теперь закрыто: владелец должен об этом узнать
  CLOSED="$(
    for proto in tcp udp; do
      if [ "$proto" = tcp ]; then ss -ltnpH 2>/dev/null || true; else ss -lunpH 2>/dev/null || true; fi |
        # 68 и 546 по UDP — клиент DHCP, ему правила не нужны
        awk -v u="$proto" '$4 !~ /^(127\.|\[::1\]|\[fe80)/ {n = split($4, a, ":"); if (u == "tcp" || (a[n] != 68 && a[n] != 546)) print a[n], $6}' |
        sort -un | while read -r p who; do
          ufw status | grep -E "^$p(/$proto)? " >/dev/null || echo "  $p/$proto  $who"
        done
    done
  )"
  if [ -n "$CLOSED" ]; then
    echo "ВНИМАНИЕ: эти службы слушают наружу, а брандмауэр их теперь закрыл. Нужны — ufw allow <порт>/tcp (или /udp):"
    echo "$CLOSED"
  fi
fi

say "fail2ban (блокировка подбора паролей ssh)"
# без rsyslog (Debian 12) файла журнала нет — читать из journald, иначе fail2ban не запускается
if [ ! -f /var/log/auth.log ]; then
  apt-get -y -qq install python3-systemd >/dev/null || true
  printf '[sshd]\nbackend = systemd\n' > /etc/fail2ban/jail.d/10-journald.local
fi
systemctl enable fail2ban >/dev/null 2>&1 || true
systemctl restart fail2ban || true
sleep 2
if systemctl is-active --quiet fail2ban; then
  echo "работает"
else
  journalctl -u fail2ban -n 10 --no-pager || true
  PROBLEMS="fail2ban не запустился"
fi

if [ -n "$PROBLEMS" ]; then
  echo "ОШИБКА: $PROBLEMS (остальное сделано)"
  echo "RESULT=error"
  exit 1
fi
echo "RESULT=ok"
