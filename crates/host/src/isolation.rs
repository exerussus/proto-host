//! Модуль — под своим пользователем `ph-<id>`: чужие данные, секреты и код ему недоступны.
//! Работает, когда хост запущен от root; иначе модули идут от пользователя хоста (проверки на ПК).

use crate::files;
use std::ffi::CString;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub gid: u32,
}

pub fn is_root() -> bool {
    // SAFETY: без побочных эффектов.
    unsafe { libc::geteuid() == 0 }
}

/// Имя пользователя модуля: `ph-<id>`; длинные id укорачиваются с хешем (предел useradd — 32 символа).
pub fn user_name(id: &str) -> String {
    let name = format!("ph-{id}");
    if name.len() <= 32 {
        return name;
    }
    use sha2::{Digest, Sha256};
    let hash: String = Sha256::digest(id.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("ph-{}-{hash}", &id[..20])
}

pub fn lookup(name: &str) -> Option<Account> {
    // буфер getpwnam общий на процесс: без замка два модуля, запускаясь разом, получали бы чужой uid
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let c = CString::new(name).ok()?;
    // SAFETY: getpwnam возвращает указатель на статический буфер; читаем сразу, под замком.
    unsafe {
        let pw = libc::getpwnam(c.as_ptr());
        if pw.is_null() {
            return None;
        }
        Some(Account { uid: (*pw).pw_uid, gid: (*pw).pw_gid })
    }
}

/// Найти или создать системного пользователя модуля.
pub fn ensure_user(id: &str) -> Result<Account, String> {
    let a = find_or_create(id)?;
    if a.uid == 0 || a.gid == 0 {
        return Err(format!("{}: права root модулю не даются", user_name(id)));
    }
    Ok(a)
}

fn find_or_create(id: &str) -> Result<Account, String> {
    let name = user_name(id);
    if let Some(a) = lookup(&name) {
        return Ok(a);
    }
    let out = Command::new("useradd")
        .args(["--system", "--no-create-home", "--home-dir", "/nonexistent", "--shell", "/usr/sbin/nologin"])
        .arg(&name)
        .output()
        .map_err(|e| format!("useradd: {e}"))?;
    if !out.status.success() {
        return Err(format!("useradd {name}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    lookup(&name).ok_or_else(|| format!("пользователь {name} не появился"))
}

/// Права на папку модуля под пользователя `a`:
/// - modules/<id> — root, 0751 (Caddy проходит к статике, читать не может);
/// - releases — root:<группа модуля>, папки 0750, файлы 0640 (исполняемые 0750); static — всем на чтение;
/// - data и cache — владелец модуль, 0700; logs, state.json, secrets.json — только root.
pub fn secure_module_dir(module_dir: &Path, a: Account, static_dirs: &[std::path::PathBuf]) -> std::io::Result<()> {
    files::chmod(module_dir, 0o751)?;
    let releases = module_dir.join("releases");
    if releases.is_dir() {
        files::chmod(&releases, 0o751)?;
        files::walk(&releases, &mut |p, dir| {
            if p == releases {
                return Ok(());
            }
            std::os::unix::fs::lchown(p, Some(0), Some(a.gid))?;
            let meta = std::fs::symlink_metadata(p)?;
            if meta.file_type().is_symlink() {
                return Ok(());
            }
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            let new = if dir {
                0o751
            } else if mode & 0o111 != 0 {
                0o750
            } else {
                0o640
            };
            files::chmod(p, new)
        })?;
    }
    for s in static_dirs {
        if s.is_dir() {
            files::walk(s, &mut |p, dir| {
                if std::fs::symlink_metadata(p)?.file_type().is_symlink() {
                    return Ok(());
                }
                files::chmod(p, if dir { 0o755 } else { 0o644 })
            })?;
        }
    }
    for own in ["data", "cache"] {
        let dir = module_dir.join(own);
        std::fs::create_dir_all(&dir)?;
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(&dir)?.uid() != a.uid {
            files::chown_tree(&dir, a.uid, a.gid)?;
        }
        files::chmod(&dir, 0o700)?;
    }
    for private in ["logs", "state.json", "secrets.json"] {
        let p = module_dir.join(private);
        if p.exists() {
            files::chown_tree(&p, 0, 0)?;
            files::chmod(&p, if p.is_dir() { 0o700 } else { 0o600 })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(user_name("echo"), "ph-echo");
        let long = "a".repeat(32);
        let n = user_name(&long);
        assert!(n.len() <= 32, "{n}");
        assert!(n.starts_with("ph-aaaa"));
        assert_ne!(user_name(&"a".repeat(31)), user_name(&"a".repeat(32)));
    }
}
