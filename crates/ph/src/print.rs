//! Вывод для человека.

use protohost_contracts::{states, HostStatus, ModuleStatus};

pub fn status(s: &HostStatus) {
    println!(
        "{}   версия {}   работает {}   свободно {:.1} ГБ",
        s.url,
        s.version,
        uptime(s.uptime_seconds),
        s.disk_free_mb as f64 / 1024.0
    );
    if s.modules.is_empty() {
        println!("модулей нет — ph deploy <id> <папка>");
        return;
    }
    for m in &s.modules {
        module(m);
    }
}

pub fn module(m: &ModuleStatus) {
    let memory = if m.memory_limit_mb > 0 {
        format!("{}/{} МБ", m.memory_mb, m.memory_limit_mb)
    } else {
        format!("{} МБ", m.memory_mb)
    };
    println!(
        "{:<16} {}  {:<14} выпуск {:<3} {:<12} перезапусков {}",
        m.id,
        if m.enabled { "вкл " } else { "выкл" },
        state_name(&m.state),
        m.release,
        memory,
        m.restarts
    );
    println!("{:<16} {}", "", m.url);
    for url in &m.domain_urls {
        println!("{:<16} {}", "", url);
    }
    if let Some(err) = m.last_error.as_deref().filter(|e| !e.is_empty()) {
        if m.state != states::RUNNING {
            println!("{:<16} последняя ошибка: {}", "", err);
        }
    }
}

pub fn state_name(state: &str) -> &'static str {
    match state {
        states::RUNNING => "работает",
        states::STARTING => "запускается",
        states::RESTARTING => "перезапуск",
        states::CRASHED => "упал",
        states::NO_RELEASE => "не выкачен",
        _ => "остановлен",
    }
}

pub fn uptime(seconds: i64) -> String {
    let s = seconds.max(0);
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d} д {h} ч")
    } else if h > 0 {
        format!("{h} ч {m} мин")
    } else {
        format!("{m} мин")
    }
}

pub fn json(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// `20261203-021845` по UTC — для имён файлов.
pub fn stamp_utc() -> String {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (y, mo, d) = civil(secs.div_euclid(86400));
    let rem = secs.rem_euclid(86400);
    format!("{y:04}{mo:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Имя файла, которого ещё нет: `<base>.<ext>`, `<base>-2.<ext>`, …
/// Имя сразу занимается пустым файлом, чтобы его не выбрал параллельный ph.
pub fn free_name(base: &str, ext: &str) -> std::io::Result<std::path::PathBuf> {
    let mut n = 1;
    loop {
        let p = std::path::PathBuf::from(if n == 1 { format!("{base}.{ext}") } else { format!("{base}-{n}.{ext}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Дни от 1970-01-01 → (год, месяц, день); алгоритм Хиннанта.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20790), (2026, 12, 3));
        assert_eq!(civil(11016), (2000, 2, 29));
    }

    #[test]
    fn uptimes() {
        assert_eq!(uptime(90061), "1 д 1 ч");
        assert_eq!(uptime(3700), "1 ч 1 мин");
        assert_eq!(uptime(59), "0 мин");
    }
}
