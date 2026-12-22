//! Один модуль: процесс, его лог, перезапуск при падении (1, 2, 5, 10, 30 с), остановка после 10 падений
//! за 10 минут, лимит памяти. Запуск и остановка идут по очереди через `gate`.

use crate::cgroup::{self, Cgroups, ModuleCgroup, Owner};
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
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::watch;

const BACKOFF_SECONDS: [u64; 5] = [1, 2, 5, 10, 30];
const CRASH_LIMIT: usize = 10;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// Сколько ждать, пока ядро заморозит или добьёт процессы.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Длиннее строка вывода пишется в журнал частями.
const MAX_LINE: usize = 16 * 1024;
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
    /// Хост останавливается: копирование данных прерывается.
    pub stopping: std::sync::atomic::AtomicBool,
}

struct Runtime {
    status: &'static str,
    pid: Option<u32>,
    /// Группа процессов последнего запуска: главный процесс мог завершиться, а его потомки — нет.
    owner: Option<Owner>,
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
    /// Хост сам убил процесс за память (замер без cgroup).
    memory_killed: bool,
}

pub struct Module {
    pub id: String,
    env: Arc<RunEnv>,
    pub log: ModuleLog,
    state: Mutex<ModuleState>,
    rt: Mutex<Runtime>,
    gate: tokio::sync::Mutex<()>,
    /// state.json есть, но не читается: модуль стоит, файл не перезаписывается.
    broken: Option<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Module {
    pub fn load(id: &str, env: Arc<RunEnv>) -> Arc<Module> {
        let paths = &env.paths;
        let (state, broken) = match files::read_json::<ModuleState>(&paths.state(id)) {
            Ok(s) => (s.unwrap_or_default(), None),
            Err(e) => (ModuleState::default(), Some(format!("state.json не читается, модуль остановлен: {e}"))),
        };
        let mut rt = Runtime {
            status: if state.current == 0 { states::NO_RELEASE } else { states::OFF },
            pid: None,
            owner: None,
            exited: None,
            stopping: false,
            generation: 0,
            crashes: VecDeque::new(),
            restarts: 0,
            last_error: broken.clone(),
            started_at: None,
            memory_bytes: 0,
            manifest: None,
            cgroup: None,
            oom_seen: 0,
            memory_killed: false,
        };
        if state.current > 0 {
            match manifest::read(&paths.release(id, state.current), id) {
                Ok(m) => rt.manifest = Some(m),
                Err(e) => rt.last_error = Some(e.message),
            }
        }
        let log = ModuleLog::new(paths.logs(id));
        if let Some(e) = &broken {
            log.write("host", e);
        }
        Arc::new(Module {
            id: id.to_string(),
            log,
            broken,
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
        if let Some(e) = &self.broken {
            return Err(HostError::internal(format!("{}: {e}", self.id)));
        }
        let mut s = lock(&self.state);
        // в памяти — только то, что записано на диск
        let mut next = s.clone();
        f(&mut next);
        files::write_json(&self.env.paths.state(&self.id), &next, 0o600)?;
        *s = next;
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
        self.kill_leftovers().await;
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
            rt.memory_killed = true;
            signal_group(pid, libc::SIGKILL);
        }
    }

    /// Выполнить `f` (в отдельном потоке), пока процессы модуля заморожены. Запуски, остановки и другие снимки
    /// этого модуля ждут.
    pub async fn while_frozen<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce() -> HostResult<T> + Send + 'static,
    ) -> HostResult<T> {
        let _g = self.gate.lock().await;
        let thaw = Thaw(self.clone());
        self.freeze().await?;
        let r = tokio::task::spawn_blocking(f).await;
        drop(thaw);
        r.map_err(|e| HostError::internal(e.to_string()))?
    }

    /// Выполнить `f`, пока модуль остановлен; включённый потом запускается, даже если `f` не удалась.
    pub async fn while_stopped<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce() -> HostResult<T> + Send + 'static,
    ) -> HostResult<T> {
        let _g = self.gate.lock().await;
        self.stop_locked().await;
        let r = tokio::task::spawn_blocking(f).await;
        if self.state().enabled {
            lock(&self.rt).crashes.clear();
            self.start_locked();
        }
        r.map_err(|e| HostError::internal(e.to_string()))?
    }

