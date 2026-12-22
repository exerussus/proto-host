//! Папка → временный zip (содержимое в корне архива); zip — как есть.

use crate::error::{PhError, Result};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

pub struct Packed {
    pub path: PathBuf,
    temporary: bool,
}

impl Drop for Packed {
    fn drop(&mut self) {
        if self.temporary {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// `require` — хотя бы один из файлов должен лежать в корне папки.
pub fn pack(source: &Path, require: &[&str]) -> Result<Packed> {
    if source.is_file() {
        let is_zip = source.extension().map(|e| e.eq_ignore_ascii_case("zip")).unwrap_or(false);
        if !is_zip {
            return Err(PhError::new(format!("«{}»: нужна папка или zip-файл", source.display())));
        }
        return Ok(Packed { path: source.to_path_buf(), temporary: false });
    }
    if !source.is_dir() {
        return Err(PhError::new(format!("нет папки или zip-файла «{}»", source.display())));
    }
    if !require.iter().any(|f| source.join(f).is_file()) {
        return Err(PhError::new(format!("в папке «{}» нет {}", source.display(), require.join(" или "))));
    }

    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path = std::env::temp_dir().join(format!("ph-{}-{nanos}.zip", std::process::id()));
    let packed = Packed { path, temporary: true };
    write_zip(source, &packed.path)
        .map_err(|e| PhError::new(format!("не удалось упаковать «{}»: {e}", source.display())))?;
    Ok(packed)
}

fn write_zip(source: &Path, target: &Path) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new(File::create(target)?);
    let base = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(true);
    let mut stack = vec![source.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            } else {
                eprintln!("пропущено (ссылка или не файл): {}", entry.path().display());
            }
        }
    }
    files.sort();
    for file in files {
        let rel = file.strip_prefix(source).map_err(|e| io::Error::other(e.to_string()))?;
        let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        zip.start_file(name, options_for(&file, base)?).map_err(zip_err)?;
        io::copy(&mut File::open(&file)?, &mut zip)?;
    }
    zip.finish().map_err(zip_err)?;
    Ok(())
}

#[cfg(unix)]
fn options_for(file: &Path, base: SimpleFileOptions) -> io::Result<SimpleFileOptions> {
    use std::os::unix::fs::PermissionsExt;
    Ok(base.unix_permissions(std::fs::metadata(file)?.permissions().mode() & 0o777))
}

#[cfg(not(unix))]
fn options_for(_file: &Path, base: SimpleFileOptions) -> io::Result<SimpleFileOptions> {
    Ok(base)
}

fn zip_err(e: zip::result::ZipError) -> io::Error {
    io::Error::other(e.to_string())
}
