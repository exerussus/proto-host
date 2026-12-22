//! Файлы: атомарная запись JSON, права, рекурсивные chown и chmod.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub fn read_json<T: DeserializeOwned>(path: &Path) -> std::io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
            serde_json::from_slice(bytes)
                .map(Some)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Через временный файл; `mode` — права нового файла.
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T, mode: u32) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    write_atomic(path, &bytes, mode)
}

pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = temp_name(path);
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().inspect_err(|_| remove_file_quiet(&tmp))?;
    // имя тоже должно пережить пропажу питания
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Временное имя рядом: своё у каждой записи, чтобы две одновременные не писали в один файл.
pub fn temp_name(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!("tmp{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// Сбросить на диск всё записанное в файловую систему папки.
pub fn sync_dir_fs(dir: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let d = std::fs::File::open(dir)?;
    // SAFETY: дескриптор открыт.
    if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn chmod(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Владелец всего дерева. Дерево может принадлежать модулю и меняться во время обхода, поэтому каждая папка
/// открывается без перехода по ссылкам и дальше используется по дескриптору: подмена папки ссылкой не уведёт
/// root наружу. Корень меняется последним — по нему видно, что обход дошёл до конца.
pub fn chown_tree(root: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return std::os::unix::fs::lchown(root, Some(uid), Some(gid));
    }
    let dir = open_dir(root)?;
    chown_dir(&dir, uid, gid, 0)
}

fn chown_dir(dir: &std::fs::File, uid: u32, gid: u32, depth: usize) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    check_depth(depth)?;
    for entry in std::fs::read_dir(fd_path(dir))? {
        let entry = entry?;
        match open_dir(&fd_path(dir).join(entry.file_name())) {
            Ok(sub) => chown_dir(&sub, uid, gid, depth + 1)?,
            // файл, ссылка или уже удалено
            Err(_) => {
                let name = std::ffi::CString::new(entry.file_name().as_bytes()).map_err(std::io::Error::other)?;
                // SAFETY: дескриптор и строка живут дольше вызова.
                let r = unsafe { libc::fchownat(dir.as_raw_fd(), name.as_ptr(), uid, gid, libc::AT_SYMLINK_NOFOLLOW) };
                if r != 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(e);
                    }
                }
            }
        }
    }
    std::os::unix::fs::fchown(dir, Some(uid), Some(gid))
}

/// Копия дерева недоверенного владельца: только обычные файлы и папки, без перехода по ссылкам (см. `chown_tree`),
/// не больше `budget` байт. `stop` прерывает копию.
pub fn copy_tree(from: &Path, to: &Path, budget: u64, stop: &dyn Fn() -> bool) -> std::io::Result<()> {
    let dir = open_dir(from)?;
    let mut left = budget;
    copy_dir(&dir, to, &mut left, stop, 0)
}

fn copy_dir(
    from: &std::fs::File,
    to: &Path,
    left: &mut u64,
    stop: &dyn Fn() -> bool,
    depth: usize,
) -> std::io::Result<()> {
    check_depth(depth)?;
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(fd_path(from))? {
        if stop() {
            return Err(stopped());
        }
        let entry = entry?;
        let source = fd_path(from).join(entry.file_name());
        let target = to.join(entry.file_name());
        if let Ok(sub) = open_dir(&source) {
            copy_dir(&sub, &target, left, stop, depth + 1)?;
            continue;
        }
        // O_NONBLOCK: именованный канал не должен остановить бэкап
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&source);
        let mut file = match opened {
            Ok(f) => f,
            Err(e) => match std::fs::symlink_metadata(&source) {
                Ok(m) if m.is_file() => return Err(e),
                _ => continue,
            },
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            continue;
        }
        let mut out = std::fs::File::create(&target)?;
        loop {
            // кусками: копия одного большого файла тоже должна прерываться
            let n = std::io::copy(&mut std::io::Read::take(&mut file, (*left + 1).min(COPY_STEP)), &mut out)?;
            if n > *left {
                return Err(std::io::Error::other("не хватает места на диске для копии данных"));
            }
            *left -= n;
            if n == 0 {
                break;
            }
            if stop() {
                return Err(stopped());
            }
        }
        out.set_permissions(std::fs::Permissions::from_mode(meta.permissions().mode() & 0o777))?;
    }
    Ok(())
}

const COPY_STEP: u64 = 64 * 1024 * 1024;

fn stopped() -> std::io::Error {
    std::io::Error::other("копирование прервано: хост останавливается")
}

const MAX_DEPTH: usize = 200;

fn check_depth(depth: usize) -> std::io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(std::io::Error::other(format!("слишком глубокие папки: больше {MAX_DEPTH}")));
    }
    Ok(())
}

