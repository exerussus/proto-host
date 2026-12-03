//! Один модуль: процесс, его лог, перезапуск при падении (1, 2, 5, 10, 30 с), остановка после 10 падений
//! за 10 минут, лимит памяти. Запуск и остановка идут по очереди через `gate`.

use crate::cgroup::{self, Cgroups, ModuleCgroup};
use crate::config::HostConfig;
use crate::error::{HostError, HostResult};
use crate::isolation::{self, Account};
use crate::modlog::ModuleLog;
use crate::paths::{resolve_inside, HostPaths};
use crate::{clock, files, manifest};
use protohost_contracts::{states, ModuleManifest, ModuleStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

const BACKOFF_SECONDS: [u64; 5] = [1, 2, 5, 10, 30];
const CRASH_LIMIT: usize = 10;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
const MEMORY_ERROR: &str = "превышен лимит памяти";

/// state.json модуля (формат прежнего хоста).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModuleState {
    pub enabled: bool,
    pub current: i64,
    pub releases: Vec<i64>,
    pub port: u16,
    pub domains: Vec<String>,
}

/// Общее для всех модулей окружение запуска.
pub struct RunEnv {
    pub paths: HostPaths,
    pub config: Arc<HostConfig>,
    /// Модули под своими пользователями.
    pub isolate: bool,
    pub cgroups: Option<Cgroups>,
}

struct Runtime {
    status: &'static str,
    pid: Option<u32>,
    exited: Option<watch::Receiver<bool>>,
    stopping: bool,
    /// Растёт при каждом запуске и остановке: отложенный перезапуск со старым номером не выполняется.
    generation: u64,
    crashes: VecDeque<Instant>,
    restarts: i64,
    last_error: Option<String>,
    started_at: Option<i64>,
    memory_bytes: u64,
    manifest: Option<ModuleManifest>,
    cgroup: Option<ModuleCgroup>,
    oom_seen: u64,
    paused: bool,
}

