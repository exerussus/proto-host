//! Ключ-значение в SQLite модуля (таблица kv — как в SDK на .NET). Данные игрока — область `p:<id>`, общие —
//! `global` (пишет только сам модуль). Значение — текст (обычно JSON) до 64 КБ.

use crate::auth::{error, Player};
use crate::{Db, Proto};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};

pub const GLOBAL: &str = "global";
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct Kv(Db);

pub fn player_scope(player: &str) -> String {
    format!("p:{player}")
}

pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && key.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Kv {
    pub fn new(db: Db) -> rusqlite::Result<Kv> {
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS kv (
                    scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, updated INTEGER NOT NULL,
                    PRIMARY KEY (scope, key));",
            )
        })?;
        Ok(Kv(db))
    }

    pub async fn get(&self, scope: &str, key: &str) -> rusqlite::Result<Option<String>> {
        let (s, k) = (scope.to_string(), key.to_string());
        self.0
            .call(move |c| {
                use rusqlite::OptionalExtension;
                c.query_row("SELECT value FROM kv WHERE scope = ?1 AND key = ?2", [&s, &k], |r| r.get(0)).optional()
            })
            .await
    }

    pub async fn set(&self, scope: &str, key: &str, value: &str) -> rusqlite::Result<()> {
        let (s, k, v) = (scope.to_string(), key.to_string(), value.to_string());
        self.0
            .call(move |c| {
                c.execute(
                    "INSERT INTO kv (scope, key, value, updated) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (scope, key) DO UPDATE SET value = excluded.value, updated = excluded.updated",
                    rusqlite::params![s, k, v, now()],
                )
                .map(|_| ())
            })
            .await
    }

    pub async fn delete(&self, scope: &str, key: &str) -> rusqlite::Result<bool> {
        let (s, k) = (scope.to_string(), key.to_string());
        self.0.call(move |c| c.execute("DELETE FROM kv WHERE scope = ?1 AND key = ?2", [&s, &k]).map(|n| n > 0)).await
    }

    pub async fn keys(&self, scope: &str) -> rusqlite::Result<Vec<String>> {
        let s = scope.to_string();
        self.0
            .call(move |c| {
                let mut st = c.prepare("SELECT key FROM kv WHERE scope = ?1 ORDER BY key")?;
                let rows = st.query_map([&s], |r| r.get::<_, String>(0))?;
                rows.collect()
            })
            .await
    }
}

pub fn routes() -> Router<Proto> {
    Router::new()
        .route("/kv/me", get(list))
        .route("/kv/me/{key}", get(read).put(write).delete(remove))
        .route("/kv/global/{key}", get(global))
}

fn bad_key() -> Response {
    error(StatusCode::BAD_REQUEST, "ключ: латиница, цифры, . _ -, до 64 символов")
}

fn db_error(e: rusqlite::Error) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, &format!("база: {e}"))
}

fn text(value: String) -> Response {
    ([("content-type", "text/plain; charset=utf-8")], value).into_response()
}

async fn list(State(p): State<Proto>, Player(id): Player) -> Response {
    match p.kv.keys(&player_scope(&id)).await {
        Ok(keys) => Json(keys).into_response(),
        Err(e) => db_error(e),
    }
}

async fn read(State(p): State<Proto>, Player(id): Player, Path(key): Path<String>) -> Response {
    if !is_valid_key(&key) {
        return bad_key();
    }
    match p.kv.get(&player_scope(&id), &key).await {
        Ok(Some(v)) => text(v),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => db_error(e),
    }
}

async fn write(State(p): State<Proto>, Player(id): Player, Path(key): Path<String>, body: String) -> Response {
    if !is_valid_key(&key) {
        return bad_key();
    }
    if body.len() > MAX_VALUE_BYTES {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "значение длиннее 64 КБ");
    }
    match p.kv.set(&player_scope(&id), &key, &body).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_error(e),
    }
}

async fn remove(State(p): State<Proto>, Player(id): Player, Path(key): Path<String>) -> Response {
    if !is_valid_key(&key) {
        return bad_key();
    }
    match p.kv.delete(&player_scope(&id), &key).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_error(e),
    }
}

async fn global(State(p): State<Proto>, Path(key): Path<String>) -> Response {
    if !is_valid_key(&key) {
        return bad_key();
    }
    match p.kv.get(GLOBAL, &key).await {
        Ok(Some(v)) => text(v),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => db_error(e),
    }
}
