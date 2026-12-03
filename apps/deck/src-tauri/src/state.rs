//! Где что лежит (ph.json, deck.json, программа ph) и снимок для окна.

use deck_core::{actions, recipes, DeckConfig};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| deck_core::ssh::home().join(".config"))
}

pub fn ph_json_path() -> PathBuf {
    std::env::var_os("PH_CONFIG").map(PathBuf::from).unwrap_or_else(|| appdata().join("proto-host").join("ph.json"))
}

/// Путь к deck.json: из ph.json (`ph server config <путь>`), иначе по умолчанию.
pub fn deck_path() -> PathBuf {
    let from_ph = std::fs::read(ph_json_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).ok())
        .and_then(|v| v.get("deck").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.is_empty());
    from_ph.map(PathBuf::from).unwrap_or_else(deck_core::config::default_path)
}

pub fn set_deck_path(path: &str) -> Result<(), String> {
    let out = Command::new(ph_program()?).args(["server", "config", path]).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Программа ph: рядом с Deck, иначе из PATH.
pub fn ph_program() -> Result<PathBuf, String> {
    let exe = if cfg!(windows) { "ph.exe" } else { "ph" };
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            let p = dir.join(exe);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let p = dir.join(exe);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err("не найден ph — положите ph.exe в папку из PATH (например, %LOCALAPPDATA%\\Microsoft\\WindowsApps)".into())
}

pub fn snapshot() -> Result<Value, String> {
    let path = deck_path();
    let config = DeckConfig::load(&path)?;
    let servers: Vec<Value> = config
        .servers
        .iter()
        .map(|s| {
            json!({
                "name": s.name, "host": s.host, "user": s.user, "port": s.port, "domain": s.domain,
                "sets": s.sets, "note": s.note,
                "actions": actions::for_server(&config, s),
            })
        })
        .collect();
    Ok(json!({
        "deckPath": path.display().to_string(),
        "ph": ph_program().ok().map(|p| p.display().to_string()),
        "servers": servers,
        "recipes": recipes::all(&config),
        "channel": config.channel_dir().display().to_string(),
    }))
}

pub fn ph_json(server: Option<&str>, args: &[String]) -> Result<Value, String> {
    let mut cmd = Command::new(ph_program()?);
    if let Some(s) = server {
        cmd.args(["-s", s]);
    }
    cmd.arg("--json").args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // без окна консоли
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let parsed: Option<Value> = serde_json::from_str(&text).ok();
    if out.status.success() {
        return Ok(parsed.unwrap_or(Value::String(text)));
    }
    let err = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("ошибка: ").to_string());
    Err(err)
}
