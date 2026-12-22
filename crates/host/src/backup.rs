//! Ночные бэкапы в backupHour (время сервера) и копия на другой сервер.

use crate::clock;
use crate::config::BackupPeer;
use crate::supervisor::{log, Supervisor};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Сколько раз за ночь пробовать модуль, у которого бэкап не вышел.
const TRIES: u32 = 3;

pub async fn nightly_loop(sup: Arc<Supervisor>) {
    let mark = sup.env.paths.backups_root().join(".last");
    // повтор только неудавшихся: день, попытка, модули
    let mut retry: Option<(String, u32, BTreeSet<String>)> = None;
    loop {
        let today = clock::day_stamp();
        let last = std::fs::read_to_string(&mark).unwrap_or_default();
        if retry.as_ref().is_some_and(|(day, ..)| *day != today) {
            retry = None;
        }
        if clock::local_hour() >= sup.env.config.backup_hour && last.trim() != today {
            let (made, failed) = sup.nightly_backup(retry.as_ref().map(|(_, _, ids)| ids)).await;
            let tries = retry.as_ref().map(|(_, n, _)| *n).unwrap_or(0) + 1;
            if failed.is_empty() || tries >= TRIES {
                if !failed.is_empty() {
                    log(&format!("ночной бэкап не сделан за {TRIES} попытки: {failed:?}"));
                }
                let _ = std::fs::write(&mark, &today);
                retry = None;
            } else {
                retry = Some((today.clone(), tries, failed));
            }
            if let Some(peer) = sup.env.config.backup_peer.clone() {
                let domain = sup.env.config.domain.clone();
                let keep = sup.env.config.backup_keep.max(1);
                let _ = tokio::task::spawn_blocking(move || copy_to_peer(&peer, &domain, keep, &made)).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
}

/// scp свежих бэкапов на другой сервер (ssh-ключ root этого сервера должен быть добавлен там).
fn copy_to_peer(peer: &BackupPeer, domain: &str, keep: usize, made: &[(String, PathBuf)]) {
    let dir = if peer.dir.is_empty() { format!("/var/lib/proto-host/peer-backups/{domain}") } else { peer.dir.clone() };
    let ssh_opts = [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=20",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=4",
    ];
    for (id, file) in made {
        let remote = format!("{dir}/{id}");
        let mk = Command::new("ssh").args(ssh_opts).arg(&peer.ssh).arg(format!("mkdir -p '{remote}'")).output();
        match &mk {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                log(&format!("копия бэкапа {id} на {}: ssh не прошёл: {e}", peer.ssh));
                continue;
            }
            Err(e) => {
                log(&format!("копия бэкапа {id}: ssh: {e}"));
                continue;
            }
        }
        let cp =
            Command::new("scp").args(["-q"]).args(ssh_opts).arg(file).arg(format!("{}:{remote}/", peer.ssh)).output();
        match cp {
            Ok(o) if o.status.success() => {
                // лишние старые копии там же
                let _ = Command::new("ssh")
                    .args(ssh_opts)
                    .arg(&peer.ssh)
                    .arg(format!(
                        "ls -1 '{remote}'/*.zip 2>/dev/null | sort -r | tail -n +{} | xargs -r rm --",
                        keep + 1
                    ))
                    .output();
            }
            Ok(o) => log(&format!("копия бэкапа {id} на {}: {}", peer.ssh, String::from_utf8_lossy(&o.stderr).trim())),
            Err(e) => log(&format!("копия бэкапа {id}: scp: {e}")),
        }
    }
}