pub struct Module {
    pub id: String,
    env: Arc<RunEnv>,
    pub log: ModuleLog,
    state: Mutex<ModuleState>,
    rt: Mutex<Runtime>,
    gate: tokio::sync::Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Module {
    pub fn load(id: &str, env: Arc<RunEnv>) -> Arc<Module> {
        let paths = &env.paths;
        let state: ModuleState = files::read_json(&paths.state(id)).ok().flatten().unwrap_or_default();
        let mut rt = Runtime {
            status: if state.current == 0 { states::NO_RELEASE } else { states::OFF },
            pid: None,
            exited: None,
            stopping: false,
            generation: 0,
            crashes: VecDeque::new(),
            restarts: 0,
            last_error: None,
            started_at: None,
            memory_bytes: 0,
            manifest: None,
            cgroup: None,
            oom_seen: 0,
            paused: false,
        };
        if state.current > 0 {
            match manifest::read(&paths.release(id, state.current), id) {
                Ok(m) => rt.manifest = Some(m),
                Err(e) => rt.last_error = Some(e.message),
            }
        }
        Arc::new(Module {
            id: id.to_string(),
            log: ModuleLog::new(paths.logs(id)),
            env,
            state: Mutex::new(state),
            rt: Mutex::new(rt),
            gate: tokio::sync::Mutex::new(()),
        })
    }

    pub fn state(&self) -> ModuleState {
        lock(&self.state).clone()
    }

    /// Изменить состояние и сохранить state.json.
    pub fn update_state(&self, f: impl FnOnce(&mut ModuleState)) -> HostResult<ModuleState> {
        let mut s = lock(&self.state);
        f(&mut s);
        files::write_json(&self.env.paths.state(&self.id), &*s, 0o600)?;
        Ok(s.clone())
    }

    pub fn manifest(&self) -> Option<ModuleManifest> {
        lock(&self.rt).manifest.clone()
    }

    /// Папка статики текущего выпуска.
    pub fn static_root(&self) -> Option<PathBuf> {
        let current = self.state().current;
        let m = self.manifest()?;
        let dir = m.r#static.filter(|s| !s.is_empty())?;
        if current == 0 {
            return None;
        }
        resolve_inside(&self.env.paths.release(&self.id, current), &dir)
    }

    pub fn status(&self) -> ModuleStatus {
        let s = self.state();
        let rt = lock(&self.rt);
        let c = &self.env.config;
        ModuleStatus {
            id: self.id.clone(),
            name: rt.manifest.as_ref().map(|m| m.name.clone()).unwrap_or_default(),
            enabled: s.enabled,
            state: rt.status.to_string(),
            release: s.current,
            releases: s.releases.clone(),
            pid: rt.pid.map(i64::from),
            memory_mb: (rt.memory_bytes / (1024 * 1024)) as i64,
            memory_limit_mb: rt.manifest.as_ref().map(|m| i64::from(m.memory_mb)).unwrap_or(0),
            restarts: rt.restarts,
            last_error: rt.last_error.clone(),
            started_at: rt.started_at.map(clock::iso),
            url: format!("{}/", c.module_url(&self.id)),
            domains: s.domains.clone(),
            domain_urls: s.domains.iter().map(|d| c.domain_url(d)).collect(),
        }
    }

    pub async fn start(self: &Arc<Self>) {
        let _g = self.gate.lock().await;
        self.start_locked();
    }

    pub async fn stop(self: &Arc<Self>) {
        let _g = self.gate.lock().await;
        self.stop_locked().await;
    }

    pub async fn restart(self: &Arc<Self>) {
        let _g = self.gate.lock().await;
        self.stop_locked().await;
        lock(&self.rt).crashes.clear();
        self.start_locked();
    }

    /// Раз в несколько секунд: обновить память; без cgroup — при превышении лимита убить (дальше перезапуск).
    pub fn check_memory(&self) {
        let mut rt = lock(&self.rt);
        let Some(pid) = rt.pid else { return };
        let bytes = match &rt.cgroup {
            Some(cg) => cg.memory_bytes(),
            None => cgroup::rss_bytes(pid),
        };
        let Some(bytes) = bytes else { return };
        rt.memory_bytes = bytes;
        let limit = rt.manifest.as_ref().map(|m| u64::from(m.memory_mb)).unwrap_or(0);
        if rt.cgroup.is_none() && limit > 0 && bytes > limit * 1024 * 1024 {
            self.log.write("host", &format!("память {} МБ больше лимита {limit} МБ — перезапуск", bytes / 1024 / 1024));
            rt.last_error = Some(MEMORY_ERROR.into());
            signal_group(pid, libc::SIGKILL);
        }
    }

    /// Заморозить процессы модуля (для согласованного снимка данных) или разморозить.
    pub fn pause(&self, on: bool) {
        let mut rt = lock(&self.rt);
        if rt.paused == on {
            return;
        }
        let Some(pid) = rt.pid else {
            rt.paused = false;
            return;
        };
        let frozen = rt.cgroup.as_ref().map(|cg| cg.freeze(on)).unwrap_or(false);
        if !frozen {
            signal_group(pid, if on { libc::SIGSTOP } else { libc::SIGCONT });
        }
        rt.paused = on;
    }

    // -- внутреннее --------------------------------------------------------

    fn start_locked(self: &Arc<Self>) {
        let generation = {
            let mut rt = lock(&self.rt);
            rt.generation += 1;
            rt.generation
        };
        let state = self.state();
        if state.current == 0 {
            lock(&self.rt).status = states::NO_RELEASE;
            return;
        }
        match self.spawn(&state, generation) {
            Ok(()) => {}
            Err(e) => {
                self.log.write("host", &e.message);
                let mut rt = lock(&self.rt);
                rt.last_error = Some(e.message);
                if e.status == 400 {
                    // плохой выпуск: перезапуск не поможет
                    rt.status = states::CRASHED;
                } else {
                    self.record_crash_and_schedule(&mut rt);
                }
            }
        }
    }

    fn spawn(self: &Arc<Self>, state: &ModuleState, generation: u64) -> HostResult<()> {
        let paths = &self.env.paths;
        let id = &self.id;
        let dir = paths.release(id, state.current);
        let m = manifest::read(&dir, id)?;
        let exe = resolve_inside(&dir, &m.cmd).ok_or_else(|| HostError::bad("module.json: cmd вне папки"))?;
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&exe)?.permissions().mode();
            files::chmod(&exe, mode | 0o750)?;
        }
        let data = paths.data(id);
        let cache = paths.module(id).join("cache");
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(&cache)?;

