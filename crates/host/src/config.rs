//! host.json. Поля прежнего хоста читаются как есть; новые имеют значения по умолчанию.

use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostConfig {
    pub domain: String,
    pub public_port: u16,
    /// Свой HTTP хоста на 127.0.0.1: /healthz и админ-API по ключу (за Caddy).
    pub listen_port: u16,
    pub port_range_start: u16,
    pub admin_key_hash: String,
    pub backup_hour: u32,
    pub backup_keep: usize,
    pub keep_releases: usize,
    /// Админ-API по HTTPS с ключом (как у прежнего хоста). false — только через ssh.
    pub admin_http: bool,
    /// Адрес админки Caddy: `unix//run/caddy/admin.sock` или `localhost:2019`.
    pub caddy_admin: String,
    /// Модули — под своими пользователями (`ph-<id>`); работает, когда хост запущен от root.
    pub isolate: bool,
    /// Копия ночных бэкапов на другой сервер.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_peer: Option<BackupPeer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPeer {
    /// Цель ssh от root этого сервера: `root@203.0.113.5`.
    pub ssh: String,
    /// Папка на том сервере; по умолчанию `/var/lib/proto-host/peer-backups/<домен этого хоста>`.
    #[serde(default)]
    pub dir: String,
}

impl Default for HostConfig {
    fn default() -> Self {
        HostConfig {
            domain: String::new(),
            public_port: 8443,
            listen_port: 5080,
            port_range_start: 20000,
            admin_key_hash: String::new(),
            backup_hour: 4,
            backup_keep: 7,
            keep_releases: 3,
            admin_http: true,
            caddy_admin: "unix//run/caddy/admin.sock".into(),
            isolate: true,
            backup_peer: None,
        }
    }
}

impl HostConfig {
    pub fn public_url(&self) -> String {
        if self.public_port == 443 {
            format!("https://{}", self.domain)
        } else {
            format!("https://{}:{}", self.domain, self.public_port)
        }
    }

    pub fn module_url(&self, id: &str) -> String {
        format!("{}/m/{id}", self.public_url())
    }

    pub fn domain_url(&self, domain: &str) -> String {
        if self.public_port == 443 {
            format!("https://{domain}/")
        } else {
            format!("https://{domain}:{}/", self.public_port)
        }
    }
}

/// Админ-ключ: `PHK-` + 24 случайных байта (base64url). На сервере хранится только SHA-256 (hex, верхний регистр).
pub fn generate_admin_key() -> String {
    let mut bytes = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("PHK-{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

pub fn hash_admin_key(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02X}")).collect()
}

/// Сравнение за постоянное время.
pub fn check_admin_key(key: &str, hash: &str) -> bool {
    if key.is_empty() || hash.is_empty() {
        return false;
    }
    let a = hash_admin_key(key);
    let (a, b) = (a.as_bytes(), hash.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y.to_ascii_uppercase())) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let k = generate_admin_key();
        assert!(k.starts_with("PHK-") && k.len() == 36);
        let h = hash_admin_key(&k);
        assert!(check_admin_key(&k, &h));
        assert!(check_admin_key(&k, &h.to_lowercase()));
        assert!(!check_admin_key("PHK-x", &h));
        assert!(!check_admin_key("", &h));
        // тот же хеш, что у прежнего хоста: Convert.ToHexString(SHA256("abc"))
        assert_eq!(hash_admin_key("abc"), "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD");
    }

    #[test]
    fn reads_old_host_json() {
        let c: HostConfig = serde_json::from_str(
            r#"{ "domain": "api.example.com", "publicPort": 8443, "listenPort": 5080, "portRangeStart": 20000,
                 "adminKeyHash": "AB", "backupHour": 4, "backupKeep": 7, "keepReleases": 3 }"#,
        )
        .unwrap();
        assert!(c.admin_http && c.isolate);
        assert_eq!(c.public_url(), "https://api.example.com:8443");
        assert_eq!(c.module_url("echo"), "https://api.example.com:8443/m/echo");
    }
}
