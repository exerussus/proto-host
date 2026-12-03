//! Образец модуля на Rust. Сборка для сервера: cargo build --release --target x86_64-unknown-linux-musl -p echo-rs,
//! затем папка с echo-rs и module.json → ph deploy echo-rs <папка>.

use axum::routing::{get, post};
use proto_module::{Player, Proto};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let proto = Proto::from_env()?;
    let app = proto
        .router()
        .route("/", get(|| async { "echo-rs" }))
        .route("/echo", post(|Player(id): Player, body: String| async move { format!("{id}: {body}") }))
        .with_state(proto.clone());
    proto_module::serve(app, &proto).await
}
