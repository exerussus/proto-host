//! Самообновление: zip с новой сборкой → /opt/proto-host/releases/<время>, ссылка current переключается,
//! хост завершается, systemd поднимает новую версию. Держит 3 последних выпуска.

use crate::error::{HostError, HostResult};
use crate::{archive, bad, clock, files};
use std::path::Path;

pub async fn apply(zip: &Path) -> HostResult<String> {
    let zip = zip.to_path_buf();
    tokio::task::spawn_blocking(move || apply_blocking(&zip)).await.map_err(|e| HostError::internal(e.to_string()))?
}

fn apply_blocking(zip: &Path) -> HostResult<String> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let app_dir = exe.parent().ok_or_else(|| HostError::internal("нет папки хоста"))?.to_path_buf();
    let releases = app_dir.parent().ok_or_else(|| HostError::internal("нет папки выпусков"))?.to_path_buf();
    if releases.file_name().map(|n| n != "releases").unwrap_or(true) {
        bad!("хост запущен не из /opt/proto-host/releases — обновите установщиком");
    }
    let base = releases.parent().ok_or_else(|| HostError::internal("нет корня хоста"))?.to_path_buf();

    let name = clock::utc_release_stamp();
    let target = releases.join(&name);
    if let Err(e) = archive::extract(zip, &target) {
        files::remove_dir_quiet(&target);
        return Err(e);
    }
    for exe in ["protohost", "ph"] {
        let p = target.join(exe);
        if !p.is_file() {
            files::remove_dir_quiet(&target);
            bad!("в архиве нет файла {exe} — нужна папка сборки для linux-x64");
        }
        files::chmod(&p, 0o755)?;
    }

    // ссылка меняется атомарно: новая рядом, затем rename поверх
    let link = base.join("current");
    let tmp = base.join(format!("current.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&target, &tmp)?;
    std::fs::rename(&tmp, &link)?;

    let mut all: Vec<_> = std::fs::read_dir(&releases)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    all.sort();
    all.reverse();
    for old in all.into_iter().skip(3) {
        if old != app_dir {
            files::remove_dir_quiet(&old);
        }
    }
    crate::supervisor::log(&format!("самообновление: выпуск {name}, перезапуск"));
    Ok(name)
}
