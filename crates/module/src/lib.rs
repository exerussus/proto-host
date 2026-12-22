//! SDK модуля proto-host на Rust (axum). Совместим с SDK на .NET: та же база `module.db` (таблица kv), тот же
//! формат токенов игроков и ключ `token.key` — модуль можно переписать с C# на Rust, не разлогинив игроков.
//!
//! ```no_run
//! use proto_module::{Player, Proto};
//! use axum::routing::post;
//!
//! #[tokio::main]
//! async fn main() {
//!     let proto = Proto::from_env().expect("окружение");
//!     let app = proto.router() // /auth/anon, /kv/…
//!         .route("/hello", post(|Player(id): Player| async move { format!("привет, {id}") }))
//!         .with_state(proto.clone());
//!     proto_module::serve(app, &proto).await.expect("сервер");
//! }
//! ```

#[cfg(feature = "sqlite")]
mod auth;
mod context;
#[cfg(feature = "sqlite")]
mod db;
#[cfg(feature = "sqlite")]
mod kv;
mod serve;
mod tokens;

#[cfg(feature = "sqlite")]
pub use auth::Player;
pub use context::Context;
#[cfg(feature = "sqlite")]
pub use db::Db;
#[cfg(feature = "sqlite")]
pub use kv::{Kv, GLOBAL, MAX_VALUE_BYTES, MAX_VALUE_CHARS};
#[cfg(feature = "sqlite")]
pub use serve::serve;
pub use serve::serve_on;
pub use tokens::Tokens;

#[cfg(feature = "sqlite")]
use std::sync::Arc;

/// Всё общее модуля: окружение, база, ключ-значение, токены. Дёшево клонируется (состояние axum).
#[cfg(feature = "sqlite")]
#[derive(Clone)]
pub struct Proto {
    pub ctx: Arc<Context>,
    pub db: Db,
    pub kv: Kv,
    pub tokens: Arc<Tokens>,
}

#[cfg(feature = "sqlite")]
impl Proto {
    pub fn from_env() -> std::io::Result<Proto> {
        Proto::new(Context::from_env())
    }

    pub fn new(ctx: Context) -> std::io::Result<Proto> {
        std::fs::create_dir_all(&ctx.data_dir)?;
        let db = Db::open(&ctx.data_dir.join("module.db")).map_err(std::io::Error::other)?;
        let kv = Kv::new(db.clone()).map_err(std::io::Error::other)?;
        let tokens = Arc::new(Tokens::load_or_create(&ctx.data_dir.join("token.key"))?);
        Ok(Proto { ctx: Arc::new(ctx), db, kv, tokens })
    }

    /// Готовые маршруты: `POST /auth/anon`, `/kv/me[/{key}]`, `GET /kv/global/{key}`.
    pub fn router(&self) -> axum::Router<Proto> {
        auth::routes().merge(kv::routes())
    }
}
