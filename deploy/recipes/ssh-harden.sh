#!/usr/bin/env bash
# Вход по ssh только по ключу: пароль отключается. Выполняется, только если у root уже есть ключи —
# иначе можно потерять доступ. Проверка конфигурации sshd перед перезагрузкой. В конце — RESULT=ok.
set -euo pipefail
export LC_ALL=C
keys=/root/.ssh/authorized_keys
if [ ! -s "$keys" ] || ! grep -qE '^(ssh-|ecdsa-)' "$keys"; then
  echo "ОТМЕНА: в $keys нет ключей — вход по паролю оставлен"
  echo "RESULT=error"
  exit 1
fi
cancel() {
  echo "ОТМЕНА: $1"
  echo "RESULT=error"
  exit 1
}
SSHD="$(command -v sshd || echo /usr/sbin/sshd)"
# чужая ошибка в настройках — не повод трогать уже стоящую защиту
"$SSHD" -t || cancel "в настройках sshd уже есть ошибка (выше) — исправьте её; ничего не изменено"

conf=/etc/ssh/sshd_config.d/10-key-only.conf
main=/etc/ssh/sshd_config
backup="$(mktemp -d)"
cp -p "$main" "$backup/main"
[ -f "$conf" ] && cp -p "$conf" "$backup/conf"
restore() {
  cat "$backup/main" > "$main"
  if [ -f "$backup/conf" ]; then cp -p "$backup/conf" "$conf"; else rm -f "$conf"; fi
  rm -rf "$backup"
}
settings() {
  cat <<'CONF'
# только по ключу (настроено Deck)
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
CONF
}
# что будет действовать на самом деле: sshd берёт первое найденное значение, и другой файл может быть раньше
key_only() {
  local now
  now="$("$SSHD" -T 2>/dev/null)" || return 1
  echo "$now" | grep -x 'passwordauthentication no' >/dev/null && echo "$now" | grep -x 'kbdinteractiveauthentication no' >/dev/null
}
mkdir -p /etc/ssh/sshd_config.d
settings > "$conf"
if "$SSHD" -t && ! key_only; then
  # нет Include или есть файл раньше нашего — в самое начало основного файла
  { settings; echo; grep -vxF -f <(settings) "$backup/main" || true; } > "$main"
fi
if ! "$SSHD" -t || ! key_only; then
  restore
  cancel "отключить вход по паролю не вышло (настройки sshd выше по порядку его включают) — всё возвращено как было"
fi
rm -rf "$backup"
systemctl reload ssh 2>/dev/null || systemctl reload sshd
echo "вход по паролю отключён, по ключу — работает"
echo "RESULT=ok"
