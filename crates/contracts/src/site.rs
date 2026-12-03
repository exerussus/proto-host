//! Сайты: статика без своего процесса, раздаёт Caddy. Типы публикации и состояния — общие для хоста, ph и Deck.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Файл с настройками в корне публикуемой папки. На сайт не попадает; едет вместе с релизом и откатывается с ним.
pub const SITE_SETTINGS_FILE: &str = "proto-site.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteSettings {
    /// Одностраничное приложение: неизвестный путь отдаёт /index.html.
    pub spa: bool,
    /// Content-Security-Policy; пусто — не задаётся.
    pub csp: String,
    /// Дополнительные заголовки ответа.
    pub headers: BTreeMap<String, String>,
    pub redirects: Vec<SiteRedirect>,
    /// Пути, которые никогда не меняются (кэш на год), шаблоны Caddy: `/_app/immutable/*`.
    /// Файлы с хешем в имени (`main.4OKZPFFG.js`, `index-a1b2c3d4.css`) — всегда.
    pub immutable: Vec<String>,
    /// Не выставлять заголовки безопасности по умолчанию (HSTS, nosniff, запрет встраивания в чужие страницы).
    pub no_default_headers: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRedirect {
    pub from: String,
    pub to: String,
    #[serde(default = "default_redirect")]
    pub status: u16,
}

fn default_redirect() -> u16 {
    308
}

impl SiteSettings {
    /// Проверка до публикации: текст ошибки или Ok.
    pub fn validate(&self) -> Result<(), String> {
        let clean = |s: &str| !s.contains(['\r', '\n']);
        if !clean(&self.csp) {
            return Err("csp: перевод строки недопустим".into());
        }
        for (k, v) in &self.headers {
            let token = !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
            if !token || !clean(v) {
                return Err(format!("заголовок «{k}»: имя — латиница, цифры, дефис; значение в одну строку"));
            }
        }
        for r in &self.redirects {
            if !r.from.starts_with('/') || !clean(&r.from) || !clean(&r.to) || r.to.is_empty() {
                return Err(format!("редирект «{}» → «{}»: from начинается с /, оба в одну строку", r.from, r.to));
            }
            if ![301, 302, 307, 308].contains(&r.status) {
                return Err(format!("редирект «{}»: код 301, 302, 307 или 308", r.from));
            }
        }
        for p in &self.immutable {
            if !p.starts_with('/') || !clean(p) {
                return Err(format!("immutable «{p}»: путь начинается с /"));
            }
        }
        Ok(())
    }
}

/// Файл публикации: путь в сайте (через `/`), SHA-256 (hex), размер.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishPlan {
    /// `replace` — сайт ровно из этих файлов; `add` — к текущему релизу добавить и заменить, ничего не удаляя.
    pub mode: String,
    pub files: Vec<PublishFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanAnswer {
    pub upload: String,
    /// SHA-256 файлов, которых на сервере нет: их — одним zip (имя файла в архиве = SHA-256).
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteRoute {
    /// Путь на домене сайта: `/api` — запросы /api и /api/… уходят модулю как есть.
    pub path: String,
    pub module: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteReleaseInfo {
    pub release: i64,
    pub files: usize,
    pub bytes: u64,
    pub published_at: String,
    pub by: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteStatus {
    pub id: String,
    pub release: i64,
    pub releases: Vec<SiteReleaseInfo>,
    /// Адрес без своего домена: `https://<хост>/s/<id>/`.
    pub url: String,
    pub domains: Vec<String>,
    /// Домены, которые перенаправляются на первый из `domains` (например, www).
    pub aliases: Vec<String>,
    pub domain_urls: Vec<String>,
    pub routes: Vec<SiteRoute>,
    /// Имена ключей публикации.
    pub keys: Vec<String>,
}

/// Путь файла сайта: без `..`, без пустых и скрытых служебных частей, через `/`.
pub fn is_valid_site_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 512
        && !p.starts_with('/')
        && !p.contains('\\')
        && !p.contains(['\0', '\r', '\n'])
        && p.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(is_valid_site_path("index.html"));
        assert!(is_valid_site_path("_app/immutable/a.js"));
        assert!(!is_valid_site_path("../x"));
        assert!(!is_valid_site_path("/x"));
        assert!(!is_valid_site_path("a//b"));
        assert!(!is_valid_site_path("a\\b"));
    }

    #[test]
    fn settings() {
        let s: SiteSettings =
            serde_json::from_str(r#"{ "spa": true, "redirects": [{ "from": "/old", "to": "/new" }] }"#).unwrap();
        assert!(s.spa);
        assert_eq!(s.redirects[0].status, 308);
        assert!(s.validate().is_ok());
        let bad = SiteSettings { headers: [("X-A".into(), "a\nb".into())].into(), ..Default::default() };
        assert!(bad.validate().is_err());
    }
}
