//! Терминалы: настоящий ssh (или ph) в псевдоконсоли (ConPTY на Windows); вывод — событием `pty` в окно.

use base64::Engine;
use portable_pty::{native_pty_system, Child, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

#[derive(Default, Clone)]
pub struct Terminals {
    map: Arc<Mutex<HashMap<u64, Term>>>,
    next: Arc<AtomicU64>,
}

/// `kind`: `ssh` — терминал сервера; `ph` — команда ph (добавить сервер, рецепт) с аргументами.
#[tauri::command]
pub fn pty_open(
    app: AppHandle,
    terms: State<'_, Terminals>,
    kind: String,
    args: Vec<String>,
    cols: u16,
    rows: u16,
) -> Result<u64, String> {
    let program = match kind.as_str() {
        "ssh" => "ssh".into(),
        "ph" => crate::state::ph_program()?.display().to_string(),
        _ => return Err(format!("неизвестный терминал «{kind}»")),
    };
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize { rows: rows.max(5), cols: cols.max(20), pixel_width: 0, pixel_height: 0 })
        .map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(program);
    for a in &args {
        cmd.arg(a);
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        cmd.cwd(home);
    }
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

    let id = terms.next.fetch_add(1, Ordering::SeqCst) + 1;
    terms.map.lock().map_err(|e| e.to_string())?.insert(id, Term { master: pair.master, writer, killer });

    // вывод — пока консоль открыта
    let out = app.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let data = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                    let _ = out.emit("pty", json!({ "id": id, "data": data }));
                }
            }
        }
    });

    // конец — по завершению процесса: псевдоконсоль Windows сама вывод не закрывает
    let map = terms.map.clone();
    std::thread::spawn(move || {
        let code = child.wait().map(|s| s.exit_code() as i64).unwrap_or(-1);
        // дать дочитать последний вывод, затем закрыть консоль (читатель получит конец)
        std::thread::sleep(std::time::Duration::from_millis(300));
        if let Ok(mut m) = map.lock() {
            m.remove(&id);
        }
        let _ = app.emit("pty-exit", json!({ "id": id, "code": code }));
    });
    Ok(id)
}

#[tauri::command]
pub fn pty_write(terms: State<'_, Terminals>, id: u64, data: String) -> Result<(), String> {
    let mut map = terms.map.lock().map_err(|e| e.to_string())?;
    let t = map.get_mut(&id).ok_or("терминал закрыт")?;
    t.writer.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
    t.writer.flush().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn pty_resize(terms: State<'_, Terminals>, id: u64, cols: u16, rows: u16) -> Result<(), String> {
    let map = terms.map.lock().map_err(|e| e.to_string())?;
    if let Some(t) = map.get(&id) {
        t.master
            .resize(PtySize { rows: rows.max(5), cols: cols.max(20), pixel_width: 0, pixel_height: 0 })
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn pty_close(terms: State<'_, Terminals>, id: u64) -> Result<(), String> {
    if let Some(mut t) = terms.map.lock().map_err(|e| e.to_string())?.remove(&id) {
        let _ = t.killer.kill();
    }
    Ok(())
}