    /// Заморозить всё, что осталось от модуля, и дождаться, пока процессы действительно встанут.
    async fn freeze(&self) -> HostResult<()> {
        let (owner, cg) = {
            let rt = lock(&self.rt);
            (rt.owner, rt.cgroup.clone())
        };
        let Some(owner) = owner else { return Ok(()) };
        if let Some(cg) = cg {
            if cg.freeze(true) && settle(|| cg.is_frozen()).await {
                return Ok(());
            }
            return Err(HostError::internal(format!("{}: процессы не замерли, снимок не сделан", self.id)));
        }
        let stopped = || {
            owner.signal(libc::SIGSTOP);
            owner.members().iter().all(|(_, stopped)| *stopped)
        };
        if settle(stopped).await {
            return Ok(());
        }
        Err(HostError::internal(format!("{}: процессы не замерли, снимок не сделан", self.id)))
    }

    /// Добить потомков прошлого запуска и дождаться, пока их не станет: иначе порт и данные ещё заняты.
    async fn kill_leftovers(&self) {
        let (owner, cg) = {
            let rt = lock(&self.rt);
            (rt.owner, rt.cgroup.clone())
        };
        let Some(owner) = owner else { return };
        if let Some(cg) = &cg {
            cg.signal(libc::SIGKILL);
        }
        // повторно, пока кто-то жив: за время обхода мог появиться новый потомок
        let gone = || {
            owner.signal(libc::SIGKILL);
            !is_alive(owner, cg.as_ref())
        };
        if !settle(gone).await {
            self.log.write("host", "часть процессов модуля не завершилась даже по SIGKILL");
        }
        lock(&self.rt).owner = None;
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

        // без секретов модуль запускать нельзя: он может начать работать не с теми настройками
        let secrets: BTreeMap<String, String> = files::read_json(&paths.secrets(id))
            .map_err(|e| HostError::internal(format!("секреты не читаются: {e}")))?
            .unwrap_or_default();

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
        for (k, v) in secrets {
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
                tokio::spawn(async move { read_lines(pipe, |line| me.log.write(source, line)).await });
            }
        }

        let (tx, rx) = watch::channel(false);
        {
            let mut rt = lock(&self.rt);
            rt.oom_seen = cg.as_ref().map(|c| c.oom_kills()).unwrap_or(0);
            rt.cgroup = cg;
            rt.pid = Some(pid);
            rt.owner = (pid > 0).then_some(Owner { group: pid, uid: account.map(|a| a.uid) });
            rt.exited = Some(rx);
            rt.status = states::RUNNING;
            rt.started_at = Some(clock::now_secs());
            rt.memory_bytes = 0;
            rt.memory_killed = false;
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
        let (pid, exited, owner, cg) = {
            let mut rt = lock(&self.rt);
            rt.generation += 1;
            rt.stopping = true;
            (rt.pid, rt.exited.take(), rt.owner, rt.cgroup.clone())
        };
        if let Some(pid) = pid {
            signal_group(pid, libc::SIGTERM);
            let deadline = Instant::now() + STOP_TIMEOUT;
            let left = || deadline.saturating_duration_since(Instant::now());
            if let Some(mut rx) = exited.clone() {
                let _ = tokio::time::timeout(left(), rx.wait_for(|v| *v)).await;
            }
            // главный процесс вышел — потомкам остаток того же срока: они могут дописывать данные. Тем, кто
            // ушёл в свою группу, первая просьба не дошла
            if let Some(o) = owner {
                o.signal_outside_group(libc::SIGTERM);
            }
            while owner.is_some_and(|o| is_alive(o, cg.as_ref())) && !left().is_zero() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.kill_leftovers().await;
        if pid.is_some() {
            if let Some(mut rx) = exited {
                let _ = tokio::time::timeout(SETTLE_TIMEOUT, rx.wait_for(|v| *v)).await;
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
        // потомки без главного процесса: дать завершиться до перезапуска, там их добьют
        if let Some(owner) = rt.owner {
            owner.signal(libc::SIGTERM);
        }
        let memory_killed = std::mem::take(&mut rt.memory_killed);
        let oom = rt.cgroup.as_ref().map(|c| c.oom_kills()).unwrap_or(0);
        let how = describe_exit(&status);
        if oom > rt.oom_seen {
            rt.oom_seen = oom;
            rt.last_error = Some(MEMORY_ERROR.into());
            self.log.write("host", &format!("процесс убит ядром: {MEMORY_ERROR}"));
        } else if memory_killed {
            rt.last_error = Some(MEMORY_ERROR.into());
        } else {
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
            let generation = rt.generation;
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let _g = me.gate.lock().await;
                let still = lock(&me.rt).generation == generation;
                if still {
                    me.kill_leftovers().await;
                }
            });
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
                me.kill_leftovers().await;
                me.start_locked();
            }
        });
    }
}

