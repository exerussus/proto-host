//! Доступ по ssh: ключ этого ПК, алиас сервера в ~/.ssh/config (`ssh s2`), установка ключа на сервер (пароль
//! человек вводит прямо в ssh — Deck его не видит), команды без вопросов (BatchMode) для кнопок и агентов.

use crate::config::Server;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

pub fn home() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

pub fn ssh_dir() -> PathBuf {
    std::env::var_os("DECK_SSH_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".ssh"))
}

pub fn key_path() -> PathBuf {
    ssh_dir().join("id_ed25519")
}

/// Программа ssh; DECK_SSH — другая (для проверок).
pub fn ssh_program() -> String {
    std::env::var("DECK_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into())
}

/// Открытый ключ этого ПК; нет — создаётся (ed25519, без пароля: Deck и агенты работают без вопросов).
pub fn ensure_key() -> Result<(String, bool), String> {
    let key = key_path();
    let public = key.with_extension("pub");
    let mut created = false;
    if !public.is_file() {
        std::fs::create_dir_all(ssh_dir()).map_err(|e| e.to_string())?;
        let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "pc".into());
        let mut keygen = Command::new("ssh-keygen");
        crate::agent::hide_window(&mut keygen);
        let out = keygen
            .args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("deck@{host}"))
            .arg("-f")
            .arg(&key)
            .output()
            .map_err(|e| format!("ssh-keygen: {e} (нужен OpenSSH-клиент)"))?;
        if !out.status.success() {
            return Err(format!("ssh-keygen: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        created = true;
    }
    let text = std::fs::read_to_string(&public).map_err(|e| format!("{}: {e}", public.display()))?;
    let line = text.lines().next().unwrap_or("").trim().to_string();
    if !is_safe_public_key(&line) {
        return Err(format!("{}: неожиданный формат ключа", public.display()));
    }
    Ok((line, created))
}

/// Ключ подставляется в команду сервера — только безопасные символы.
pub fn is_safe_public_key(k: &str) -> bool {
    (k.starts_with("ssh-") || k.starts_with("ecdsa-"))
        && k.len() < 2000
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=@._- ".contains(&c))
}

const BEGIN: &str = "# deck:";
const END_SUFFIX: &str = " end";

/// Блок алиаса для ~/.ssh/config.
pub fn alias_block(s: &Server) -> String {
    let key = key_path();
    format!(
        "{BEGIN}{name} — правит Deck\nHost {name}\n    HostName {host}\n    User {user}\n    Port {port}\n    IdentityFile \"{key}\"\n    IdentitiesOnly yes\n    ServerAliveInterval 30\n{BEGIN}{name}{END_SUFFIX}\n",
        name = s.name,
        host = s.host,
        user = s.user,
        port = s.port,
        key = key.display().to_string().replace('\\', "/"),
    )
}

/// Имена из строки `Host …` (`Host`, `host`, `Host=`, табуляция); другая строка — `None`.
fn host_patterns(line: &str) -> Option<Vec<&str>> {
    let t = line.trim();
    let end = t.find(|c: char| c.is_whitespace() || c == '=')?;
    if !t[..end].eq_ignore_ascii_case("host") {
        return None;
    }
    let rest = t[end..].trim_start().trim_start_matches('=');
    Some(rest.split_whitespace().map(|h| h.trim_matches('"')).collect())
}

/// Общая запись (`Host *`, `Match …`): ssh берёт первое найденное значение, поэтому блок Deck должен быть раньше.
fn is_general(line: &str) -> bool {
    let word = line.trim().split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("");
    word.eq_ignore_ascii_case("match")
        || host_patterns(line).is_some_and(|h| h.iter().any(|p| p.contains(['*', '?']) && !p.starts_with('!')))
}

/// Вставить или заменить блок сервера. Чужой `Host <имя>` (не от Deck) — ошибка, его не трогаем.
pub fn upsert_alias(config: &str, s: &Server) -> Result<String, String> {
    let rest = remove_alias(config, &s.name)?;
    if rest.lines().filter_map(host_patterns).flatten().any(|h| h == s.name) {
        return Err(format!(
            "в ~/.ssh/config уже есть свой «Host {}» — переименуйте сервер или уберите ту запись",
            s.name
        ));
    }
    let mut before = String::new();
    let mut after = String::new();
    for line in rest.split_inclusive('\n') {
        if after.is_empty() && !is_general(line) {
            before.push_str(line);
        } else {
            after.push_str(line);
        }
    }
    if !before.is_empty() {
        if !before.ends_with('\n') {
            before.push('\n');
        }
        if !before.ends_with("\n\n") {
            before.push('\n');
        }
    }
    before.push_str(&alias_block(s));
    if !after.is_empty() {
        before.push('\n');
        before.push_str(&after);
    }
    Ok(before)
}

/// Убрать блок сервера. Блок без конца — ошибка: иначе вместе с ним пропали бы чужие записи.
pub fn remove_alias(config: &str, name: &str) -> Result<String, String> {
    let begin = format!("{BEGIN}{name} ");
    let end = format!("{BEGIN}{name}{END_SUFFIX}");
    let mut out = String::new();
    let mut inside = false;
    let mut skip_blank = false;
    for line in config.split_inclusive('\n') {
        if inside {
            // начало другого блока или второе начало — конец потерян
            if line.trim_end() == end {
                inside = false;
                skip_blank = true;
            } else if line.starts_with(BEGIN) {
                break;
            }
            continue;
        }
        if line.trim_end() == end {
            return Err(broken_block(name));
        }
        if line.starts_with(&begin) {
            inside = true;
            continue;
        }
        // пустая строка после блока поставлена вместе с ним
        if std::mem::take(&mut skip_blank) && line.trim().is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.push_str(line);
    }
    if inside {
        return Err(broken_block(name));
    }
    Ok(out)
}

fn broken_block(name: &str) -> String {
    format!(
        "в ~/.ssh/config повреждён блок «{BEGIN}{name}» (нет начала или конца) — удалите его руками; файл не изменён"
    )
}

pub fn config_path() -> PathBuf {
    ssh_dir().join("config")
}

/// Содержимое ~/.ssh/config; `None` — файла нет. Не прочитался — ошибка, а не пустой файл.
pub fn read_config() -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(config_path()) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", config_path().display())),
    }
}

/// Вернуть прежнее содержимое, если с тех пор файл не менял никто, кроме нас.
pub fn restore_config(before: Option<Vec<u8>>, ours: Option<Vec<u8>>) {
    let Ok(_lock) = crate::lock::FileLock::acquire(&config_path()) else { return };
    if read_config().ok() != Some(ours) {
        return;
    }
    let _ = match before {
        Some(b) => crate::lock::replace_file(&config_path(), &b, true),
        None => std::fs::remove_file(config_path()).map_err(|e| e.to_string()),
    };
}

/// Комментарии бывают в старой кодировке. Каждый байт вне ASCII такого файла временно заменяется символом из
/// частной области и возвращается при записи, поэтому чужие строки не меняются.
const RAW: u32 = 0xF700;

fn decode(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (
            bytes
                .iter()
                .map(|b| if b.is_ascii() { *b as char } else { char::from_u32(RAW + u32::from(*b)).unwrap_or('?') })
                .collect(),
            true,
        ),
    }
}

