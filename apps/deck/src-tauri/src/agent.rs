//! Канал efc для агентов, пока открыто окно. Опасное (по deck.json → agent.confirm) ждёт ответа человека:
//! окно получает событие `agent-ask`, ответ — команда `agent_answer`. Нет ответа 10 минут — отказ.
//! Автоматический режим (на время, только в памяти окна): подтверждения не спрашиваются.
//! Каждая команда агента видна вкладкой терминала своего сервера (события `agent-run`, `agent-out`, `agent-end`).

use deck_core::agent::{Agent, Confirm, Observer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

#[derive(Default, Clone)]
pub struct Pending {
    asks: Arc<Mutex<HashMap<u64, mpsc::Sender<bool>>>>,
    next: Arc<AtomicU64>,
    status: Arc<Mutex<Value>>,
    /// До какого момента подтверждения не спрашиваются.
    auto_until: Arc<Mutex<Option<Instant>>>,
}

impl Pending {
    fn auto_left(&self) -> Option<Duration> {
        let mut a = self.auto_until.lock().ok()?;
        match *a {
            Some(t) if t > Instant::now() => Some(t - Instant::now()),
            Some(_) => {
                *a = None;
                None
            }
            None => None,
        }
    }
}

struct UiConfirm {
    app: AppHandle,
    pending: Pending,
}

impl Confirm for UiConfirm {
    fn confirm(&self, text: &str) -> bool {
        self.confirm_until(text, &|| false)
    }

    fn confirm_until(&self, text: &str, cancelled: &dyn Fn() -> bool) -> bool {
        if self.pending.auto_left().is_some() {
            let _ = self.app.emit("agent-auto-pass", json!({ "text": text }));
            return true;
        }
        let (tx, rx) = mpsc::channel();
        let id = self.pending.next.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut m) = self.pending.asks.lock() {
            m.insert(id, tx);
        }
        let _ = self.app.emit("agent-ask", json!({ "id": id, "text": text }));
        let until = Instant::now() + Duration::from_secs(600);
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(yes) => break yes,
                Err(mpsc::RecvTimeoutError::Timeout) if !cancelled() && Instant::now() < until => {}
                Err(_) => break false,
            }
        };
        if let Ok(mut m) = self.pending.asks.lock() {
            m.remove(&id);
        }
        let _ = self.app.emit("agent-asked", json!({ "id": id }));
        answer
    }
}

struct UiObserver {
    app: AppHandle,
    next: AtomicU64,
}

impl Observer for UiObserver {
    fn start(&self, server: &str, title: &str) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.app.emit("agent-run", json!({ "id": id, "server": server, "title": title }));
        id
    }
    fn output(&self, id: u64, text: &str) {
        let _ = self.app.emit("agent-out", json!({ "id": id, "text": text }));
    }
    fn end(&self, id: u64, code: i32) {
        let _ = self.app.emit("agent-end", json!({ "id": id, "code": code }));
    }
}

pub fn start(app: AppHandle, pending: Pending) {
    let set = |v: Value| {
        if let Ok(mut s) = pending.status.lock() {
            *s = v;
        }
    };
    let path = crate::state::deck_path();
    let config = match deck_core::DeckConfig::load(&path) {
        Ok(c) => c,
        Err(e) => return set(json!({ "ok": false, "error": e })),
    };
    let ph = match crate::state::ph_program() {
        Ok(p) => p,
        Err(e) => return set(json!({ "ok": false, "error": e })),
    };
    let channel = config.channel_dir();
    let mut cfg = efc_core::server::ServerConfig::new(&channel, "deck", env!("CARGO_PKG_VERSION"));
    cfg.title = "Deck: серверы, proto-host, команды".into();
    cfg.how_to_start = "Открыть Deck на ПК пользователя (или ph agent serve)".into();
    let confirm = Arc::new(UiConfirm { app: app.clone(), pending: pending.clone() });
    let observer = Arc::new(UiObserver { app, next: AtomicU64::new(0) });
    let agent = match Agent::new(path, ph, confirm, Some(observer)) {
        Ok(a) => a,
        Err(e) => return set(json!({ "ok": false, "error": e })),
    };
    match efc_core::server::Server::start(cfg, Arc::new(agent)) {
        Ok(server) => {
            set(json!({ "ok": true, "channel": channel.display().to_string() }));
            // сервер живёт, пока живёт окно
            std::mem::forget(server);
        }
        Err(e) => set(json!({ "ok": false, "error": format!("{e:?}") })),
    }
}

#[tauri::command]
pub fn agent_answer(pending: State<'_, Pending>, id: u64, yes: bool) -> Result<(), String> {
    if let Some(tx) = pending.asks.lock().map_err(|e| e.to_string())?.remove(&id) {
        let _ = tx.send(yes);
    }
    Ok(())
}

/// Состояние канала и автоматического режима (`autoSeconds` — сколько осталось, 0 — выключен).
#[tauri::command]
pub fn agent_status(pending: State<'_, Pending>) -> Value {
    let mut v = pending.status.lock().map(|s| s.clone()).unwrap_or(Value::Null);
    let left = pending.auto_left().map(|d| d.as_secs()).unwrap_or(0);
    if let Value::Object(m) = &mut v {
        m.insert("autoSeconds".into(), json!(left));
    }
    v
}

/// Включить автоматический режим на `minutes` (1–720) или выключить (`0`).
#[tauri::command]
pub fn agent_auto(pending: State<'_, Pending>, minutes: u64) -> Result<Value, String> {
    {
        let mut a = pending.auto_until.lock().map_err(|e| e.to_string())?;
        *a = match minutes {
            0 => None,
            m if m <= 720 => Some(Instant::now() + Duration::from_secs(m * 60)),
            _ => return Err("не больше 720 минут".into()),
        };
    }
    Ok(agent_status(pending))
}
