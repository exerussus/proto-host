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

/// Вставить или заменить блок сервера. Чужой `Host <имя>` (не от Deck) — ошибка, его не трогаем.
pub fn upsert_alias(config: &str, s: &Server) -> Result<String, String> {
    let begin = format!("{BEGIN}{} ", s.name);
    let end = format!("{BEGIN}{}{END_SUFFIX}", s.name);
    let mut out = String::new();
    let mut inside = false;
    let mut replaced = false;
    for line in config.lines() {
        if !inside && line.starts_with(&begin) {
            inside = true;
            continue;
        }
        if inside {
            if line.trim_end() == end {
                inside = false;
                if !replaced {
                    out.push_str(&alias_block(s));
                    replaced = true;
                }
            }
            continue;
        }
        let t = line.trim();
        if let Some(hosts) = t.strip_prefix("Host ").or_else(|| t.strip_prefix("host ")) {
            if hosts.split_whitespace().any(|h| h == s.name) {
                return Err(format!(
                    "в ~/.ssh/config уже есть свой «Host {}» — переименуйте сервер или уберите ту запись",
                    s.name
                ));
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !replaced {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&alias_block(s));
    }
    Ok(out)
}

pub fn remove_alias(config: &str, name: &str) -> String {
    let begin = format!("{BEGIN}{name} ");
    let end = format!("{BEGIN}{name}{END_SUFFIX}");
    let mut out = String::new();
    let mut inside = false;
    for line in config.lines() {
        if !inside && line.starts_with(&begin) {
            inside = true;
            continue;
        }
        if inside {
            if line.trim_end() == end {
                inside = false;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub fn write_alias(s: &Server) -> Result<(), String> {
    let path = ssh_dir().join("config");
    std::fs::create_dir_all(ssh_dir()).map_err(|e| e.to_string())?;
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    let next = upsert_alias(&current, s)?;
    std::fs::write(&path, next).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn delete_alias(name: &str) -> Result<(), String> {
    let path = ssh_dir().join("config");
    let Ok(current) = std::fs::read_to_string(&path) else { return Ok(()) };
    std::fs::write(&path, remove_alias(&current, name)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Аргументы ssh для установки ключа: вход по паролю (его вводит человек), ключ дописывается, если его нет.
pub fn install_key_args(s: &Server, public_key: &str) -> Result<Vec<String>, String> {
    if !is_safe_public_key(public_key) {
        return Err("неожиданный формат ключа".into());
    }
    let remote = format!(
        "umask 077; mkdir -p ~/.ssh && touch ~/.ssh/authorized_keys && (grep -qxF '{k}' ~/.ssh/authorized_keys || echo '{k}' >> ~/.ssh/authorized_keys) && echo DECK_KEY_OK",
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
        let removed = remove_alias(&twice, "s2");
        assert_eq!(removed.trim_end(), base.trim_end());
        assert!(upsert_alias("Host s2\n  HostName x\n", &server()).is_err());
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
