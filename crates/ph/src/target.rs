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
        // IPv6 — в квадратных скобках: `[2001:db8::1]:8443`; внутри host хранится без них
        let bad_port = || PhError::new(format!("«{raw}»: неверный порт"));
        let default = if tls { 443 } else { 80 };
        let (host, port) = if let Some(r) = rest.strip_prefix('[') {
            let Some((h, tail)) = r.split_once(']') else {
                return Err(PhError::new(format!("«{raw}»: нет «]»")));
            };
            if h.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(PhError::new(format!("«{raw}»: в скобках — адрес IPv6")));
            }
            let port = match tail.strip_prefix(':') {
                Some(p) => p.parse::<u16>().map_err(|_| bad_port())?,
                None if tail.is_empty() => default,
                None => return Err(bad_port()),
            };
            (h.to_string(), port)
        } else {
            match rest.split_once(':') {
                Some((_, p)) if p.contains(':') => {
                    return Err(PhError::new(format!("«{raw}»: адрес IPv6 — в скобках: [2001:db8::1]:8443")))
                }
                Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| bad_port())?),
                None => (rest.to_string(), default),
            }
        };
        if host.is_empty() {
            return Err(PhError::new(format!("«{raw}»: нет имени сервера")));
        }
        Ok(HttpTarget { tls, host, port })
    }

    /// Имя для адреса: IPv6 — в скобках.
    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// Эта же машина: без шифрования наружу ничего не уходит.
    pub fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    /// Обратно в адрес; порт по умолчанию не пишется.
    pub fn url(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let default = if self.tls { 443 } else { 80 };
        if self.port == default {
            format!("{scheme}://{}", self.authority())
        } else {
            format!("{scheme}://{}:{}", self.authority(), self.port)
        }
    }

    /// Значение заголовка Host.
    pub fn host_header(&self) -> String {
        let default = if self.tls { 443 } else { 80 };
        if self.port == default {
            self.authority()
        } else {
            format!("{}:{}", self.authority(), self.port)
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
        let t = HttpTarget::parse("https://[2001:db8::1]:8443").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("2001:db8::1", 8443));
        assert_eq!((t.url().as_str(), t.host_header().as_str()), ("https://[2001:db8::1]:8443", "[2001:db8::1]:8443"));
        assert_eq!(HttpTarget::parse("https://[::1]").unwrap().url(), "https://[::1]");
        assert!(HttpTarget::parse("https://2001:db8::1").is_err());
        assert!(HttpTarget::parse("http://127.0.0.1:1").unwrap().is_loopback());
        assert!(!HttpTarget::parse("http://127.0.0.1.evil.com").unwrap().is_loopback());
        assert!(HttpTarget::parse("ftp://x").is_err());
        assert!(HttpTarget::parse("https://x/m/echo").is_err());
        assert!(HttpTarget::parse("https://x:99999").is_err());
    }
}
