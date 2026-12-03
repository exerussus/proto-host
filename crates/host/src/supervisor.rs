//! Все модули хоста: загрузка при старте, выкатка, вкл/выкл, откат, удаление, секреты, домены, бэкапы, маршруты.
//! Операции над набором модулей идут по очереди (`gate`); процессы ведёт [`Module`].

use crate::caddy::{self, ModuleRoute};
use crate::error::{HostError, HostResult};
use crate::paths::HostPaths;
use crate::runner::{Module, RunEnv};
use crate::sites::Sites;
use crate::{archive, bad, clock, files, isolation, manifest};
use protohost_contracts::{is_valid_id, normalize_domain, HostStatus, ModuleStatus, DOMAIN_RULE, ID_RULE};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct Supervisor {
    pub env: Arc<RunEnv>,
    pub sites: Sites,
    modules: Mutex<BTreeMap<String, Arc<Module>>>,
    gate: tokio::sync::Mutex<()>,
    started: i64,
    /// Последний собранный конфиг Caddy и удалось ли его загрузить.
    caddy: Mutex<(serde_json::Value, Option<String>)>,
    caddy_kick: tokio::sync::Notify,
    /// Последняя ошибка загрузки в Caddy, о которой уже написано в лог.
    caddy_logged: Mutex<Option<String>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub name: String,
    pub bytes: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Supervisor {
    pub fn new(env: Arc<RunEnv>) -> Arc<Supervisor> {
        Arc::new(Supervisor {
            sites: Sites::new(env.paths.clone(), env.config.clone()),
            env,
            modules: Mutex::new(BTreeMap::new()),
            gate: tokio::sync::Mutex::new(()),
            started: clock::now_secs(),
            caddy: Mutex::new((serde_json::Value::Null, Some("ещё не загружен".into()))),
            caddy_kick: tokio::sync::Notify::new(),
            caddy_logged: Mutex::new(None),
        })
    }

    fn paths(&self) -> &HostPaths {
        &self.env.paths
    }

    // -- жизненный цикл ----------------------------------------------------

    /// Прочитать модули с диска, ничего не запуская.
    pub fn load_without_start(&self) {
        let Ok(rd) = std::fs::read_dir(self.paths().modules()) else { return };
        for entry in rd.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) && is_valid_id(&id) {
                let m = Module::load(&id, self.env.clone());
                lock(&self.modules).insert(id, m);
            }
        }
    }

    pub async fn start_all(self: &Arc<Self>) -> std::io::Result<()> {
        self.paths().ensure_base()?;
        self.sites.ensure_base()?;
        self.load_without_start();
        for m in self.snapshot() {
            if m.state().enabled {
                m.start().await;
            }
        }
        self.update_routes();
        Ok(())
    }

    pub async fn stop_all(&self) {
        let all = self.snapshot();
        let mut tasks = Vec::new();
        for m in all {
            tasks.push(tokio::spawn(async move { m.stop().await }));
        }
        for t in tasks {
            let _ = t.await;
        }
    }

    pub fn check_memory(&self) {
        for m in self.snapshot() {
            m.check_memory();
        }
    }

    // -- запросы -------------------------------------------------------------

    pub fn snapshot(&self) -> Vec<Arc<Module>> {
        lock(&self.modules).values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> HostResult<Arc<Module>> {
        if !is_valid_id(id) {
            bad!("{ID_RULE}");
        }
        lock(&self.modules).get(id).cloned().ok_or_else(|| HostError::not_found(format!("модуля {id} нет")))
    }

    pub fn status(&self) -> HostStatus {
        HostStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            url: self.env.config.public_url(),
            uptime_seconds: clock::now_secs() - self.started,
            disk_free_mb: disk_free_mb(&self.paths().root),
            modules: self.snapshot().iter().map(|m| m.status()).collect(),
        }
    }

    pub fn is_known_domain(&self, host: &str) -> bool {
        let Some(d) = normalize_domain(host) else { return false };
        d == self.env.config.domain || self.domain_owner(&d).is_some()
    }

    /// Кто владеет доменом: «модуль X» или «сайт X».
    fn domain_owner(&self, d: &str) -> Option<String> {
        if let Some(m) = self.snapshot().iter().find(|m| m.state().domains.iter().any(|x| x == d)) {
            return Some(format!("модуль {}", m.id));
        }
        self.sites.all_domains().into_iter().find(|(x, _)| x == d).map(|(_, id)| format!("сайт {id}"))
    }

    // -- выкатка -------------------------------------------------------------

    /// Принять zip модуля: новый выпуск, переключиться на него, перезапустить. Новый модуль включается.
    pub async fn deploy(self: &Arc<Self>, id: &str, zip: &Path) -> HostResult<ModuleStatus> {
        if !is_valid_id(id) {
            bad!("{ID_RULE}");
        }
        let upload = self.paths().incoming().join(format!("{}-{}", id, rand_suffix()));
        let result = self.deploy_inner(id, zip, &upload).await;
        files::remove_dir_quiet(&upload);
        result
    }

    async fn deploy_inner(self: &Arc<Self>, id: &str, zip: &Path, upload: &Path) -> HostResult<ModuleStatus> {
        let (zip_c, up_c, id_c) = (zip.to_path_buf(), upload.to_path_buf(), id.to_string());
        tokio::task::spawn_blocking(move || -> HostResult<()> {
            archive::extract(&zip_c, &up_c)?;
            manifest::read(&up_c, &id_c)?;
            Ok(())
        })
        .await
        .map_err(|e| HostError::internal(e.to_string()))??;

        let _g = self.gate.lock().await;
        let existing = lock(&self.modules).get(id).cloned();
        let module = match existing {
            Some(m) => m,
            None => {
                std::fs::create_dir_all(self.paths().releases(id))?;
                let port = self.free_port();
                let m = Module::load(id, self.env.clone());
                m.update_state(|s| {
                    s.enabled = true;
                    s.port = port;
                })?;
                lock(&self.modules).insert(id.to_string(), m.clone());
                m
            }
        };

        let state = module.state();
        let release = state.releases.iter().max().copied().unwrap_or(0) + 1;
        std::fs::create_dir_all(self.paths().releases(id))?;
        std::fs::rename(upload, self.paths().release(id, release))?;
        let keep = self.env.config.keep_releases.max(1);
        let state = module.update_state(|s| {
            s.releases.push(release);
            s.current = release;
            let mut old: Vec<i64> = s.releases.iter().copied().filter(|r| *r != release).collect();
            old.sort_unstable_by(|a, b| b.cmp(a));
            for r in old.into_iter().skip(keep - 1) {
                files::remove_dir_quiet(&self.paths().release(id, r));
                s.releases.retain(|x| *x != r);
            }
        })?;
        module.log.write("host", &format!("выкачен выпуск {release}"));
        if state.enabled {
            module.restart().await;
        }
        self.update_routes();
        Ok(module.status())
    }

    pub async fn set_enabled(self: &Arc<Self>, id: &str, enabled: bool) -> HostResult<ModuleStatus> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        m.update_state(|s| s.enabled = enabled)?;
        if enabled {
            m.restart().await;
        } else {
            m.stop().await;
        }
        self.update_routes();
        Ok(m.status())
    }

    pub async fn restart(self: &Arc<Self>, id: &str) -> HostResult<ModuleStatus> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        if !m.state().enabled {
            bad!("модуль {id} выключен — ph on {id}");
        }
        m.restart().await;
        Ok(m.status())
    }

    pub async fn rollback(self: &Arc<Self>, id: &str) -> HostResult<ModuleStatus> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        let s = m.state();
        let Some(previous) = s.releases.iter().copied().filter(|r| *r < s.current).max() else {
            bad!("откатываться некуда: старших выпусков нет");
        };
        let s = m.update_state(|s| s.current = previous)?;
        m.log.write("host", &format!("откат на выпуск {previous}"));
        if s.enabled {
            m.restart().await;
        }
        self.update_routes();
        Ok(m.status())
    }

    /// Удалить модуль: процесс останавливается, папка уходит в trash (данные не стираются).
    pub async fn remove(self: &Arc<Self>, id: &str) -> HostResult<()> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        m.stop().await;
        lock(&self.modules).remove(id);
        self.update_routes();
        let target = self.paths().trash().join(format!("{id}-{}", clock::file_stamp()));
        std::fs::rename(self.paths().module(id), target)?;
        Ok(())
    }

    // -- свои домены ----------------------------------------------------------

    pub async fn set_domains(self: &Arc<Self>, id: &str, domains: Vec<String>) -> HostResult<ModuleStatus> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        let mut list: Vec<String> = Vec::new();
        for raw in domains {
            let Some(d) = normalize_domain(&raw) else { bad!("«{raw}»: {DOMAIN_RULE}") };
            if d == self.env.config.domain {
                bad!("{d} — адрес самого хоста");
            }
            if let Some(owner) = self.domain_owner(&d).filter(|o| *o != format!("модуль {id}")) {
                bad!("{d} уже занят: {owner}");
            }
            if !list.contains(&d) {
                list.push(d);
            }
        }
        list.sort();
        let text = if list.is_empty() {
            "свои домены сняты".to_string()
        } else {
            format!("свои домены: {}", list.join(", "))
        };
        m.update_state(|s| s.domains = list)?;
        m.log.write("host", &text);
        self.update_routes();
        Ok(m.status())
    }

    // -- секреты --------------------------------------------------------------

    pub fn secret_names(&self, id: &str) -> HostResult<Vec<String>> {
        self.get(id)?;
        let secrets: BTreeMap<String, String> = files::read_json(&self.paths().secrets(id))?.unwrap_or_default();
        Ok(secrets.into_keys().collect())
    }

    /// Пустое значение удаляет секрет. Включённый модуль перезапускается.
    pub async fn set_secrets(self: &Arc<Self>, id: &str, changes: BTreeMap<String, String>) -> HostResult<Vec<String>> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        let path = self.paths().secrets(id);
        let mut secrets: BTreeMap<String, String> = files::read_json(&path)?.unwrap_or_default();
        for (k, v) in changes {
            if !is_secret_name(&k) {
                bad!("имя секрета «{k}»: латиница, цифры и _, начинается с буквы, не PROTO_");
            }
            if v.is_empty() {
                secrets.remove(&k);
            } else {
                secrets.insert(k, v);
            }
        }
        files::write_json(&path, &secrets, 0o600)?;
        if m.state().enabled {
            m.restart().await;
        }
        Ok(secrets.into_keys().collect())
    }

    // -- бэкапы ---------------------------------------------------------------

    /// Архив папки данных модуля во временный файл (вызывающий удаляет). Процессы модуля на время снимка
    /// заморожены — файлы SQLite согласованы между собой, как после мгновенного выключения.
    pub async fn create_backup_file(&self, id: &str) -> HostResult<PathBuf> {
        let m = self.get(id)?;
        let data = self.paths().data(id);
        std::fs::create_dir_all(&data)?;
        let stage = self.paths().incoming().join(format!("snap-{id}-{}", rand_suffix()));
        m.pause(true);
        let copied = tokio::task::spawn_blocking({
            let (data, stage) = (data.clone(), stage.clone());
            move || copy_tree(&data, &stage)
        })
        .await;
        m.pause(false);
        if let Err(e) = copied.map_err(|e| HostError::internal(e.to_string())).and_then(|r| r.map_err(HostError::from))
        {
            files::remove_dir_quiet(&stage);
            return Err(e);
        }
        let file = self.paths().incoming().join(format!("backup-{id}-{}.zip", rand_suffix()));
        let packed = tokio::task::spawn_blocking({
            let (stage, file) = (stage.clone(), file.clone());
            move || archive::pack_dir(&stage, &file)
        })
        .await;
        files::remove_dir_quiet(&stage);
        match packed {
            Ok(Ok(())) => Ok(file),
            Ok(Err(e)) => {
                files::remove_file_quiet(&file);
                Err(e.into())
            }
            Err(e) => Err(HostError::internal(e.to_string())),
        }
    }

    /// Ночной бэкап всех модулей: backups/<id>/<дата>.zip, старые сверх backupKeep удаляются.
    /// Возвращает свежие файлы (для копии на другой сервер).
    pub async fn nightly_backup(&self) -> Vec<(String, PathBuf)> {
        let mut made = Vec::new();
        for m in self.snapshot() {
            let dir = self.paths().backups(&m.id);
            let target = dir.join(format!("{}.zip", clock::day_stamp()));
            let result = async {
                std::fs::create_dir_all(&dir)?;
                let tmp = self.create_backup_file(&m.id).await?;
                std::fs::rename(&tmp, &target)?;
                files::chmod(&target, 0o600)?;
                let mut old = self.backups(&m.id)?;
                old.sort_by(|a, b| b.name.cmp(&a.name));
                for b in old.into_iter().skip(self.env.config.backup_keep.max(1)) {
                    files::remove_file_quiet(&dir.join(format!("{}.zip", b.name)));
                }
                HostResult::Ok(())
            }
            .await;
            match result {
                Ok(()) => made.push((m.id.clone(), target)),
                Err(e) => log(&format!("бэкап {}: {e}", m.id)),
            }
        }
        made
    }

    pub fn backups(&self, id: &str) -> HostResult<Vec<BackupInfo>> {
        let dir = self.paths().backups(id);
        let mut list = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(stem) = name.strip_suffix(".zip") {
                    list.push(BackupInfo { name: stem.to_string(), bytes: e.metadata().map(|m| m.len()).unwrap_or(0) });
                }
            }
        }
        list.sort_by(|a, b| b.name.cmp(&a.name));
        Ok(list)
    }

    pub fn nightly_file(&self, id: &str, name: &str) -> HostResult<PathBuf> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            bad!("неверное имя бэкапа «{name}»");
        }
        let f = self.paths().backups(id).join(format!("{name}.zip"));
        if !f.is_file() {
            return Err(HostError::not_found(format!("у модуля {id} нет бэкапа {name}")));
        }
        Ok(f)
    }

    /// Заменить данные модуля содержимым zip. Прежние данные уходят в корзину.
    pub async fn restore(self: &Arc<Self>, id: &str, zip: &Path) -> HostResult<ModuleStatus> {
        let _g = self.gate.lock().await;
        let m = self.get(id)?;
        let stage = self.paths().incoming().join(format!("restore-{id}-{}", rand_suffix()));
        let unpacked = tokio::task::spawn_blocking({
            let (zip, stage) = (zip.to_path_buf(), stage.clone());
            move || archive::extract(&zip, &stage)
        })
        .await
        .map_err(|e| HostError::internal(e.to_string()))?;
        if let Err(e) = unpacked {
            files::remove_dir_quiet(&stage);
            return Err(e);
        }
        let enabled = m.state().enabled;
        m.stop().await;
        let data = self.paths().data(id);
        if data.exists() {
            let old = self.paths().trash().join(format!("{id}-data-{}", clock::file_stamp()));
            std::fs::rename(&data, &old)?;
        }
        std::fs::rename(&stage, &data)?;
        m.log.write("host", "данные восстановлены из бэкапа; прежние — в корзине");
        if self.env.isolate {
            if let Some(a) = isolation::lookup(&isolation::user_name(id)) {
                files::chown_tree(&data, a.uid, a.gid)?;
                files::chmod(&data, 0o700)?;
            }
        }
        if enabled {
            m.start().await;
        }
        Ok(m.status())
    }

    // -- сайты ------------------------------------------------------------------

    pub async fn site_commit(&self, id: &str, upload: &str) -> HostResult<protohost_contracts::SiteStatus> {
        let _g = self.sites.gate.lock().await;
        let n = self.sites.commit(id, upload)?;
        log(&format!("сайт {id}: релиз {n}"));
        self.update_routes();
        self.sites.status(id)
    }

    pub async fn site_rollback(&self, id: &str, to: Option<i64>) -> HostResult<protohost_contracts::SiteStatus> {
        let _g = self.sites.gate.lock().await;
        self.sites.rollback(id, to)?;
        self.update_routes();
        self.sites.status(id)
    }

    /// Домены сайта: первый — основной, `aliases` перенаправляются на него.
    pub async fn site_domains(
        &self,
        id: &str,
        domains: Vec<String>,
        aliases: Vec<String>,
    ) -> HostResult<protohost_contracts::SiteStatus> {
        let _g = self.gate.lock().await;
        let norm = |list: Vec<String>| -> HostResult<Vec<String>> {
            let mut out: Vec<String> = Vec::new();
            for raw in list {
                let Some(d) = normalize_domain(&raw) else { bad!("«{raw}»: {DOMAIN_RULE}") };
                if d == self.env.config.domain {
                    bad!("{d} — адрес самого хоста");
                }
                if let Some(owner) = self.domain_owner(&d).filter(|o| *o != format!("сайт {id}")) {
                    bad!("{d} уже занят: {owner}");
                }
                if !out.contains(&d) {
                    out.push(d);
                }
            }
            Ok(out)
        };
        let domains = norm(domains)?;
        let aliases: Vec<String> = norm(aliases)?.into_iter().filter(|a| !domains.contains(a)).collect();
        if domains.is_empty() && !aliases.is_empty() {
            bad!("перенаправлять некуда: у сайта нет основного домена");
        }
        self.sites.update_state(id, |s| {
            s.domains = domains;
            s.aliases = aliases;
            Ok(())
        })?;
        self.update_routes();
        self.sites.status(id)
    }

    /// Пути на домене сайта, которые уходят модулям: `/api` → модуль.
    pub async fn site_routes(
        &self,
        id: &str,
        routes: Vec<protohost_contracts::SiteRoute>,
    ) -> HostResult<protohost_contracts::SiteStatus> {
        let _g = self.gate.lock().await;
        let mut clean = Vec::new();
        for r in routes {
            let path = r.path.trim_end_matches('/').to_string();
            let ok = path.starts_with('/')
                && path.len() > 1
                && path.bytes().all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
                && !path.contains("//");
            if !ok {
                bad!("путь «{}»: вида /api — латиница, цифры, / - _ .", r.path);
            }
            self.get(&r.module)?;
            if clean.iter().any(|x: &protohost_contracts::SiteRoute| x.path == path) {
                bad!("путь {path} указан дважды");
            }
            clean.push(protohost_contracts::SiteRoute { path, module: r.module });
        }
        self.sites.update_state(id, |s| {
            s.routes = clean;
            Ok(())
        })?;
        self.update_routes();
        self.sites.status(id)
    }

    pub async fn site_remove(&self, id: &str) -> HostResult<()> {
        let _g = self.sites.gate.lock().await;
        self.sites.remove(id)?;
        self.update_routes();
        Ok(())
    }

    // -- маршруты --------------------------------------------------------------

    pub fn caddy_config(&self) -> serde_json::Value {
        let mut routes = Vec::new();
        for m in self.snapshot() {
            let s = m.state();
            if !s.enabled || s.port == 0 || s.current == 0 {
                continue;
            }
            routes.push(ModuleRoute {
                id: m.id.clone(),
                port: s.port,
                domains: s.domains.clone(),
                static_dir: m.static_root(),
            });
        }
        let mut sites = Vec::new();
        for info in self.sites.route_infos() {
            let routes = info
                .routes
                .iter()
                .filter_map(|(path, module)| {
                    let m = self.get(module).ok()?;
                    let s = m.state();
                    (s.enabled && s.current > 0 && s.port > 0).then(|| (path.clone(), s.port))
                })
                .collect();
            sites.push(caddy::SiteRoute { info, ports: routes });
        }
        caddy::build(&self.env.config, &routes, &sites)
    }

    pub fn caddy_state(&self) -> (serde_json::Value, Option<String>) {
        lock(&self.caddy).clone()
    }

    /// Пересобрать маршруты: записать caddy.json и попросить фоновую задачу загрузить его в Caddy.
    pub fn update_routes(&self) {
        let config = self.caddy_config();
        if let Err(e) = files::write_json(&self.paths().caddy_config(), &config, 0o644) {
            log(&format!("caddy.json: {e}"));
        }
        *lock(&self.caddy) = (config, Some("загружается".into()));
        self.caddy_kick.notify_one();
    }

    /// Фоновая задача: загружает свежий конфиг в Caddy; не вышло — повтор через 5 с.
    pub async fn caddy_loop(self: Arc<Self>) {
        loop {
            let (config, pending) = self.caddy_state();
            if pending.is_some() && !config.is_null() {
                match caddy::load(&self.env.config.caddy_admin, &config).await {
                    Ok(()) => {
                        let mut c = lock(&self.caddy);
                        if c.0 == config {
                            c.1 = None;
                        }
                        if lock(&self.caddy_logged).take().is_some() {
                            log("маршруты загружены в Caddy");
                        }
                    }
                    Err(e) => {
                        {
                            let mut logged = lock(&self.caddy_logged);
                            if logged.as_deref() != Some(e.as_str()) {
                                log(&format!("маршруты не загружены в Caddy: {e} (повтор каждые 5 с)"));
                                *logged = Some(e.clone());
                            }
                            lock(&self.caddy).1 = Some(e);
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                            _ = self.caddy_kick.notified() => {}
                        }
                        continue;
                    }
                }
            }
            self.caddy_kick.notified().await;
        }
    }

    fn free_port(&self) -> u16 {
        let used: Vec<u16> = self.snapshot().iter().map(|m| m.state().port).collect();
        let mut port = self.env.config.port_range_start;
        while used.contains(&port) || port == self.env.config.listen_port {
            port += 1;
        }
        port
    }
}

fn is_secret_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphabetic()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        && !name.starts_with("PROTO_")
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn rand_suffix() -> String {
    use rand::RngCore;
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn disk_free_mb(path: &Path) -> i64 {
    let Ok(c) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else { return 0 };
    // SAFETY: statvfs пишет только в переданную структуру.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) != 0 {
            return 0;
        }
        (s.f_bavail as u64 * s.f_frsize as u64 / (1024 * 1024)) as i64
    }
}

pub fn log(text: &str) {
    eprintln!("{} {text}", clock::log_stamp());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names() {
        assert!(is_secret_name("TG_TOKEN"));
        assert!(is_secret_name("a1"));
        assert!(!is_secret_name("1A"));
        assert!(!is_secret_name("PROTO_X"));
        assert!(!is_secret_name("A-B"));
        assert!(!is_secret_name(""));
    }
}
