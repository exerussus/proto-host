//! Файлы настроек на ПК правят сразу несколько программ (ph, Deck, страницы редактора): замок на время правки и
//! замена файла целиком через свой временный файл.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(15);

/// Замок на файл настроек: соседний `<имя>.lock`. Снимается сам, даже если программа упала.
pub struct FileLock {
    _file: File,
}

impl FileLock {
    pub fn acquire(target: &Path) -> Result<FileLock, String> {
        let path = sibling(target, ".lock");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let until = Instant::now() + WAIT;
        loop {
            match try_lock(&path) {
                Ok(Some(file)) => return Ok(FileLock { _file: file }),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(30)),
                Ok(None) => return Err(format!("{}: файл правит другая программа — повторите", target.display())),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

#[cfg(unix)]
fn try_lock(path: &Path) -> std::io::Result<Option<File>> {
    use std::os::fd::AsRawFd;
    let f = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    // SAFETY: дескриптор открыт и живёт дольше вызова.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(f));
    }
    let e = std::io::Error::last_os_error();
    if e.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(e)
    }
}

#[cfg(windows)]
fn try_lock(path: &Path) -> std::io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    // открыт без права совместного доступа: второй открыть не сможет
    match OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(path) {
        Ok(f) => Ok(Some(f)),
        Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn sibling(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Короткое имя, не повторяющееся между процессами и вызовами.
pub fn unique() -> String {
    use std::hash::{BuildHasher, Hasher};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(NEXT.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    format!("{:x}-{:016x}", std::process::id(), h.finish())
}

/// Записать файл целиком или не тронуть: временный файл рядом и переименование. Если `target` — ссылка,
/// меняется файл, на который она указывает. `private` — доступ только владельцу (Linux, macOS).
pub fn replace_file(target: &Path, bytes: &[u8], private: bool) -> Result<(), String> {
    use std::io::Write;
    let real = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
    let tmp = sibling(&real, &format!(".{}.tmp", unique()));
    let write = || -> std::io::Result<()> {
        let mut o = OpenOptions::new();
        o.create_new(true).write(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let _ = private;
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        rename(&tmp, &real)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", real.display())
    })
}

/// Отказ в доступе или файл занят другой программой (коды 32 и 33 Windows).
fn busy(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33))
}

/// На Windows файл может на миг держать читающая программа или антивирус.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut left = if cfg!(windows) { 20 } else { 0 };
    loop {
        match std::fs::rename(from, to) {
            Err(e) if left > 0 && busy(&e) => {
                left -= 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_edits_are_kept() {
        let dir = std::env::temp_dir().join(format!("deck-lock-{}", unique()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("n.txt");
        std::fs::write(&path, "0").unwrap();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        let _l = FileLock::acquire(&path).unwrap();
                        let n: u32 = std::fs::read_to_string(&path).unwrap().parse().unwrap();
                        replace_file(&path, (n + 1).to_string().as_bytes(), false).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "200");
        let _ = std::fs::remove_dir_all(dir);
    }
}
