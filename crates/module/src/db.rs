use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// SQLite модуля (`module.db`, журнал WAL). Запросы — в пуле блокирующих потоков, чтобы не держать асинхронные.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Db> {
        let c = Connection::open(path)?;
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Db(Arc::new(Mutex::new(c))))
    }

    /// Синхронно (для начальной настройки и тестов).
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let c = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(&c)
    }

    /// Из асинхронного кода.
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> rusqlite::Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.with(f)).await.unwrap_or_else(|e| {
            Err(rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string()))))
        })
    }
}
