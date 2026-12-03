use crate::error::{PhError, Result};

/// Адрес сервера для HTTP(S): схема, хост, порт.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpTarget {
    pub tls: bool,
    pub host: String,
    pub port: u16,
}

impl HttpTarget {
    /// `https://api.example.com:8443`, `http://127.0.0.1:5080`, `api.example.com` (= https). Путь не допускается.
    pub fn parse(raw: &str) -> Result<HttpTarget> {
        let s = raw.trim().trim_end_matches('/');
        let (tls, rest) = if let Some(r) = s.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = s.strip_prefix("http://") {
            (false, r)
        } else if s.contains("://") {
            return Err(PhError::new(format!("«{raw}»: поддерживаются только http:// и https://")));
        } else {
            (true, s)
        };
        if rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('@') {
            return Err(PhError::new(format!("«{raw}»: нужен адрес вида https://api.example.com:8443 без пути")));
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !h.contains(']') || h.ends_with(']') => {
                let port = p.parse::<u16>().map_err(|_| PhError::new(format!("«{raw}»: неверный порт")))?;
                (h.to_string(), port)
            }
            _ => (rest.to_string(), if tls { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err(PhError::new(format!("«{raw}»: нет имени сервера")));
        }
        Ok(HttpTarget { tls, host, port })
    }

    /// Обратно в адрес; порт по умолчанию не пишется.
    pub fn url(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let default = if self.tls { 443 } else { 80 };
        if self.port == default {
            format!("{scheme}://{}", self.host)
        } else {
            format!("{scheme}://{}:{}", self.host, self.port)
        }
    }

    /// Значение заголовка Host.
    pub fn host_header(&self) -> String {
        let default = if self.tls { 443 } else { 80 };
        if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let t = HttpTarget::parse("https://api.example.com:8443/").unwrap();
        assert_eq!((t.tls, t.host.as_str(), t.port), (true, "api.example.com", 8443));
        assert_eq!(t.url(), "https://api.example.com:8443");
        let t = HttpTarget::parse("http://127.0.0.1:5080").unwrap();
        assert_eq!((t.tls, t.port), (false, 5080));
        let t = HttpTarget::parse("api.example.com").unwrap();
        assert_eq!((t.tls, t.port), (true, 443));
        assert_eq!(t.url(), "https://api.example.com");
        assert!(HttpTarget::parse("ftp://x").is_err());
        assert!(HttpTarget::parse("https://x/m/echo").is_err());
        assert!(HttpTarget::parse("https://x:99999").is_err());
    }
}
