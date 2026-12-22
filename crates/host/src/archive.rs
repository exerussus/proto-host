//! zip: распаковка без выхода за папку и упаковка папки.

use crate::error::{HostError, HostResult};
use std::fs::File;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use zip::write::SimpleFileOptions;

/// Сколько всего можно распаковать (защита от zip-бомбы).
pub struct Limits {
    pub bytes: u64,
    pub files: usize,
}

/// Выкатка и самообновление.
pub const RELEASE: Limits = Limits { bytes: 4 * 1024 * 1024 * 1024, files: 200_000 };

pub fn extract(archive: &Path, target: &Path, limits: &Limits) -> HostResult<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| HostError::bad("это не zip-архив"))?;
    if zip.len() > limits.files {
        return Err(HostError::bad(format!("в архиве слишком много файлов: больше {}", limits.files)));
    }
    std::fs::create_dir_all(target)?;
    let mut left = limits.bytes;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| HostError::bad(format!("архив не распаковался: {e}")))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(HostError::bad(format!("в архиве недопустимый путь «{}»", entry.name())));
        };
        let out = target.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = File::create(&out)?;
        // считаются настоящие байты: размер в заголовке архива пишет его составитель
        let n = io::copy(&mut io::Read::take(&mut entry, left.saturating_add(1)), &mut f)
            .map_err(|e| HostError::bad(format!("архив не распаковался: {e}")))?;
        if n > left {
            return Err(HostError::bad("архив слишком большой в распакованном виде"));
        }
        left -= n;
        if let Some(mode) = entry.unix_mode() {
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777));
        }
    }
    Ok(())
}

/// Папка → zip (содержимое в корне архива).
pub fn pack_dir(source: &Path, target: &Path) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new(File::create(target)?);
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(6))
        .large_file(true);
    let mut files = Vec::new();
    crate::files::walk(source, &mut |p, dir| {
        if !dir && std::fs::symlink_metadata(p)?.is_file() {
            files.push(p.to_path_buf());
        }
        Ok(())
    })?;
    files.sort();
    for file in files {
        let rel = file.strip_prefix(source).map_err(io::Error::other)?;
        let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        let mode = std::fs::metadata(&file)?.permissions().mode() & 0o777;
        zip.start_file(name, opts.unix_permissions(mode)).map_err(io::Error::other)?;
        io::copy(&mut File::open(&file)?, &mut zip)?;
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let base = std::env::temp_dir().join(format!("ph-arch-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "A").unwrap();
        std::fs::write(src.join("sub/b.txt"), "B").unwrap();
        let zip = base.join("x.zip");
        pack_dir(&src, &zip).unwrap();
        let out = base.join("out");
        extract(&zip, &out, &RELEASE).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B");
        assert!(extract(&zip, &base.join("o3"), &Limits { bytes: 1, files: 10 }).is_err());
        assert!(extract(&zip, &base.join("o4"), &Limits { bytes: 2, files: 1 }).is_err());
        std::fs::write(base.join("bad.zip"), "nope").unwrap();
        assert_eq!(extract(&base.join("bad.zip"), &base.join("o2"), &RELEASE).err().unwrap().status, 400);
        let _ = std::fs::remove_dir_all(&base);
    }
}
