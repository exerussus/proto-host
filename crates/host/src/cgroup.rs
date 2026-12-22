//! Лимит памяти через cgroup v2: ядро само не даёт модулю съесть больше (вместо замеров и убийства).
//! Нужен `Delegate=yes` в службе. Нет такой возможности (ПК, контейнер) — хост меряет память сам, как прежде.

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
        // папка могла остаться замороженной от прерванного бэкапа
        let _ = std::fs::write(dir.join("cgroup.freeze"), "0");
        Ok(ModuleCgroup { dir })
    }
}

#[derive(Clone)]
pub struct ModuleCgroup {
    pub dir: PathBuf,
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

    /// Попросить ядро заморозить или разморозить все процессы модуля; готово, когда `is_frozen`.
    pub fn freeze(&self, on: bool) -> bool {
        std::fs::write(self.dir.join("cgroup.freeze"), if on { "1" } else { "0" }).is_ok()
    }

    pub fn is_frozen(&self) -> bool {
        self.event("frozen") == Some(1)
    }

    /// Есть ли в ветке живые процессы.
    pub fn is_populated(&self) -> bool {
        self.event("populated").unwrap_or(0) != 0
    }

    fn event(&self, name: &str) -> Option<u64> {
        let text = std::fs::read_to_string(self.dir.join("cgroup.events")).ok()?;
        text.lines().find_map(|l| l.strip_prefix(name)?.trim().parse().ok())
    }

    /// Сигнал всем процессам ветки, в том числе ушедшим в свою группу.
    pub fn signal(&self, sig: i32) {
        // cgroup.kill есть с ядра 5.14; на старых — по списку
        if sig == libc::SIGKILL && std::fs::write(self.dir.join("cgroup.kill"), "1").is_ok() {
            return;
        }
        let list = std::fs::read_to_string(self.dir.join("cgroup.procs")).unwrap_or_default();
        for pid in list.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|p| *p > 1) {
            // SAFETY: kill без побочных эффектов в нашем процессе.
            unsafe { libc::kill(pid, sig) };
        }
    }
}

/// Память процесса по /proc (запасной путь без cgroup).
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = text.lines().find_map(|l| l.strip_prefix("VmRSS:"))?.split_whitespace().next()?.parse().ok()?;
    Some(kb * 1024)
}

/// Процессы модуля вне cgroup: его группа и всё, что запущено от его пользователя (своего у каждого модуля), —
/// так находятся и потомки, ушедшие в отдельную сессию.
#[derive(Debug, Clone, Copy)]
pub struct Owner {
    pub group: u32,
    /// `None` — изоляции нет, модули идут от пользователя хоста.
    pub uid: Option<u32>,
}

impl Owner {
    /// Живые процессы: (pid, остановлен сигналом).
    pub fn members(&self) -> Vec<(u32, bool)> {
        self.scan().into_iter().map(|(pid, stopped, _)| (pid, stopped)).collect()
    }

    /// То же и группа процесса.
    fn scan(&self) -> Vec<(u32, bool, u32)> {
        use std::os::unix::fs::MetadataExt;
        let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
        rd.flatten()
            .filter_map(|e| {
                let pid: u32 = e.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
                // поля после имени в скобках: состояние, родитель, группа
                let mut f = stat.rsplit_once(')')?.1.split_whitespace();
                let state = f.next()?;
                let group: u32 = f.nth(1)?.parse().ok()?;
                let mine = group == self.group || self.uid.is_some_and(|u| e.metadata().is_ok_and(|m| m.uid() == u));
                (mine && !matches!(state, "Z" | "X")).then_some((pid, state == "T", group))
            })
            .collect()
    }

    /// Только ушедшим из группы главного процесса: группе сигнал шлётся отдельно, а второй SIGTERM многие программы
    /// понимают как «выйти, не сохраняясь».
    pub fn signal_outside_group(&self, sig: i32) {
        for (pid, _, group) in self.scan() {
            if group != self.group {
                // SAFETY: см. `signal`.
                unsafe { libc::kill(pid as i32, sig) };
            }
        }
    }

    pub fn signal(&self, sig: i32) {
        for (pid, _) in self.members() {
            // SAFETY: kill без побочных эффектов в нашем процессе; pid только что найден среди своих.
            unsafe { libc::kill(pid as i32, sig) };
        }
    }
}
