/// Правило домена для сообщений об ошибке.
pub const DOMAIN_RULE: &str = "домен: имя вида app.example.com — без https://, порта и пути";

/// Привести к виду домена (нижний регистр, без точки в конце); `None` — не домен.
/// Не меньше двух меток, метка 1–63 символа из `a-z0-9-`, без дефиса по краям, всего до 253.
pub fn normalize_domain(value: &str) -> Option<String> {
    let d = value.trim().trim_end_matches('.').to_ascii_lowercase();
    if d.is_empty() || d.len() > 253 {
        return None;
    }
    let mut labels = 0;
    for label in d.split('.') {
        let b = label.as_bytes();
        if b.is_empty() || b.len() > 63 || b[0] == b'-' || b[b.len() - 1] == b'-' {
            return None;
        }
        if !b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') {
            return None;
        }
        // национальный домен с испорченным кодом: Caddy на таком имени отвергает всю конфигурацию
        if label.strip_prefix("xn--").is_some_and(|p| !is_punycode(p)) {
            return None;
        }
        labels += 1;
    }
    (labels >= 2).then_some(d)
}

/// Расшифровывается ли часть после `xn--` (RFC 3492) и есть ли в ней символы вне ASCII.
fn is_punycode(s: &str) -> bool {
    const BASE: u32 = 36;
    let (basic, code) = s.rsplit_once('-').unwrap_or(("", s));
    if code.is_empty() {
        return false;
    }
    let mut len = basic.len() as u32;
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72u32);
    let mut it = code.bytes().peekable();
    while it.peek().is_some() {
        let old = i;
        let mut w = 1u32;
        let mut k = BASE;
        loop {
            let digit = match it.next() {
                Some(c @ b'a'..=b'z') => u32::from(c - b'a'),
                Some(c @ b'0'..=b'9') => u32::from(c - b'0') + 26,
                _ => return false,
            };
            let Some(next) = digit.checked_mul(w).and_then(|x| i.checked_add(x)) else { return false };
            i = next;
            let t = k.saturating_sub(bias).clamp(1, 26);
            if digit < t {
                break;
            }
            let Some(next) = w.checked_mul(BASE - t) else { return false };
            w = next;
            k += BASE;
        }
        len += 1;
        // поправка смещения
        let mut delta = if old == 0 { (i - old) / 700 } else { (i - old) / 2 };
        delta += delta / len;
        let mut steps = 0;
        while delta > 455 {
            delta /= BASE - 1;
            steps += BASE;
        }
        bias = steps + 36 * delta / (delta + 38);
        let Some(next) = n.checked_add(i / len) else { return false };
        n = next;
        if char::from_u32(n).is_none() {
            return false;
        }
        i = i % len + 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains() {
        assert_eq!(normalize_domain(" App.Example.com. ").as_deref(), Some("app.example.com"));
        assert_eq!(normalize_domain("example.com").as_deref(), Some("example.com"));
        assert_eq!(normalize_domain("localhost"), None);
        assert_eq!(normalize_domain("https://a.com"), None);
        assert_eq!(normalize_domain("a.com:8443"), None);
        assert_eq!(normalize_domain("a.com/x"), None);
        assert_eq!(normalize_domain("-a.com"), None);
        assert_eq!(normalize_domain("a..com"), None);
        assert_eq!(normalize_domain("*.a.com"), None);
        for ok in ["xn--e1afmkfd.xn--p1ai", "xn--80ak6aa92e.com", "xn--bcher-kva.example"] {
            assert!(normalize_domain(ok).is_some(), "{ok}");
        }
        for bad in ["xn--e1afmkfd.xn--p1", "xn--0.com", "xn--.com", "xn--abc-.com"] {
            assert_eq!(normalize_domain(bad), None, "{bad}");
        }
    }
}
