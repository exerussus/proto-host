/// Правило id модуля для сообщений об ошибке.
pub const ID_RULE: &str = "id: латиница в нижнем регистре, цифры и дефис, до 32 символов";

/// `^[a-z0-9][a-z0-9-]{0,31}$`
pub fn is_valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    if b.is_empty() || b.len() > 32 {
        return false;
    }
    let ok = |c: u8, first: bool| c.is_ascii_lowercase() || c.is_ascii_digit() || (!first && c == b'-');
    b.iter().enumerate().all(|(i, &c)| ok(c, i == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert!(is_valid_id("echo"));
        assert!(is_valid_id("battlefields-wiki"));
        assert!(is_valid_id("0x"));
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("-a"));
        assert!(!is_valid_id("Echo"));
        assert!(!is_valid_id("a_b"));
        assert!(is_valid_id(&"a".repeat(32)));
        assert!(!is_valid_id(&"a".repeat(33)));
    }
}
