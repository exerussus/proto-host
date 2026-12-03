//! Deck: вкладка на каждый сервер — живой терминал ssh справа, кнопки и таблицы слева. Логика серверов — в
//! deck-core и ph (`ph server add`, `ph server setup` идут прямо во вкладке терминала: пароль вводится в ssh).
//! Пока окно открыто, работает канал efc для агентов; опасное агент делает только после «Разрешить» здесь.

mod agent;
mod pty;
mod state;

use serde_json::Value;
use tauri::Manager;

#[tauri::command]
fn deck_state() -> Result<Value, String> {
    state::snapshot()
}

/// `ph -s <сервер> --json <аргументы>` → JSON (или текст).
#[tauri::command]
async fn ph_json(server: Option<String>, args: Vec<String>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || state::ph_json(server.as_deref(), &args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_deck_path(path: String) -> Result<Value, String> {
    state::set_deck_path(&path)?;
    state::snapshot()
}

pub fn run() {
    tauri::Builder::default()
        .manage(pty::Terminals::default())
        .manage(agent::Pending::default())
        .invoke_handler(tauri::generate_handler![
            deck_state,
            ph_json,
            set_deck_path,
            pty::pty_open,
            pty::pty_write,
            pty::pty_resize,
            pty::pty_close,
            agent::agent_answer,
            agent::agent_status,
            agent::agent_auto,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let pending = app.state::<agent::Pending>().inner().clone();
            agent::start(handle, pending);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Deck не запустился");
}
