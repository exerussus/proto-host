use std::path::PathBuf;

/// Что хост сообщает модулю через окружение. Без хоста (`cargo run`): порт 5100, данные в ./data.
#[derive(Debug, Clone)]
pub struct Context {
    pub module: String,
    pub port: u16,
    pub data_dir: PathBuf,
    /// Публичный адрес модуля: `https://<хост>/m/<id>`.
    pub url: String,
    /// Запущен хостом (а не локально).
    pub hosted: bool,
}

impl Context {
    pub fn from_env() -> Context {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let hosted = var("PROTO_MODULE").is_some();
        let port = var("PROTO_PORT").and_then(|p| p.parse().ok()).unwrap_or(5100);
        Context {
            module: var("PROTO_MODULE").unwrap_or_else(|| "local".into()),
            port,
            data_dir: var("PROTO_DATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("data")),
            url: var("PROTO_URL").unwrap_or_else(|| format!("http://localhost:{port}")),
            hosted,
        }
    }

    /// Секрет модуля (`ph secret <id> ИМЯ=…`).
    pub fn secret(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }
}
