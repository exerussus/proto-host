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
    // Закрытый конвейер (ph status | head) завершает процесс молча. Не через SIGPIPE: тот убивал бы ph и тогда, когда
    // сервер закрыл соединение посреди отправки, — вместо сообщения с его ответом.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = info.payload().downcast_ref::<String>().map(String::as_str).unwrap_or("");
        // коды «конвейер закрыт»: 32 — Linux, 109 и 232 — Windows; остальное (диск полон) — обычная ошибка
        let closed = if cfg!(windows) { &["(os error 109)", "(os error 232)"][..] } else { &["(os error 32)"][..] };
        if text.starts_with("failed printing to std") && closed.iter().any(|c| text.contains(c)) {
            std::process::exit(141);
        }
        default_hook(info);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut json = args.iter().any(|a| a == "--json");
    let result = commands::split_globals(args).and_then(|(g, rest)| {
        json = g.json;
        commands::run(g, rest)
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json {
                print::json(&serde_json::json!({ "error": e.message, "code": e.code }));
            }
            eprintln!("ошибка: {}", e.message);
            ExitCode::from(e.code.clamp(1, 255) as u8)
        }
    }
}
