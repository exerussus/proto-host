//! ph.json: профили серверов. Путь как у прежнего ph: %APPDATA%\proto-host\ph.json на Windows,
//! ~/.config/proto-host/ph.json на Linux; PH_CONFIG — другой файл (для проверок).

use crate::error::{PhError, Result};
use crate::protect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Profile {
    /// Публичный адрес хоста (https://…). Для профиля по HTTPS — куда ходить.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Цель ssh (`root@1.2.3.4` или имя из ~/.ssh/config). Задана — ph ходит через ssh, ключ не нужен.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh: String,
    /// Админ-ключ, защищённый (см. protect).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

impl Profile {
    pub fn transport_name(&self) -> &'static str {
        if self.ssh.is_empty() {
            "https"
        } else {
            "ssh"
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PhConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub current: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// Путь к deck.json (описание серверов для ph server и Deck); пусто — по умолчанию.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub deck: String,
    /// Совместимость: инструменты, написанные под прежний ph, читают `server` и `key` напрямую.
    /// Пишутся для текущего профиля по HTTPS; уйдут, когда эти инструменты перейдут на вызов ph.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

pub fn file_path() -> PathBuf {
    if let Some(p) = std::env::var_os("PH_CONFIG").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    config_dir().join("proto-host").join("ph.json")
}

fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("APPDATA").filter(|p| !p.is_empty()) {
            return PathBuf::from(p);
        }
    }
    if let Some(p) = std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
    PathBuf::from(home).join(".config")
}

impl PhConfig {
    /// Нет файла — пустые настройки. Старый формат (только server и key) становится профилем `main`.
    pub fn load() -> Result<PhConfig> {
        let path = file_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PhConfig::default()),
            Err(e) => return Err(PhError::new(format!("{}: {e}", path.display()))),
        };
        let text = text.trim_start_matches('\u{feff}');
        let mut config: PhConfig =
            serde_json::from_str(text).map_err(|e| PhError::new(format!("испорчен {}: {e}", path.display())))?;
        if config.profiles.is_empty() && !config.server.is_empty() {
            let profile =
                Profile { url: config.server.clone(), ssh: String::new(), key: protect::protect(&config.key)? };
            config.profiles.insert("main".into(), profile);
            config.current = "main".into();
        }
        Ok(config)
    }

    pub fn save(&mut self) -> Result<()> {
        self.refresh_legacy()?;
        let path = file_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| PhError::new(e.to_string()))?;
        write_private(&path, text.as_bytes())
    }

    fn refresh_legacy(&mut self) -> Result<()> {
        self.server.clear();
        self.key.clear();
        if let Some(p) = self.profiles.get(&self.current) {
            if p.ssh.is_empty() && !p.url.is_empty() {
                self.server = p.url.clone();
                self.key = protect::unprotect(&p.key)?;
            }
        }
        Ok(())
    }

    /// Профиль по имени (`-s`) или текущий.
    pub fn pick(&self, name: Option<&str>) -> Result<(String, Profile)> {
        let name = match name {
            Some(n) => n.to_string(),
            None if !self.current.is_empty() => self.current.clone(),
            None => {
                return Err(PhError::new("сервер не задан: ph login <адрес> <ключ> или ph connect <имя> <ssh-цель>"))
            }
        };
        match self.profiles.get(&name) {
            Some(p) => Ok((name, p.clone())),
            None => Err(PhError::new(format!("нет сервера «{name}» (список: ph profiles)"))),
        }
    }
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
