//! Лимит памяти через cgroup v2: ядро само не даёт модулю съесть больше (вместо замеров и убийства).
//! Нужен `Delegate=yes` в службе. Нет такой возможности (ПК, контейнер) — хост меряет память сам, как прежде.

use std::ffi::CString;
use std::path::{Path, PathBuf};

pub struct Cgroups {
    base: PathBuf,
}

impl Cgroups {
    /// Своя ветка cgroup: хост переезжает в `<ветка>/host`, модули — в `<ветка>/m-<id>`.
    pub fn init() -> Result<Cgroups, String> {
        let own = std::fs::read_to_string("/proc/self/cgroup").map_err(|e| format!("/proc/self/cgroup: {e}"))?;
        let rel = own
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .ok_or("нет cgroup v2")?
            .trim()
            .trim_end_matches("/host")
            .to_string();
        let base = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
        if !base.join("cgroup.subtree_control").exists() {
            return Err(format!("{}: нет cgroup.subtree_control", base.display()));
        }
        let host = base.join("host");
        std::fs::create_dir_all(&host).map_err(|e| format!("{}: {e} (нужен Delegate=yes)", host.display()))?;
        std::fs::write(host.join("cgroup.procs"), std::process::id().to_string())
            .map_err(|e| format!("перенос хоста в {}: {e}", host.display()))?;
        std::fs::write(base.join("cgroup.subtree_control"), "+memory +pids")
            .map_err(|e| format!("включение памяти в {}: {e}", base.display()))?;
        Ok(Cgroups { base })
    }

    /// Папка модуля с лимитом; `limit_mb == 0` — без лимита.
    pub fn prepare(&self, id: &str, limit_mb: u32) -> Result<ModuleCgroup, String> {
        let dir = self.base.join(format!("m-{id}"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let max = if limit_mb == 0 { "max".to_string() } else { (u64::from(limit_mb) * 1024 * 1024).to_string() };
        std::fs::write(dir.join("memory.max"), &max).map_err(|e| format!("memory.max: {e}"))?;
        // без подкачки: лимит — это лимит, а не медленная смерть в swap
        let _ = std::fs::write(dir.join("memory.swap.max"), "0");
        let procs = CString::new(dir.join("cgroup.procs").to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        Ok(ModuleCgroup { dir, procs })
    }
}

pub struct ModuleCgroup {
    pub dir: PathBuf,
    /// Путь cgroup.procs для записи из дочернего процесса до exec.
    pub procs: CString,
}

impl ModuleCgroup {
    pub fn memory_bytes(&self) -> Option<u64> {
        std::fs::read_to_string(self.dir.join("memory.current")).ok()?.trim().parse().ok()
    }

    /// Сколько раз ядро убивало модуль за превышение памяти.
    pub fn oom_kills(&self) -> u64 {
        let text = std::fs::read_to_string(self.dir.join("memory.events")).unwrap_or_default();
        text.lines().find_map(|l| l.strip_prefix("oom_kill ")).and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    }

    /// Заморозить или разморозить все процессы модуля (для согласованного бэкапа).
    pub fn freeze(&self, on: bool) -> bool {
        std::fs::write(self.dir.join("cgroup.freeze"), if on { "1" } else { "0" }).is_ok()
    }
}

/// В дочернем процессе до exec: перейти в cgroup модуля. Только async-signal-safe вызовы.
pub fn enter_from_child(procs: &CString) -> std::io::Result<()> {
    // SAFETY: open/write/close допустимы между fork и exec.
    unsafe {
        let fd = libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let n = libc::write(fd, b"0".as_ptr().cast(), 1);
        libc::close(fd);
        if n != 1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Память процесса по /proc (запасной путь без cgroup).
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = text.lines().find_map(|l| l.strip_prefix("VmRSS:"))?.split_whitespace().next()?.parse().ok()?;
    Some(kb * 1024)
}
