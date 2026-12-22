use crate::Context;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;

/// Запустить модуль: на 127.0.0.1:PROTO_PORT под хостом, на localhost:5100 локально. CORS для любого источника
/// (клиенты — игры и страницы с разных адресов; доступ — по токену, а не по cookie). Остановка по SIGTERM.
#[cfg(feature = "sqlite")]
pub async fn serve(app: Router, proto: &crate::Proto) -> std::io::Result<()> {
    serve_on(app, &proto.ctx).await
}

/// То же без базы: модулю хватает окружения хоста.
pub async fn serve_on(app: Router, ctx: &Context) -> std::io::Result<()> {
    let app = app.layer(axum::middleware::from_fn(cors));
    let addr = if ctx.hosted { ("127.0.0.1", ctx.port) } else { ("localhost", ctx.port) };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("модуль {} слушает {}", ctx.module, listener.local_addr()?);
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn cors(req: Request, next: Next) -> Response {
    let preflight = req.method() == Method::OPTIONS;
    // какие заголовки просит страница, такие и разрешаются (как AllowAnyHeader в SDK на .NET)
    let asked = req.headers().get("access-control-request-headers").filter(|_| preflight).cloned();
    let mut resp = if preflight { StatusCode::NO_CONTENT.into_response() } else { next.run(req).await };
    let h = resp.headers_mut();
    h.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    h.insert("access-control-allow-headers", asked.unwrap_or(HeaderValue::from_static("authorization, content-type")));
    h.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"));
    h.insert("access-control-max-age", HeaderValue::from_static("86400"));
    resp
}