/// Папка без перехода по ссылке в последней части пути.
fn open_dir(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// Путь к уже открытой папке: ведёт к ней, даже если её переименовали или подменили.
fn fd_path(dir: &std::fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

/// Поменять местами две папки одним действием; не умеет файловая система — `false`.
pub fn exchange(a: &Path, b: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(a), Ok(b)) =
        (std::ffi::CString::new(a.as_os_str().as_bytes()), std::ffi::CString::new(b.as_os_str().as_bytes()))
    else {
        return false;
    };
    const RENAME_EXCHANGE: libc::c_uint = 2;
    // SAFETY: строки живут дольше вызова.
    unsafe {
        libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), RENAME_EXCHANGE) == 0
    }
}

/// Номера выпусков, лежащих в папке: `7/`, `7.json`.
pub fn numbered(dir: &Path) -> Vec<i64> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<i64> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.strip_suffix(".json").unwrap_or(&name).parse().ok()
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Какие выпуски хранить: новый, прежний рабочий (он ещё отдаётся, и к нему откатываются) и самые новые из
/// остальных — всего `keep`.
pub fn keep_newest(all: &[i64], new: i64, previous: i64, keep: usize) -> Vec<i64> {
    let mut rest: Vec<i64> = all.iter().copied().filter(|r| *r != new && *r != previous).collect();
    rest.sort_unstable_by(|a, b| b.cmp(a));
    let had_previous = previous != new && all.contains(&previous);
    let mut out: Vec<i64> =
        std::iter::once(new).chain(had_previous.then_some(previous)).chain(rest).take(keep.max(1)).collect();
    out.sort_unstable();
    out
}

/// Свободно на диске, байт.
pub fn disk_free(path: &Path) -> u64 {
    disk_space(path).0
}

/// (свободно, всего) на диске, байт.
pub fn disk_space(path: &Path) -> (u64, u64) {
    let Ok(c) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else { return (0, 0) };
    // SAFETY: statvfs пишет только в переданную структуру.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) != 0 {
            return (0, 0);
        }
        (s.f_bavail as u64 * s.f_frsize as u64, s.f_blocks as u64 * s.f_frsize as u64)
    }
}

/// Обход дерева: (путь, это папка). Ссылки не обходятся.
pub fn walk(root: &Path, f: &mut dyn FnMut(&Path, bool) -> std::io::Result<()>) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(root)?;
    let is_dir = meta.is_dir();
    f(root, is_dir)?;
    if is_dir {
        for entry in std::fs::read_dir(root)? {
            walk(&entry?.path(), f)?;
        }
    }
    Ok(())
}

pub fn remove_dir_quiet(dir: &Path) {
    if dir.exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub fn remove_file_quiet(file: &Path) {
    let _ = std::fs::remove_file(file);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_previous_release() {
        assert_eq!(keep_newest(&[1, 2, 3, 4], 4, 1, 3), [1, 3, 4]);
        assert_eq!(keep_newest(&[1, 2, 3, 4], 4, 3, 3), [2, 3, 4]);
        assert_eq!(keep_newest(&[1, 2], 2, 1, 1), [2]);
        assert_eq!(keep_newest(&[1], 1, 0, 3), [1]);
    }

    #[test]
    fn copy_does_not_leave_the_tree() {
        let base = std::env::temp_dir().join(format!("ph-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("data");
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::create_dir_all(base.join("secret")).unwrap();
        std::fs::write(base.join("secret/key"), "K").unwrap();
        std::fs::write(src.join("a/b/f"), "12345").unwrap();
        std::os::unix::fs::symlink(base.join("secret"), src.join("dir-link")).unwrap();
        std::os::unix::fs::symlink(base.join("secret/key"), src.join("file-link")).unwrap();
        let fifo = std::ffi::CString::new(src.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let out = base.join("out");
        copy_tree(&src, &out, 100, &|| false).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a/b/f")).unwrap(), "12345");
        let names: Vec<_> = std::fs::read_dir(&out).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["a"]);
        assert!(copy_tree(&src, &base.join("o2"), 4, &|| false).is_err(), "предел размера");
        assert!(copy_tree(&src, &base.join("o3"), 100, &|| true).is_err(), "остановка");
        assert!(copy_tree(&src.join("dir-link"), &base.join("o4"), 100, &|| false).is_err());

        std::fs::create_dir_all(base.join("x")).unwrap();
        std::fs::write(base.join("x/1"), "x").unwrap();
        if exchange(&base.join("x"), &out) {
            assert!(out.join("1").is_file() && base.join("x/a").is_dir());
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
