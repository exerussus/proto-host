//! Файлы: атомарная запись JSON, права, рекурсивные chown и chmod.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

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
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)
}

pub fn chmod(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Владелец всего дерева (ссылки не разыменовываются).
pub fn chown_tree(root: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    walk(root, &mut |p, _| std::os::unix::fs::lchown(p, Some(uid), Some(gid)))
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