fn encode(text: &str, raw: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match (raw, u32::from(c)) {
            (true, n) if (RAW + 0x80..=RAW + 0xFF).contains(&n) => out.push((n - RAW) as u8),
            _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

fn edit_config(f: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    std::fs::create_dir_all(ssh_dir()).map_err(|e| e.to_string())?;
    let _lock = crate::lock::FileLock::acquire(&config_path())?;
    let current = read_config()?;
    let (text, raw) = decode(current.as_deref().unwrap_or_default());
    let next = encode(&f(&text)?, raw);
    if current.as_deref().unwrap_or_default() == next {
        return Ok(());
    }
    crate::lock::replace_file(&config_path(), &next, true)
}

pub fn write_alias(s: &Server) -> Result<(), String> {
    edit_config(|c| upsert_alias(c, s))
}

pub fn delete_alias(name: &str) -> Result<(), String> {
    if read_config()?.is_none() {
        return Ok(());
    }
    edit_config(|c| remove_alias(c, name))
}

/// Аргументы ssh для установки ключа: вход по паролю (его вводит человек), ключ дописывается, если его нет.
pub fn install_key_args(s: &Server, public_key: &str) -> Result<Vec<String>, String> {
    if !is_safe_public_key(public_key) {
        return Err("неожиданный формат ключа".into());
    }
    let remote = format!(
        "umask 077; mkdir -p ~/.ssh && touch ~/.ssh/authorized_keys && (grep -qxF '{k}' ~/.ssh/authorized_keys || {{ [ -z \"$(tail -c 1 ~/.ssh/authorized_keys)\" ] || echo >> ~/.ssh/authorized_keys; echo '{k}' >> ~/.ssh/authorized_keys; }}) && echo DECK_KEY_OK",
        k = public_key
    );
    Ok(vec![
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "PreferredAuthentications=keyboard-interactive,password".into(),
        "-p".into(),
        s.port.to_string(),
        format!("{}@{}", s.user, s.host),
        remote,
    ])
}

/// Аргументы ssh без вопросов к человеку: не пускает по ключу — ошибка.
pub fn batch_args(alias: &str, command: &str) -> Vec<String> {
    vec![
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=15".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        alias.into(),
        command.into(),
    ]
}

/// Команда на сервере в своей группе процессов: её можно остановить отдельным вызовом. Обрыв ssh без терминала
/// сам по себе работу на сервере не останавливает.
pub struct RemoteJob {
    pub command: String,
    pid_file: String,
}

impl RemoteJob {
    pub fn new(command: &str) -> RemoteJob {
        let pid_file = format!(".deck-job-{}", crate::lock::unique());
        let q = crate::recipes::shell_quote(command);
        RemoteJob {
            command: format!(
                "if command -v setsid >/dev/null 2>&1; then setsid -w sh -c 'echo $$ > ~/{pid_file}; exec \"${{SHELL:-sh}}\" -c \"$1\"' deck {q}; r=$?; rm -f ~/{pid_file}; exit $r; else \"${{SHELL:-sh}}\" -c {q}; fi"
            ),
            pid_file,
        }
    }

    /// Остановить на сервере (в фоне: вызов агента уже отменён и ждать ssh не должен).
    pub fn stop(self, alias: &str) {
        let f = self.pid_file;
        let alias = alias.to_string();
        let command = format!(
            "g=$(cat ~/{f} 2>/dev/null) || exit 0; kill -TERM -- \"-$g\" 2>/dev/null; sleep 3; kill -KILL -- \"-$g\" 2>/dev/null; rm -f ~/{f}"
        );
        std::thread::spawn(move || run_batch(&alias, &command, None));
    }
}

/// Выполнить команду на сервере и собрать вывод; `stdin` — что подать на вход (скрипт рецепта).
pub fn run_batch(alias: &str, command: &str, stdin: Option<&[u8]>) -> Result<Output, String> {
    use std::io::Write;
    let mut cmd = Command::new(ssh_program());
    crate::agent::hide_window(&mut cmd);
    let mut child = cmd
        .args(batch_args(alias, command))
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh: {e} (нужен OpenSSH-клиент)"))?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    child.wait_with_output().map_err(|e| format!("ssh: {e}"))
}

/// Действует ли блок Deck на самом деле: общие параметры в начале файла или в `Include` ssh читает раньше.
/// Старый ssh без `-G` — проверка пропускается.
pub fn check_effective(s: &Server) -> Result<(), String> {
    let mut cmd = Command::new(ssh_program());
    crate::agent::hide_window(&mut cmd);
    let Ok(out) = cmd.args(["-G", &s.name]).stdin(Stdio::null()).output() else { return Ok(()) };
    if !out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let value = |key: &str| {
        text.lines().find_map(|l| l.split_once(' ').filter(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.trim()))
    };
    let ip = |v: &str| v.parse::<std::net::IpAddr>().ok();
    let same = |key: &str, got: &str, want: &str| {
        let (g, w) = (got.to_ascii_lowercase(), want.trim_matches(['[', ']']).to_ascii_lowercase());
        // CanonicalizeHostname дописывает к короткому имени домен
        let longer = key == "hostname" && !w.contains('.') && !w.contains(':') && g.starts_with(&format!("{w}."));
        g == w || longer || (ip(&g).is_some() && ip(&g) == ip(&w))
    };
    for (key, want) in [("hostname", s.host.as_str()), ("user", s.user.as_str()), ("port", &s.port.to_string())] {
        if let Some(got) = value(key).filter(|got| !same(key, got, want)) {
            return Err(format!(
                "ssh {} пойдёт не туда: {key} = {got} вместо {want} — его задаёт другая запись в ~/.ssh/config (начало файла или Include)",
                s.name
            ));
        }
    }
    Ok(())
}

/// Пускает ли сервер по ключу.
pub fn check(alias: &str) -> Result<(), String> {
    let out = run_batch(alias, "true", None)?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            "ssh не прошёл".into()
        } else {
            err.lines().last().unwrap_or(&err).to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server { name: "s2".into(), host: "203.0.113.5".into(), ..Default::default() }
    }

    #[test]
    fn alias_insert_replace_remove() {
        let base = "Host github.com\n    User git\n";
        let once = upsert_alias(base, &server()).unwrap();
        assert!(once.starts_with(base));
        assert!(once.contains("Host s2\n    HostName 203.0.113.5\n    User root\n    Port 22\n"));
        let moved = Server { host: "198.51.100.7".into(), ..server() };
        let twice = upsert_alias(&once, &moved).unwrap();
        assert_eq!(twice.matches("Host s2").count(), 1);
        assert!(twice.contains("198.51.100.7") && !twice.contains("203.0.113.5"));
        let removed = remove_alias(&twice, "s2").unwrap();
        assert_eq!(removed.trim_end(), base.trim_end());
        for taken in ["Host s2\n", "Host\ts2\n", "HOST a s2\n", "Host=s2\n", "host = \"s2\"\n"] {
            assert!(upsert_alias(taken, &server()).is_err(), "{taken:?}");
        }
    }

    #[test]
    fn alias_before_general_records() {
        let base = "Host github.com\n    User git\n\nHost *\n    User bob\n    Port 2200\n";
        let once = upsert_alias(base, &server()).unwrap();
        assert!(once.find("Host s2").unwrap() < once.find("Host *").unwrap());
        assert_eq!(upsert_alias(&once, &server()).unwrap(), once, "повтор ничего не меняет");
        assert_eq!(remove_alias(&once, "s2").unwrap(), base);
    }

    #[test]
    fn broken_blocks_are_not_touched() {
        let tail = "Host b\n    User x\n";
        for bad in [format!("# deck:s2 — правит Deck\nHost s2\n{tail}"), format!("# deck:s2 end\n{tail}")] {
            assert!(upsert_alias(&bad, &server()).is_err());
            assert!(remove_alias(&bad, "s2").is_err());
        }
        // чужой блок не мешает
        assert!(remove_alias("# deck:s21 — правит Deck\nHost s21\n# deck:s21 end\n", "s2").is_ok());
    }

    #[test]
    fn old_encoding_survives() {
        let mut base = b"# \xf1\xe5\xf0\xe2\xe5\xf0\r\nHost prod\r\n    User u\r\n".to_vec();
        let (text, raw) = decode(&base);
        assert!(raw);
        let next = encode(&upsert_alias(&text, &server()).unwrap(), raw);
        assert!(next.starts_with(&base));
        assert!(String::from_utf8_lossy(&next).contains("правит Deck"));
        let (text, raw) = decode(&next);
        base.extend_from_slice(b"\n");
        assert_eq!(encode(&remove_alias(&text, "s2").unwrap(), raw), base);
    }

    #[test]
    fn key_safety() {
        assert!(is_safe_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB+x/y= deck@pc"));
        assert!(!is_safe_public_key("ssh-ed25519 AAA' ; rm -rf / '"));
        let args = install_key_args(&server(), "ssh-ed25519 AAAA deck@pc").unwrap();
        assert_eq!(args[6], "root@203.0.113.5");
        assert!(args[7].contains("grep -qxF 'ssh-ed25519 AAAA deck@pc'"));
    }
}
