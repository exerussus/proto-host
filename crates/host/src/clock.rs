//! Время сервера (местное — как у прежнего хоста: в логах, именах бэкапов и корзины).

use std::time::{SystemTime, UNIX_EPOCH};

pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Смещение от UTC, секунды.
    pub offset: i64,
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn local(secs: i64) -> Local {
    // SAFETY: localtime_r пишет только в переданную структуру.
    unsafe {
        let t: libc::time_t = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        Local {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u32,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            minute: tm.tm_min as u32,
            second: tm.tm_sec as u32,
            offset: tm.tm_gmtoff as i64,
        }
    }
}

/// `2026-12-03 02:18:00` — для строк лога.
pub fn log_stamp() -> String {
    let l = local(now_secs());
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", l.year, l.month, l.day, l.hour, l.minute, l.second)
}

/// `20261203` — имя ночного бэкапа.
pub fn day_stamp() -> String {
    let l = local(now_secs());
    format!("{:04}{:02}{:02}", l.year, l.month, l.day)
}

/// `20261203-021800` — имя в корзине.
pub fn file_stamp() -> String {
    let l = local(now_secs());
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", l.year, l.month, l.day, l.hour, l.minute, l.second)
}

/// `20261203021800` по UTC — имя выпуска хоста (как у прежнего самообновления).
pub fn utc_release_stamp() -> String {
    let s = now_secs();
    let (y, m, d) = civil(s.div_euclid(86400));
    let r = s.rem_euclid(86400);
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02}", r / 3600, r % 3600 / 60, r % 60)
}

/// ISO 8601 с местным смещением: `2026-12-03T02:18:00+03:00`.
pub fn iso(secs: i64) -> String {
    let l = local(secs);
    let sign = if l.offset < 0 { '-' } else { '+' };
    let off = l.offset.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        l.year,
        l.month,
        l.day,
        l.hour,
        l.minute,
        l.second,
        off / 3600,
        off % 3600 / 60
    )
}

pub fn local_hour() -> u32 {
    local(now_secs()).hour
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
