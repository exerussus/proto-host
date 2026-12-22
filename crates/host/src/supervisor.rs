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
use std::collections::{BTreeMap, BTreeSet};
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
    /// Сборка, запись и публикация маршрутов — одним действием; внутри — последний caddy.json, который Caddy принял.
    caddy_file: Mutex<Option<Vec<u8>>>,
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
            caddy_file: Mutex::new(None),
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
        for info in self.sites.route_infos() {
            // релиз опубликован до появления проверки: недопустимое в маршруты не попадёт — сказать об этом
            if let Err(e) = info.settings.validate() {
                log(&format!("сайт {}: proto-site.json — {e}; пропущено", info.id));
            }
        }
        self.update_routes();
        Ok(())
    }

    pub async fn stop_all(&self) {
        self.env.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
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
            disk_free_mb: (files::disk_free(&self.paths().root) / (1024 * 1024)) as i64,
            modules: self.snapshot().iter().map(|m| m.status()).collect(),
        }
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
            archive::extract(&zip_c, &up_c, &archive::RELEASE)?;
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
        let previous = state.current;
        std::fs::create_dir_all(self.paths().releases(id))?;
        // номер больше и записанных, и лежащих на диске: папка от прерванной выкатки не должна мешать следующей
        let on_disk = files::numbered(&self.paths().releases(id)).into_iter().max().unwrap_or(0);
        let release = state.releases.iter().max().copied().unwrap_or(0).max(on_disk) + 1;
        std::fs::rename(upload, self.paths().release(id, release))?;
        let keep = self.env.config.keep_releases.max(1);
        let state = module.update_state(|s| {
            s.releases.push(release);
            s.current = release;
            s.releases = files::keep_newest(&s.releases, release, previous, keep);
        })?;
        module.log.write("host", &format!("выкачен выпуск {release}"));
        if state.enabled {
            module.restart().await;
        }
        self.update_routes();
        // лишнее — после перезапуска: до него из прежней папки ещё работает процесс
        for n in files::numbered(&self.paths().releases(id)) {
            if !state.releases.contains(&n) {
                files::remove_dir_quiet(&self.paths().release(id, n));
            }
        }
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
        let target = self.paths().trash_entry(id)?;
        m.stop().await;
        lock(&self.modules).remove(id);
        self.update_routes();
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
        let stage = self.paths().incoming().join(format!("snap-{id}-{}", rand_suffix()));
        let copied = m
            .while_frozen({
                let (data, stage, env) = (self.paths().data(id), stage.clone(), self.env.clone());
                move || {
                    // не create_dir_all: модуль могли удалить, папку заново создавать нельзя
                    match std::fs::create_dir(&data) {
                        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
                        _ => {}
                    }
                    let budget = files::disk_free(&env.paths.incoming()) / 10 * 9;
                    let stop = || env.stopping.load(std::sync::atomic::Ordering::Relaxed);
                    Ok(files::copy_tree(&data, &stage, budget, &stop)?)
                }
            })
            .await;
        if let Err(e) = copied {
            files::remove_dir_quiet(&stage);
            return Err(e);
        }
        let file = self.paths().incoming().join(format!("backup-{id}-{}.zip", rand_suffix()));
        let packed = tokio::task::spawn_blocking({
            let (stage, file) = (stage.clone(), file.clone());
            move || {
                let r = archive::pack_dir(&stage, &file);
                files::remove_dir_quiet(&stage);
                r
            }
        })
        .await
        .map_err(|e| HostError::internal(e.to_string()))?;
        if let Err(e) = packed {
            files::remove_file_quiet(&file);
            return Err(e.into());
        }
        Ok(file)
    }

    /// Ночной бэкап: backups/<id>/<дата>.zip, старые сверх backupKeep удаляются. `only` — только эти модули
    /// (повтор неудавшихся). Возвращает свежие файлы (для копии на другой сервер) и id, у которых не вышло.
    pub async fn nightly_backup(&self, only: Option<&BTreeSet<String>>) -> (Vec<(String, PathBuf)>, BTreeSet<String>) {
        {
            // файлы брошенных публикаций; под тем же замком, что и сборка релизов
            let _g = self.sites.gate.lock().await;
            self.sites.clean();
        }
        let mut made = Vec::new();
        let mut failed = BTreeSet::new();
        for m in self.snapshot() {
            if only.is_some_and(|o| !o.contains(&m.id)) {
                continue;
            }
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
                Err(e) if e.status == 404 => {}
                Err(e) => {
                    log(&format!("бэкап {}: {e}", m.id));
                    m.log.write("host", &format!("ночной бэкап не сделан: {e}"));
                    failed.insert(m.id.clone());
                }
            }
        }
        (made, failed)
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
        let result = self.restore_from(&m, zip, &stage).await;
        // здесь только недораспакованное: прежние данные в эту папку не попадают никогда
        files::remove_dir_quiet(&stage);
        result?;
        Ok(m.status())
    }

    async fn restore_from(&self, m: &Arc<Module>, zip: &Path, stage: &Path) -> HostResult<()> {
        let id = m.id.clone();
        // всё долгое и всё, что может не получиться, — до остановки модуля
        tokio::task::spawn_blocking({
            let (zip, stage, id, env) = (zip.to_path_buf(), stage.to_path_buf(), id.clone(), self.env.clone());
            move || {
                // предел — место на диске, а не размер выкатки: свой же большой бэкап должен восстановиться
                let limits =
                    archive::Limits { bytes: files::disk_free(&env.paths.incoming()) / 10 * 9, files: 5_000_000 };
                archive::extract(&zip, &stage, &limits)?;
                if env.isolate {
                    let a = isolation::ensure_user(&id).map_err(HostError::internal)?;
                    files::chown_tree(&stage, a.uid, a.gid)?;
                }
                files::chmod(&stage, 0o700)?;
                HostResult::Ok(())
            }
        })
        .await
        .map_err(|e| HostError::internal(e.to_string()))??;

        let data = self.paths().data(&id);
        let trashed = self.paths().trash_entry(&format!("{id}-data"))?;
        let stage = stage.to_path_buf();
        m.while_stopped(move || {
            if !data.exists() {
                return Ok(std::fs::rename(&stage, &data)?);
            }
            // готовое — сначала в корзину, затем обмен с data одним действием: папка data есть в любой момент, а
            // прежние данные сразу лежат в корзине. Второго шага, который мог бы сорваться и потерять их, нет
            std::fs::rename(&stage, &trashed)?;
            if files::exchange(&trashed, &data) {
                return Ok(());
            }
            let old = trashed.with_extension("old");
            if let Err(e) = std::fs::rename(&data, &old) {
                files::remove_dir_quiet(&trashed);
                return Err(e.into());
            }
            if let Err(e) = std::fs::rename(&trashed, &data) {
                std::fs::rename(&old, &data)?;
                return Err(e.into());
            }
            Ok(())
        })
        .await?;
        m.log.write("host", "данные восстановлены из бэкапа; прежние — в корзине");
        Ok(())
    }

    // -- сайты ------------------------------------------------------------------

    pub async fn site_commit(self: &Arc<Self>, id: &str, upload: &str) -> HostResult<protohost_contracts::SiteStatus> {
        let _g = self.sites.gate.lock().await;
        // сборка релиза и удаление старых — тысячи файлов: не в потоке обработки запросов
        let (me, id, upload) = (self.clone(), id.to_string(), upload.to_string());
        tokio::task::spawn_blocking(move || {
            let n = me.sites.commit(&id, &upload)?;
            log(&format!("сайт {id}: релиз {n}"));
            me.update_routes();
            me.sites.status(&id)
        })
        .await
        .map_err(|e| HostError::internal(e.to_string()))?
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
        let present = self.sites.state(id)?.routes;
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
            // прежний путь на удалённый модуль не мешает менять остальные
            if !present.iter().any(|x| x.path == path && x.module == r.module) {
                self.get(&r.module)?;
            }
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
        // порт — только у работающего по настройкам модуля; остальным Caddy отвечает 503, а не «не найдено»:
        // клиент не должен принять выключенный модуль за пустые данные
        let port_of = |m: &Module| {
            let s = m.state();
            (s.enabled && s.port > 0 && s.current > 0).then_some(s.port)
        };
        let mut routes = Vec::new();
        for m in self.snapshot() {
            routes.push(ModuleRoute {
                id: m.id.clone(),
                port: port_of(&m),
                domains: m.state().domains,
                static_dir: m.static_root(),
            });
        }
        let mut sites = Vec::new();
        for info in self.sites.route_infos() {
            let ports = info
                .routes
                .iter()
                .map(|(path, module)| (path.clone(), self.get(module).ok().and_then(|m| port_of(&m))))
                .collect();
            sites.push(caddy::SiteRoute { info, ports });
        }
        caddy::build(&self.env.config, &routes, &sites)
    }

    pub fn caddy_state(&self) -> (serde_json::Value, Option<String>) {
        lock(&self.caddy).clone()
    }

    /// Пересобрать маршруты: записать caddy.json и попросить фоновую задачу загрузить его в Caddy.
    pub fn update_routes(&self) {
        let mut good = lock(&self.caddy_file);
        let config = self.caddy_config();
        if good.is_none() {
            *good = std::fs::read(self.paths().caddy_config()).ok();
        }
        if let Err(e) = files::write_json(&self.paths().caddy_config(), &config, 0o644) {
            log(&format!("caddy.json: {e}"));
        }
        *lock(&self.caddy) = (config, Some("загружается".into()));
        self.caddy_kick.notify_one();
    }

    /// Caddy отверг конфиг: на диск возвращается последний принятый — с отвергнутым Caddy не поднялся бы после
    /// перезапуска, и легли бы все сайты.
    fn keep_good_routes(&self, rejected: &serde_json::Value) {
        let good = lock(&self.caddy_file);
        if lock(&self.caddy).0 != *rejected {
            return;
        }
        if let Some(bytes) = good.as_deref() {
            if let Err(e) = files::write_atomic(&self.paths().caddy_config(), bytes, 0o644) {
                log(&format!("caddy.json: {e}"));
            }
        }
    }

    /// Caddy принял конфиг: он же должен лежать на диске — после отказа там мог остаться прежний.
    fn accept_routes(&self, config: &serde_json::Value) {
        let Ok(bytes) = serde_json::to_vec_pretty(config) else { return };
        let mut good = lock(&self.caddy_file);
        let path = self.paths().caddy_config();
        if lock(&self.caddy).0 == *config && std::fs::read(&path).ok().as_deref() != Some(&bytes) {
            if let Err(e) = files::write_atomic(&path, &bytes, 0o644) {
                log(&format!("caddy.json: {e}"));
            }
        }
        *good = Some(bytes);
    }

    /// Фоновая задача: загружает свежий конфиг в Caddy; не вышло — повтор через 5 с.
    pub async fn caddy_loop(self: Arc<Self>) {
        loop {
            let (config, pending) = self.caddy_state();
            if pending.is_some() && !config.is_null() {
                match caddy::load(&self.env.config.caddy_admin, &config).await {
                    Ok(()) => {
                        self.accept_routes(&config);
                        let mut c = lock(&self.caddy);
                        if c.0 == config {
                            c.1 = None;
                        }
                        if lock(&self.caddy_logged).take().is_some() {
                            log("маршруты загружены в Caddy");
                        }
                    }
                    Err(e) => {
                        if e.rejected {
                            self.keep_good_routes(&config);
                        }
                        let e = e.message;
                        {
                            let mut logged = lock(&self.caddy_logged);
                            if logged.as_deref() != Some(e.as_str()) {
                                log(&format!("маршруты не загружены в Caddy: {e} (повтор каждые 5 с)"));
                                *logged = Some(e.clone());
                            }
                            let mut c = lock(&self.caddy);
                            if c.0 == config {
                                c.1 = Some(e);
                            }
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
        // порт может держать и чужая программа: тогда трафик нового модуля достался бы ей
        let busy = |p: u16| std::net::TcpListener::bind(("127.0.0.1", p)).is_err();
        while port < u16::MAX && (used.contains(&port) || port == self.env.config.listen_port || busy(port)) {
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

pub fn rand_suffix() -> String {
    use rand::RngCore;
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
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
