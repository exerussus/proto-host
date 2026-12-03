//! ph — управление proto-host: модули, секреты, домены, бэкапы, несколько серверов.

mod api;
mod commands;
mod config;
mod error;
mod http;
mod pack;
mod print;
mod protect;
mod server;
mod site;
mod target;
mod transport;

use std::process::ExitCode;

fn main() -> ExitCode {
    // как у обычных утилит: закрытый конвейер (ph status | head) молча завершает процесс, а не роняет его
    #[cfg(unix)]
    // SAFETY: смена реакции на сигнал до запуска потоков.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = commands::split_globals(args).and_then(|(g, rest)| {
        let json = g.json;
        commands::run(g, rest).map_err(|e| (e, json)).map_err(|(e, json)| {
            if json {
                print::json(&serde_json::json!({ "error": e.message, "code": e.code }));
            }
            e
        })
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ошибка: {}", e.message);
            ExitCode::from(e.code.clamp(1, 255) as u8)
        }
    }
}
