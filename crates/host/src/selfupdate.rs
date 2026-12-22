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
    if let Err(e) = archive::extract(zip, &target, &archive::RELEASE) {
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

    // сборка под другую систему не должна заменить рабочую
    let out = std::process::Command::new(target.join("protohost")).arg("version").output();
    if !matches!(&out, Ok(o) if o.status.success() && !o.stdout.is_empty()) {
        files::remove_dir_quiet(&target);
        bad!("новая сборка не запускается на этом сервере — хост не изменён");
    }

    // эта версия работает: на неё и возвращаться, если новая не поднимется (отметку читает и установщик)
    let _ = std::fs::write(app_dir.join(".good"), "");

    // ссылка меняется атомарно: новая рядом, затем rename поверх
    let link = base.join("current");
    let tmp = base.join(format!("current.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&target, &tmp)?;
    std::fs::rename(&tmp, &link)?;
    watch_start(&app_dir, &link, &name);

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

/// Отдельная от хоста проверка: если за несколько минут новая версия не ответила, вернуть прежнюю.
/// Нет systemd-run — обновление идёт без неё.
fn watch_start(old: &Path, link: &Path, name: &str) {
    let script = r#"
port="$(sed -n 's/.*"listenPort": *\([0-9]*\).*/\1/p' "$1/host.json" | head -n 1)"
for _ in $(seq 1 90); do
  curl -fsS --max-time 5 "http://127.0.0.1:${port:-5080}/healthz" >/dev/null 2>&1 && exit 0
  sleep 2
done
echo "новая версия proto-host не ответила — возвращаю прежнюю"
ln -sfn "$2" "$3.back" && mv -T "$3.back" "$3"
systemctl reset-failed proto-host; systemctl restart proto-host
"#;
    let root = crate::paths::HostPaths::from_env().root;
    // файлом, а не строкой команды: в ней systemd сам подставил бы переменные
    let file = link.with_file_name("check-start.sh");
    let started = files::write_atomic(&file, script.trim_start().as_bytes(), 0o700).and_then(|()| {
        std::process::Command::new("systemd-run")
            .args(["--quiet", "--collect", "--on-active=30"])
            .arg(format!("--unit=proto-host-check-{name}"))
            .args(["/bin/bash".as_ref(), file.as_path(), root.as_path(), old, link])
            .output()
    });
    if !matches!(&started, Ok(o) if o.status.success()) {
        crate::supervisor::log("самообновление: проверка запуска не поставлена (нет systemd-run)");
    }
}
