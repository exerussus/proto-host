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
        labels += 1;
    }
    (labels >= 2).then_some(d)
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
    }
}
