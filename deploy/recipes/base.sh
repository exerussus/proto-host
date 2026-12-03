#!/usr/bin/env bash
# Подготовка свежего сервера Ubuntu/Debian (root): обновления, автообновления безопасности, swap, брандмауэр, fail2ban.
# Повторный запуск безопасен. В конце — RESULT=ok.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
say() { printf '\n== %s\n' "$*"; }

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
  fallocate -l "${size_mb}M" /swapfile || dd if=/dev/zero of=/swapfile bs=1M count="$size_mb" status=none
  chmod 600 /swapfile && mkswap -q /swapfile && swapon /swapfile
  grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
  sysctl -q vm.swappiness=10 && echo 'vm.swappiness=10' > /etc/sysctl.d/90-swappiness.conf
  echo "swap ${size_mb} МБ"
else
  echo "swap уже есть"
fi

say "Брандмауэр"
ufw allow OpenSSH >/dev/null 2>&1 || ufw allow 22/tcp >/dev/null
ufw allow 80/tcp >/dev/null
ufw allow 443/tcp >/dev/null
ufw allow 8443/tcp >/dev/null
ufw --force enable >/dev/null
ufw status | head -n 12

say "fail2ban (блокировка подбора паролей ssh)"
systemctl enable --now fail2ban >/dev/null 2>&1 || true
echo "работает: $(systemctl is-active fail2ban)"

echo "RESULT=ok"