        let account = if self.env.isolate {
            let a = isolation::ensure_user(id).map_err(|e| HostError::internal(format!("пользователь модуля: {e}")))?;
            let statics: Vec<PathBuf> =
                m.r#static.iter().filter(|s| !s.is_empty()).filter_map(|s| resolve_inside(&dir, s)).collect();
            isolation::secure_module_dir(&paths.module(id), a, &statics)
                .map_err(|e| HostError::internal(format!("права папки модуля: {e}")))?;
            files::chown_tree(&cache, a.uid, a.gid)?;
            files::chmod(&cache, 0o700)?;
            Some(a)
        } else {
            None
        };

        let cg = match &self.env.cgroups {
            Some(cgs) => match cgs.prepare(id, m.memory_mb) {
                Ok(cg) => Some(cg),
                Err(e) => {
                    self.log.write("host", &format!("лимит памяти через cgroup недоступен: {e}"));
                    None
                }
            },
            None => None,
        };

        let mut cmd = tokio::process::Command::new(&exe);
        cmd.args(&m.args)
            .current_dir(&dir)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(false);
        cmd.env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
        cmd.env("LANG", std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".into()));
        cmd.env("HOME", &data);
        cmd.env("TMPDIR", &cache);
        cmd.env("DOTNET_BUNDLE_EXTRACT_BASE_DIR", &cache);
        cmd.env("DOTNET_CLI_TELEMETRY_OPTOUT", "1");
        for (k, v) in self.read_secrets() {
            cmd.env(k, v);
        }
        cmd.env("PROTO_MODULE", id);
        cmd.env("PROTO_PORT", state.port.to_string());
        cmd.env("PROTO_DATA", &data);
        cmd.env("PROTO_URL", self.env.config.module_url(id));
        if let Some(Account { uid, gid }) = account {
            cmd.uid(uid).gid(gid);
        }
        {
            let mut rt = lock(&self.rt);
            rt.stopping = false;
            rt.status = states::STARTING;
            rt.manifest = Some(m);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Err(HostError::internal(format!("не запустился: {e}"))),
        };
        let pid = child.id().unwrap_or(0);
        // в cgroup модуля процесс переносит хост (root): сам модуль после смены пользователя на это прав не имеет
        if let Some(cg) = &cg {
            if let Err(e) = std::fs::write(cg.dir.join("cgroup.procs"), pid.to_string()) {
                self.log.write("host", &format!("лимит памяти через cgroup не применён: {e}"));
            }
        }

        for (pipe, source) in [
            (child.stdout.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>), "out"),
            (child.stderr.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>), "err"),
        ] {
            if let Some(pipe) = pipe {
                let me = self.clone();
                tokio::spawn(async move {
                    let mut lines = BufReader::new(pipe).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        me.log.write(source, &line);
                    }
                });
            }
        }

        let (tx, rx) = watch::channel(false);
        {
            let mut rt = lock(&self.rt);
            rt.oom_seen = cg.as_ref().map(|c| c.oom_kills()).unwrap_or(0);
            rt.cgroup = cg;
            rt.pid = Some(pid);
            rt.exited = Some(rx);
            rt.status = states::RUNNING;
            rt.started_at = Some(clock::now_secs());
            rt.memory_bytes = 0;
            rt.paused = false;
        }
        self.log.write("host", &format!("запущен выпуск {}, порт {}, pid {pid}", state.current, state.port));

        let me = self.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            let _ = tx.send(true);
            me.on_exited(generation, status);
        });
        Ok(())
    }

    async fn stop_locked(self: &Arc<Self>) {
        let (pid, exited, cg_dir) = {
            let mut rt = lock(&self.rt);
            rt.generation += 1;
            rt.stopping = true;
            (rt.pid, rt.exited.take(), rt.cgroup.as_ref().map(|c| c.dir.clone()))
        };
        if let Some(pid) = pid {
            if lock(&self.rt).paused {
                self.pause(false);
            }
            signal_group(pid, libc::SIGTERM);
            let mut finished = false;
            if let Some(mut rx) = exited.clone() {
                finished = tokio::time::timeout(STOP_TIMEOUT, rx.wait_for(|v| *v)).await.is_ok();
            }
            if !finished {
                signal_group(pid, libc::SIGKILL);
                if let Some(dir) = &cg_dir {
                    let _ = std::fs::write(dir.join("cgroup.kill"), "1");
                }
                if let Some(mut rx) = exited {
                    let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|v| *v)).await;
                }
            }
            self.log.write("host", "остановлен");
        }
        let current = self.state().current;
        let mut rt = lock(&self.rt);
        rt.pid = None;
        rt.status = if current == 0 { states::NO_RELEASE } else { states::OFF };
        rt.started_at = None;
        rt.memory_bytes = 0;
        rt.stopping = false;
        rt.paused = false;
    }

    fn on_exited(self: &Arc<Self>, generation: u64, status: std::io::Result<std::process::ExitStatus>) {
        let mut rt = lock(&self.rt);
        if rt.generation != generation || rt.stopping {
            return;
        }
        rt.pid = None;
        rt.exited = None;
        rt.started_at = None;
        rt.memory_bytes = 0;
        rt.paused = false;
        let oom = rt.cgroup.as_ref().map(|c| c.oom_kills()).unwrap_or(0);
        let how = describe_exit(&status);
        if oom > rt.oom_seen {
            rt.oom_seen = oom;
            rt.last_error = Some(MEMORY_ERROR.into());
            self.log.write("host", &format!("процесс убит ядром: {MEMORY_ERROR}"));
        } else if rt.last_error.as_deref() != Some(MEMORY_ERROR) {
            rt.last_error = Some(format!("процесс завершился {how}"));
        }
        self.log.write("host", &format!("процесс завершился, {how}"));
        self.record_crash_and_schedule(&mut rt);
    }

    fn record_crash_and_schedule(self: &Arc<Self>, rt: &mut Runtime) {
        let now = Instant::now();
        rt.crashes.push_back(now);
        while rt.crashes.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
            rt.crashes.pop_front();
        }
        if rt.crashes.len() >= CRASH_LIMIT {
            rt.status = states::CRASHED;
            self.log.write(
                "host",
                &format!(
                    "{CRASH_LIMIT} падений за {} минут — модуль остановлен до ph restart {}",
                    CRASH_WINDOW.as_secs() / 60,
                    self.id
                ),
            );
            return;
        }
        let delay = BACKOFF_SECONDS[(rt.crashes.len() - 1).min(BACKOFF_SECONDS.len() - 1)];
        rt.status = states::RESTARTING;
        rt.restarts += 1;
        let generation = rt.generation;
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let _g = me.gate.lock().await;
            let still = lock(&me.rt).generation == generation;
            if still && me.state().enabled {
                me.start_locked();
            }
        });
    }

    fn read_secrets(&self) -> BTreeMap<String, String> {
        files::read_json(&self.env.paths.secrets(&self.id)).ok().flatten().unwrap_or_default()
    }
}

fn describe_exit(status: &std::io::Result<std::process::ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Ok(s) => match (s.code(), s.signal()) {
            (Some(c), _) => format!("с кодом {c}"),
            (None, Some(sig)) => format!("по сигналу {sig}"),
            _ => "непонятно как".into(),
        },
        Err(e) => format!("с ошибкой ожидания: {e}"),
    }
}

/// Сигнал всей группе процессов модуля (модуль запускается лидером своей группы).
fn signal_group(pid: u32, sig: i32) {
    if pid == 0 {
        return;
    }
    // SAFETY: kill без побочных эффектов в нашем процессе.
    unsafe {
        if libc::kill(-(pid as i32), sig) != 0 {
            libc::kill(pid as i32, sig);
        }
    }
}
