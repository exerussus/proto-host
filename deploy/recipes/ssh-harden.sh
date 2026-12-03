#!/usr/bin/env bash
# Вход по ssh только по ключу: пароль отключается. Выполняется, только если у root уже есть ключи —
# иначе можно потерять доступ. Проверка конфигурации sshd перед перезагрузкой. В конце — RESULT=ok.
set -euo pipefail
keys=/root/.ssh/authorized_keys
if [ ! -s "$keys" ] || ! grep -qE '^(ssh-|ecdsa-)' "$keys"; then
  echo "ОТМЕНА: в $keys нет ключей — вход по паролю оставлен"
  echo "RESULT=error"
  exit 1
fi
mkdir -p /etc/ssh/sshd_config.d
cat > /etc/ssh/sshd_config.d/10-key-only.conf <<'CONF'
# только по ключу (настроено Deck)
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
CONF
if ! sshd -t; then
  rm -f /etc/ssh/sshd_config.d/10-key-only.conf
  echo "ОТМЕНА: sshd не принял настройки — ничего не изменено"
  echo "RESULT=error"
  exit 1
fi
systemctl reload ssh 2>/dev/null || systemctl reload sshd
echo "вход по паролю отключён, по ключу — работает"
echo "RESULT=ok"
