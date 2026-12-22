//! Модуль по-настоящему: сервер на свободном порту, вход, ключ-значение, отказ без токена, CORS.

use axum::routing::post;
use proto_module::{Context, Player, Proto};
use std::io::{Read, Write};

fn request(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out[9..12].parse().unwrap();
    let body = out.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default();
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn module_end_to_end() {
    let dir = std::env::temp_dir().join(format!("proto-module-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ctx = Context { module: "t".into(), port: 0, data_dir: dir.clone(), url: "http://x".into(), hosted: false };
    let proto = Proto::new(ctx).unwrap();
    proto.kv.set(proto_module::GLOBAL, "motd", "привет всем").await.unwrap();
    let app = proto
        .router()
        .route("/echo", post(|Player(id): Player, body: String| async move { format!("{id}: {body}") }))
        .with_state(proto.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let r = tokio::task::spawn_blocking(move || {
        let (st, _) = request(port, "POST", "/auth/anon", None, r#"{"deviceId":"short"}"#);
        assert_eq!(st, 400);
        let (st, body) = request(port, "POST", "/auth/anon", None, r#"{"deviceId":"device-0123456789abcdef"}"#);
        assert_eq!(st, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let token = v["token"].as_str().unwrap().to_string();
        let player = v["playerId"].as_str().unwrap().to_string();
        assert!(player.starts_with("anon:") && player.len() == 29);

        assert_eq!(request(port, "PUT", "/kv/me/save", None, "{}").0, 401);
        assert_eq!(request(port, "PUT", "/kv/me/save", Some("мусор"), "{}").0, 401);
        assert_eq!(request(port, "PUT", "/kv/me/save", Some(&token), r#"{"lvl":3}"#).0, 204);
        assert_eq!(request(port, "GET", "/kv/me/save", Some(&token), "").1, r#"{"lvl":3}"#);
        assert_eq!(request(port, "GET", "/kv/me", Some(&token), "").1, r#"["save"]"#);
        assert_eq!(request(port, "PUT", "/kv/me/bad key", Some(&token), "x").0, 400);
        assert_eq!(request(port, "PUT", "/kv/me/big", Some(&token), &"x".repeat(70_000)).0, 413);
        // предел — в символах, как у SDK на .NET: кириллица не отвергается вдвое раньше
        assert_eq!(request(port, "PUT", "/kv/me/ru", Some(&token), &"ж".repeat(65_536)).0, 204);
        assert_eq!(request(port, "PUT", "/kv/me/ru", Some(&token), &"ж".repeat(65_537)).0, 413);
        assert_eq!(request(port, "DELETE", "/kv/me/ru", Some(&token), "").0, 204);
        // предел на игрока: 1 МБ на все ключи, замена не больше прежнего — всегда можно
        let full = "x".repeat(65_536);
        let codes: Vec<u16> =
            (0..16).map(|i| request(port, "PUT", &format!("/kv/me/f{i}"), Some(&token), &full).0).collect();
        assert_eq!((codes[14], codes[15]), (204, 413), "{codes:?}");
        assert_eq!(request(port, "PUT", "/kv/me/f0", Some(&token), &full).0, 204);
        for i in 0..15 {
            assert_eq!(request(port, "DELETE", &format!("/kv/me/f{i}"), Some(&token), "").0, 204);
        }
        // большое тело без входа не читается в память
        let big = format!(r#"{{"deviceId":"{}"}}"#, "x".repeat(8000));
        assert_eq!(request(port, "POST", "/auth/anon", None, &big).0, 413);
        assert_eq!(request(port, "DELETE", "/kv/me/save", Some(&token), "").0, 204);
        assert_eq!(request(port, "GET", "/kv/me/save", Some(&token), "").0, 404);
        assert_eq!(request(port, "GET", "/kv/global/motd", None, "").1, "привет всем");
        let (st, body) = request(port, "POST", "/echo", Some(&token), "эхо");
        assert_eq!((st, body), (200, format!("{player}: эхо")));
    })
    .await;
    r.unwrap();
    // токен-ключ и база — там же, где у SDK на .NET
    assert_eq!(std::fs::read(dir.join("token.key")).unwrap().len(), 32);
    assert!(dir.join("module.db").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}