/// Разморозка при любом исходе снимка.
struct Thaw(Arc<Module>);

impl Drop for Thaw {
    fn drop(&mut self) {
        let rt = lock(&self.0.rt);
        if let Some(cg) = &rt.cgroup {
            cg.freeze(false);
        } else if let Some(owner) = rt.owner {
            owner.signal(libc::SIGCONT);
        }
    }
}

/// Ждать условия не дольше SETTLE_TIMEOUT.
async fn settle(done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + SETTLE_TIMEOUT;
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

fn is_alive(owner: Owner, cg: Option<&ModuleCgroup>) -> bool {
    cg.is_some_and(ModuleCgroup::is_populated) || !owner.members().is_empty()
}

/// Вывод модуля построчно до самого конца: чужая кодировка и строки без конца не должны закрыть трубу (модуль
/// упал бы на записи) или занять память хоста.
async fn read_lines(pipe: impl AsyncRead + Unpin, mut write: impl FnMut(&str)) {
    let mut r = BufReader::new(pipe);
    let mut line: Vec<u8> = Vec::new();
    loop {
        let (used, ended) = match r.fill_buf().await {
            Ok([]) => break,
            Ok(buf) => {
                let room = MAX_LINE - line.len();
                match buf.iter().take(room).position(|b| *b == b'\n') {
                    Some(i) => {
                        line.extend_from_slice(&buf[..i]);
                        (i + 1, true)
                    }
                    None => {
                        let n = buf.len().min(room);
                        line.extend_from_slice(&buf[..n]);
                        (n, false)
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        r.consume(used);
        if ended {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            write(&String::from_utf8_lossy(&line));
            line.clear();
        } else if line.len() >= MAX_LINE {
            // не резать символ пополам
            let cut = match std::str::from_utf8(&line) {
                Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 => e.valid_up_to(),
                _ => line.len(),
            };
            write(&String::from_utf8_lossy(&line[..cut]));
            line.drain(..cut);
        }
    }
    if !line.is_empty() {
        write(&String::from_utf8_lossy(&line));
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

/// Сигнал всей группе процессов модуля (модуль запускается лидером своей группы). Только группе: номер самого
/// завершённого процесса мог достаться чужому.
fn signal_group(group: u32, sig: i32) {
    if group > 1 {
        // SAFETY: kill без побочных эффектов в нашем процессе.
        unsafe { libc::kill(-(group as i32), sig) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn output_lines() {
        let mut data = b"ok\r\n\xcf\xf0\n\nafter\n".to_vec();
        data.extend("ж".repeat(MAX_LINE).bytes());
        data.extend_from_slice(b"\nend");
        let mut got = Vec::new();
        read_lines(&data[..], |l| got.push(l.to_string())).await;
        assert_eq!(&got[..4], ["ok", "\u{fffd}\u{fffd}", "", "after"]);
        assert_eq!(got.last().unwrap(), "end");
        let long = &got[4..got.len() - 1];
        assert!(long.iter().all(|l| l.len() <= MAX_LINE));
        assert_eq!(long.concat(), "ж".repeat(MAX_LINE));
    }
}
