//! Текст от программ и агентов: безопасный показ человеку, целые символы UTF-8, скрытие ключей доступа.

/// Сколько символов вопроса показывать целиком; длиннее — начало, конец и пометка.
const SHOW: usize = 2000;

/// Текст для показа человеку: управляющие символы и смена направления письма видны, а не исполняются терминалом.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let bidi = matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{2028}' | '\u{2029}');
        if c.is_control() || bidi {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    let n = out.chars().count();
    if n > SHOW {
        let head: String = out.chars().take(SHOW * 3 / 4).collect();
        let tail: String = out.chars().skip(n - SHOW / 4).collect();
        return format!("{head} … [ПОКАЗАНО НЕ ВСЁ: всего {n} символов] … {tail}");
    }
    out
}

/// Админ-ключи proto-host (`PHK-…`) в выводе заменяются пометкой.
pub fn hide_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("PHK-") {
        let end = rest[i + 4..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map(|n| i + 4 + n)
            .unwrap_or(rest.len());
        out.push_str(&rest[..i]);
        if end - i >= 20 {
            out.push_str("PHK-(скрыт)");
        } else {
            out.push_str(&rest[i..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Байты кусками → текст: символ, разрезанный границей куска, ждёт продолжения.
#[derive(Default)]
pub struct Chunks {
    tail: Vec<u8>,
}

impl Chunks {
    pub fn push(&mut self, bytes: &[u8]) -> String {
        self.tail.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.tail) {
                Ok(s) => {
                    out.push_str(s);
                    self.tail.clear();
                    return out;
                }
                Err(e) => {
                    let ok = e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.tail[..ok]));
                    match e.error_len() {
                        Some(n) => {
                            out.push('\u{fffd}');
                            self.tail.drain(..ok + n);
                        }
                        None => {
                            self.tail.drain(..ok);
                            return out;
                        }
                    }
                }
            }
        }
    }

    pub fn finish(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.tail)).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_control_characters() {
        assert_eq!(visible("rm\r\nstatus\u{1b}[2K\u{202e}x"), "rm\\r\\nstatus\\u{1b}[2K\\u{202e}x");
        assert_eq!(visible("обычный текст «1»"), "обычный текст «1»");
        let long = visible(&"a".repeat(5000));
        assert!(long.contains("всего 5000 символов") && long.len() < 2200);
    }

    #[test]
    fn hides_keys() {
        let key = format!("PHK-{}", "aB3_-".repeat(6));
        assert_eq!(hide_secrets(&format!("ADMIN_KEY={key}\n  {key}")), "ADMIN_KEY=PHK-(скрыт)\n  PHK-(скрыт)");
        assert_eq!(hide_secrets("ph login <адрес> PHK-…"), "ph login <адрес> PHK-…");
    }

    #[test]
    fn whole_characters() {
        let text = "привет — ок".as_bytes();
        for cut in 0..text.len() {
            let mut c = Chunks::default();
            let mut out = c.push(&text[..cut]);
            out.push_str(&c.push(&text[cut..]));
            out.push_str(&c.finish());
            assert_eq!(out, "привет — ок");
        }
        let mut c = Chunks::default();
        assert_eq!(c.push(b"a\xffb"), "a\u{fffd}b");
    }
}
