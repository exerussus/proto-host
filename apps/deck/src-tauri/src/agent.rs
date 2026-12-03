//! Канал efc для агентов, пока открыто окно. Опасное (по deck.json → agent.confirm) ждёт ответа человека:
//! окно получает событие `agent-ask`, ответ — команда `agent_answer`. Нет ответа 10 минут — отказ.

use deck_core::agent::{Agent, Confirm};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};

#[derive(Default, Clone)]
pub struct Pending {
    asks: Arc<Mutex<HashMap<u64, mpsc::Sender<bool>>>>,
    next: Arc<AtomicU64>,
    status: Arc<Mutex<Value>>,
}

struct UiConfirm {
    app: AppHandle,
    pending: Pending,
}

impl Confirm for UiConfirm {
    fn confirm(&self, text: &str) -> bool {
        let (tx, rx) = mpsc::channel();
        let id = self.pending.next.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut m) = self.pending.asks.lock() {
            m.insert(id, tx);
        }
        let _ = self.app.emit("agent-ask", json!({ "id": id, "text": text }));
        let answer = rx.recv_timeout(Duration::from_secs(600)).unwrap_or(false);
        if let Ok(mut m) = self.pending.asks.lock() {
            m.remove(&id);
        }
        let _ = self.app.emit("agent-asked", json!({ "id": id }));
        answer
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
    let agent = Agent { config_path: path, ph, confirm: Arc::new(UiConfirm { app, pending: pending.clone() }) };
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

#[tauri::command]
pub fn agent_status(pending: State<'_, Pending>) -> Value {
    pending.status.lock().map(|s| s.clone()).unwrap_or(Value::Null)
}
