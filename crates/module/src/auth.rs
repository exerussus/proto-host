//! Вход. Анонимный: клиент присылает свой случайный deviceId (16–128 символов), получает токен на 30 дней;
//! id игрока — `anon:` + первые 24 знака hex(SHA-256(deviceId)). Защищённый обработчик принимает [`Player`].

use crate::Proto;
use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnonLogin {
    #[serde(default)]
    device_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginResult {
    token: String,
    player_id: String,
}

/// Вход открыт всем, а тело читается в память до проверок — больше deviceId со служебным ему не нужно.
const MAX_LOGIN_BODY: usize = 4 * 1024;

pub fn routes() -> Router<Proto> {
    Router::new().route("/auth/anon", post(anon).layer(DefaultBodyLimit::max(MAX_LOGIN_BODY)))
}

async fn anon(State(p): State<Proto>, Json(req): Json<AnonLogin>) -> Response {
    // длина — в единицах UTF-16, как в SDK на .NET
    let n = req.device_id.encode_utf16().count();
    if !(16..=128).contains(&n) {
        return error(StatusCode::BAD_REQUEST, "deviceId: от 16 до 128 символов");
    }
    let hex: String = Sha256::digest(req.device_id.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let player_id = format!("anon:{}", &hex[..24]);
    Json(LoginResult { token: p.tokens.issue(&player_id), player_id }).into_response()
}

/// Игрок с действующим токеном (`Authorization: Bearer …`); иначе ответ 401.
pub struct Player(pub String);

impl FromRequestParts<Proto> for Player {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, p: &Proto) -> Result<Self, Self::Rejection> {
        let header = parts.headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
        let Some(token) = header.strip_prefix("Bearer ") else {
            return Err(error(StatusCode::UNAUTHORIZED, "нужен вход"));
        };
        p.tokens
            .validate(token.trim())
            .map(Player)
            .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "вход устарел, войдите заново"))
    }
}

pub fn error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "error": text }))).into_response()
}
