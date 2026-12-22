//! deck.json — какие серверы есть и что на них. Обычно лежит в приватном проекте пользователя (вне этого репозитория).
//! Путь: DECK_CONFIG, иначе `%APPDATA%\proto-host\deck.json` (Linux: ~/.config/proto-host/deck.json).

use crate::actions::Action;
use crate::recipes::Recipe;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeckConfig {
    pub servers: Vec<Server>,
    /// Свои кнопки: в свой набор (`set`) или в стандартный.
    pub actions: Vec<Action>,
    /// Свои рецепты: скрипты относительно папки deck.json.
    pub recipes: Vec<Recipe>,
    pub agent: AgentConfig,
    /// Где лежит этот файл (не сохраняется).
    #[serde(skip)]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Server {
    /// Имя: оно же алиас в ~/.ssh/config (`ssh s2`) и профиль ph.
    pub name: String,
    /// IP или имя для ssh.
    pub host: String,
    pub user: String,
    pub port: u16,
    /// Домен хоста proto-host, если стоит.
    pub domain: String,
    /// Наборы кнопок: `server`, `proto-host` и свои.
    pub sets: Vec<String>,
    pub note: String,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            name: String::new(),
            host: String::new(),
            user: "root".into(),
            port: 22,
            domain: String::new(),
            sets: vec!["server".into()],
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentConfig {
    /// Что агент делает только с подтверждения человека: `danger` (по умолчанию), `change` (и изменения), `none`.
    pub confirm: String,
    /// Папка канала efc; пусто — `.efc-deck` рядом с deck.json.
    pub channel: String,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig { confirm: "danger".into(), channel: String::new() }
    }
}

pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DECK_CONFIG").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    config_dir().join("proto-host").join("deck.json")
}

pub(crate) fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("APPDATA").filter(|p| !p.is_empty()) {
            return PathBuf::from(p);
        }
    }
    if let Some(p) = std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    crate::ssh::home().join(".config")
}

impl DeckConfig {
    pub fn load(path: &Path) -> Result<DeckConfig, String> {
        let mut c = match std::fs::read(path) {
            Ok(b) => {
                let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b);
                serde_json::from_slice::<DeckConfig>(b).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DeckConfig::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        c.path = path.to_path_buf();
        Ok(c)
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::lock::replace_file(&self.path, text.as_bytes(), false)
    }

    /// Изменить файл под замком: перечитать, поправить, записать. Правки, сделанные другими программами, пока
    /// шёл рецепт или вводился пароль, не теряются.
    pub fn update<T>(path: &Path, f: impl FnOnce(&mut DeckConfig) -> Result<T, String>) -> Result<T, String> {
        let _lock = crate::lock::FileLock::acquire(path)?;
        let mut c = DeckConfig::load(path)?;
        let out = f(&mut c)?;
        c.save()?;
        Ok(out)
    }

    pub fn dir(&self) -> PathBuf {
        self.path.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    pub fn server(&self, name: &str) -> Result<&Server, String> {
        // имя уходит в командную строку ssh: `-oProxyCommand=…` вместо имени запустил бы программу на этом ПК
        if !is_valid_name(name) {
            return Err(format!("имя сервера «{name}»: латиница в нижнем регистре, цифры и дефис"));
        }
        self.servers
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("нет сервера «{name}» (список: ph server list)"))
    }

    /// Добавить или заменить по имени.
    pub fn upsert(&mut self, server: Server) {
        match self.servers.iter_mut().find(|s| s.name == server.name) {
            Some(s) => *s = server,
            None => self.servers.push(server),
        }
    }

    pub fn channel_dir(&self) -> PathBuf {
        if self.agent.channel.is_empty() {
            self.dir().join(".efc-deck")
        } else {
            let p = PathBuf::from(&self.agent.channel);
            if p.is_absolute() {
                p
            } else {
                self.dir().join(p)
            }
        }
    }
}

/// Имя сервера: латиница в нижнем регистре, цифры, дефис (оно же алиас ssh и профиль ph).
pub fn is_valid_name(name: &str) -> bool {
    protohost_contracts::is_valid_id(name)
}

/// Хост для ssh: IP или DNS-имя, без пробелов и опасных символов.
pub fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('-')
        && host.bytes().all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("deck-cfg-{}", std::process::id()));
        let path = dir.join("deck.json");
        let mut c = DeckConfig::load(&path).unwrap();
        assert!(c.servers.is_empty());
        c.upsert(Server { name: "s2".into(), host: "203.0.113.5".into(), ..Default::default() });
        c.save().unwrap();
        let c = DeckConfig::load(&path).unwrap();
        assert_eq!(c.server("s2").unwrap().user, "root");
        assert_eq!(c.channel_dir(), dir.join(".efc-deck"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hosts() {
        assert!(is_valid_host("82.114.228.97"));
        assert!(is_valid_host("api.example.com"));
        assert!(!is_valid_host("-oProxyCommand=x"));
        assert!(!is_valid_host("a b"));
        assert!(!is_valid_host("a;b"));
    }
}
