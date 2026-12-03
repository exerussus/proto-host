//! Маршруты Caddy. Запросы идут из Caddy прямо в модули и в папки статики — хост в пути запроса не стоит.
//! Хост собирает полный JSON-конфиг, пишет его в caddy.json (с ним Caddy стартует) и загружает в Caddy через
//! его админку (unix-сокет, доступ только у root).

use crate::config::HostConfig;
use crate::sites::SiteRouteInfo;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Что нужно знать о включённом модуле для маршрутов.
#[derive(Debug, Clone)]
pub struct ModuleRoute {
    pub id: String,
    pub port: u16,
    pub domains: Vec<String>,
    pub static_dir: Option<PathBuf>,
}

/// Типы для сжатых файлов Unity WebGL (`*.wasm.br` и т.п.): Content-Encoding + тип внутреннего файла.
const INNER_TYPES: [(&str, &str); 10] = [
    ("wasm", "application/wasm"),
    ("js", "application/javascript"),
    ("mjs", "application/javascript"),
    ("data", "application/octet-stream"),
    ("json", "application/json"),
    ("unityweb", "application/octet-stream"),
    ("html", "text/html; charset=utf-8"),
    ("css", "text/css"),
    ("svg", "image/svg+xml"),
    ("txt", "text/plain; charset=utf-8"),
];

/// Сайт с портами модулей для его путей.
#[derive(Debug, Clone)]
pub struct SiteRoute {
    pub info: SiteRouteInfo,
    /// (путь, порт модуля)
    pub ports: Vec<(String, u16)>,
}

/// Имена файлов с хешем сборки: `main.4OKZPFFG.js`, `index-a1b2c3d4.css` (8+ символов, есть цифра).
const HASHED: &str = r"[.-][A-Za-z0-9_]{8,}\.(js|mjs|css|woff2?|ttf|otf|png|jpe?g|gif|webp|avif|svg|wasm|map)$";
const HASHED_NO_DIGIT: &str = r"[.-][A-Za-z_]{8,}\.(js|mjs|css|woff2?|ttf|otf|png|jpe?g|gif|webp|avif|svg|wasm|map)$";

pub fn build(c: &HostConfig, modules: &[ModuleRoute], sites: &[SiteRoute]) -> Value {
    let mut top = Vec::new();

    // свои домены модулей: весь запрос модулю как есть
    for m in modules.iter().filter(|m| !m.domains.is_empty()) {
        top.push(json!({
            "match": [{ "host": m.domains }],
            "handle": [proxy(m.port, None)],
            "terminal": true
        }));
    }

    // сайты на своих доменах; запасные домены (www и т.п.) — перенаправление на основной
    for site in sites.iter().filter(|s| !s.info.domains.is_empty()) {
        top.push(json!({
            "match": [{ "host": site.info.domains }],
            "handle": [{ "handler": "subroute", "routes": site_routes(c, site) }],
            "terminal": true
        }));
        if !site.info.aliases.is_empty() {
            let primary = &site.info.domains[0];
            let base = c.domain_url(primary);
            let base = base.trim_end_matches('/');
            top.push(json!({
                "match": [{ "host": site.info.aliases }],
                "handle": [{
                    "handler": "static_response",
                    "status_code": 308,
                    "headers": { "Location": [format!("{base}{{http.request.uri}}")] }
                }],
                "terminal": true
            }));
        }
    }

    // адрес хоста: /m/<id>/www/ — статика, /m/<id>/… — модуль без префикса, /s/<id>/ — сайт, остальное — сам хост
    let mut host = Vec::new();
    for site in sites {
        let prefix = format!("/s/{}", site.info.id);
        host.push(redirect(&prefix, &format!("{prefix}/")));
        host.push(json!({
            "match": [{ "path": [format!("{prefix}/*")] }],
            "handle": [
                { "handler": "rewrite", "strip_path_prefix": prefix },
                { "handler": "subroute", "routes": site_routes(c, site) }
            ],
            "terminal": true
        }));
    }
    for m in modules {
        let prefix = format!("/m/{}", m.id);
        if let Some(dir) = &m.static_dir {
            host.push(redirect(&format!("{prefix}/www"), &format!("{prefix}/www/")));
            host.push(json!({
                "match": [{ "path": [format!("{prefix}/www/*")] }],
                "handle": [
                    { "handler": "rewrite", "strip_path_prefix": format!("{prefix}/www") },
                    { "handler": "subroute", "routes": static_routes(dir) }
                ],
                "terminal": true
            }));
        }
        host.push(redirect(&prefix, &format!("{prefix}/")));
        host.push(json!({
            "match": [{ "path": [format!("{prefix}/*")] }],
            "handle": [
                { "handler": "rewrite", "strip_path_prefix": prefix },
                proxy(m.port, Some(&prefix))
            ],
            "terminal": true
        }));
    }
    host.push(json!({ "handle": [proxy(c.listen_port, None)] }));
    top.push(json!({
        "match": [{ "host": [c.domain] }],
        "handle": [{ "handler": "subroute", "routes": host }],
        "terminal": true
    }));
    top.push(json!({ "handle": [{ "handler": "static_response", "status_code": 404 }] }));

    json!({
        "admin": { "listen": c.caddy_admin, "config": { "persist": false } },
        "apps": {
            "http": {
                "http_port": 80,
                "https_port": c.public_port,
                "servers": {
                    "proto-host": {
                        "listen": [format!(":{}", c.public_port)],
                        "routes": top
                    }
                }
            }
        }
    })
}

/// Сайт: сжатие, заголовки, пути модулей, редиректы, кэш, файлы (с SPA и своей 404).
fn site_routes(c: &HostConfig, site: &SiteRoute) -> Vec<Value> {
    let s = &site.info.settings;
    let root = site.info.root.to_string_lossy().to_string();
    let mut routes = Vec::new();
    routes.push(json!({
        "handle": [{ "handler": "encode", "encodings": { "zstd": {}, "gzip": {} }, "prefer": ["zstd", "gzip"] }]
    }));

    let mut headers = serde_json::Map::new();
    if !s.no_default_headers {
        if c.public_port == 443 {
            headers.insert("Strict-Transport-Security".into(), json!(["max-age=31536000"]));
        }
        headers.insert("X-Content-Type-Options".into(), json!(["nosniff"]));
        headers.insert("Referrer-Policy".into(), json!(["strict-origin-when-cross-origin"]));
        headers.insert("X-Frame-Options".into(), json!(["SAMEORIGIN"]));
    }
    if !s.csp.is_empty() {
        headers.insert("Content-Security-Policy".into(), json!([s.csp]));
    }
    for (k, v) in &s.headers {
        headers.insert(k.clone(), json!([v]));
    }
    if !headers.is_empty() {
        routes.push(json!({ "handle": [{ "handler": "headers", "response": { "set": headers } }] }));
    }

    for (path, port) in &site.ports {
        routes.push(json!({
            "match": [{ "path": [path, format!("{path}/*")] }],
            "handle": [proxy(*port, None)],
            "terminal": true
        }));
    }
    for r in &s.redirects {
        routes.push(json!({
            "match": [{ "path": [r.from] }],
            "handle": [{ "handler": "static_response", "status_code": r.status, "headers": { "Location": [r.to] } }],
            "terminal": true
        }));
    }

    // кэш: по умолчанию переспрашивать (ETag → 304); неизменяемое — на год
    routes.push(
        json!({ "handle": [{ "handler": "headers", "response": { "set": { "Cache-Control": ["no-cache"] } } }] }),
    );
    let immutable = json!({ "handler": "headers", "response": { "set": { "Cache-Control": ["public, max-age=31536000, immutable"] } } });
    routes.push(json!({
        "match": [{ "path_regexp": { "pattern": HASHED }, "not": [{ "path_regexp": { "pattern": HASHED_NO_DIGIT } }] }],
        "handle": [immutable.clone()]
    }));
    let mut patterns = vec!["/_app/immutable/*".to_string()];
    patterns.extend(s.immutable.iter().cloned());
    routes.push(json!({ "match": [{ "path": patterns }], "handle": [immutable] }));

    let mut tries =
        vec!["{http.request.uri.path}", "{http.request.uri.path}/index.html", "{http.request.uri.path}.html"];
    let exact = json!({ "file": { "root": root, "try_files": tries.clone() } });
    if s.spa {
        tries.push("/index.html");
    }
    routes.push(json!({
        "match": [{ "file": { "root": root, "try_files": tries } }],
        "handle": [{ "handler": "rewrite", "uri": "{http.matchers.file.relative}" }]
    }));
    if !s.spa && site.info.has_404 {
        routes.push(json!({
            "match": [{ "not": [exact] }],
            "handle": [
                { "handler": "rewrite", "uri": "/404.html" },
                { "handler": "file_server", "root": root, "status_code": 404 }
            ],
            "terminal": true
        }));
    }
    routes.push(json!({
        "handle": [{
            "handler": "file_server",
            "root": root,
            "index_names": ["index.html"],
            "precompressed": { "gzip": {} },
            "precompressed_order": ["gzip"]
        }]
    }));
    routes
}

fn proxy(port: u16, prefix: Option<&str>) -> Value {
    let mut p = json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": format!("127.0.0.1:{port}") }]
    });
    if let Some(prefix) = prefix {
        p["headers"] = json!({ "request": { "set": { "X-Forwarded-Prefix": [prefix] } } });
    }
    p
}

fn redirect(path: &str, to: &str) -> Value {
    json!({
        "match": [{ "path": [path] }],
        "handle": [{ "handler": "static_response", "status_code": 308, "headers": { "Location": [to] } }],
        "terminal": true
    })
}

fn static_routes(dir: &std::path::Path) -> Vec<Value> {
    let mut routes = Vec::new();
    for (suffix, encoding) in [("br", "br"), ("gz", "gzip")] {
        let specific: Vec<String> = INNER_TYPES.iter().map(|(ext, _)| format!("*.{ext}.{suffix}")).collect();
        for ((_, ct), pattern) in INNER_TYPES.iter().zip(&specific) {
            routes.push(json!({
                "match": [{ "path": [pattern] }],
                "handle": [set_headers(encoding, ct)]
            }));
        }
        routes.push(json!({
            "match": [{ "path": [format!("*.{suffix}")], "not": [{ "path": specific }] }],
            "handle": [set_headers(encoding, "application/octet-stream")]
        }));
    }
    routes.push(json!({
        "handle": [
            { "handler": "headers", "response": { "set": { "Cache-Control": ["no-cache"] } } },
            { "handler": "file_server", "root": dir.to_string_lossy(), "index_names": ["index.html"] }
        ]
    }));
    routes
}

fn set_headers(encoding: &str, content_type: &str) -> Value {
    json!({
        "handler": "headers",
        "response": {
            "set": { "Content-Encoding": [encoding], "Content-Type": [content_type] },
            "deferred": true
        }
    })
}

/// Загрузить конфиг в работающий Caddy (`POST /load`).
pub async fn load(admin: &str, config: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(config).map_err(|e| e.to_string())?;
    let (status, text) = if let Some(path) = admin.strip_prefix("unix/") {
        let path = path.split('|').next().unwrap_or(path);
        let stream = tokio::net::UnixStream::connect(path).await.map_err(|e| format!("{path}: {e}"))?;
        // для unix-сокета Caddy принимает Host 127.0.0.1
        send(TokioIo::new(stream), "127.0.0.1", body).await?
    } else {
        let addr = admin.trim_start_matches("tcp/");
        let stream = tokio::net::TcpStream::connect(addr).await.map_err(|e| format!("{addr}: {e}"))?;
        send(TokioIo::new(stream), addr, body).await?
    };
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("Caddy ответил {status}: {}", text.trim()))
    }
}

async fn send<S>(io: TokioIo<S>, host: &str, body: Vec<u8>) -> Result<(u16, String), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = hyper::Request::post("/load")
        .header("Host", host)
        .header("Content-Type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.map_err(|e| e.to_string())?.to_bytes();
    Ok((status, String::from_utf8_lossy(&bytes).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> HostConfig {
        HostConfig { domain: "api.example.com".into(), ..HostConfig::default() }
    }

    #[test]
    fn routes_shape() {
        let modules = vec![
            ModuleRoute { id: "wiki".into(), port: 20001, domains: vec!["wiki.example.com".into()], static_dir: None },
            ModuleRoute {
                id: "game".into(),
                port: 20002,
                domains: vec![],
                static_dir: Some("/var/lib/proto-host/modules/game/releases/3/www".into()),
            },
        ];
        let v = build(&cfg(), &modules, &[]);
        let server = &v["apps"]["http"]["servers"]["proto-host"];
        assert_eq!(server["listen"][0], ":8443");
        assert_eq!(v["apps"]["http"]["https_port"], 8443);
        let routes = server["routes"].as_array().unwrap();
        // домен модуля, адрес хоста, 404
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[0]["match"][0]["host"][0], "wiki.example.com");
        assert_eq!(routes[0]["handle"][0]["upstreams"][0]["dial"], "127.0.0.1:20001");
        assert_eq!(routes[1]["match"][0]["host"][0], "api.example.com");
        assert_eq!(routes[2]["handle"][0]["status_code"], 404);

        let host = routes[1]["handle"][0]["routes"].as_array().unwrap();
        let text = serde_json::to_string(host).unwrap();
        assert!(text.contains("\"/m/game/www/*\""));
        assert!(text.contains("\"strip_path_prefix\":\"/m/wiki\""));
        assert!(text.contains("\"X-Forwarded-Prefix\":[\"/m/wiki\"]"));
        assert!(text.contains("*.wasm.br"));
        // последний маршрут адреса хоста — сам хост
        assert_eq!(host.last().unwrap()["handle"][0]["upstreams"][0]["dial"], "127.0.0.1:5080");
        assert_eq!(v["admin"]["listen"], "unix//run/caddy/admin.sock");
    }

    #[test]
    fn site_shape() {
        let info = SiteRouteInfo {
            id: "land".into(),
            root: "/var/lib/proto-host/sites/land/releases/2".into(),
            settings: protohost_contracts::SiteSettings { spa: true, ..Default::default() },
            has_404: true,
            domains: vec!["example.com".into()],
            aliases: vec!["www.example.com".into()],
            routes: vec![("/api".into(), "api".into())],
        };
        let site = SiteRoute { info, ports: vec![("/api".into(), 20005)] };
        let v = build(&HostConfig { public_port: 443, ..cfg() }, &[], &[site]);
        let routes = v["apps"]["http"]["servers"]["proto-host"]["routes"].as_array().unwrap();
        assert_eq!(routes[0]["match"][0]["host"][0], "example.com");
        assert_eq!(routes[1]["handle"][0]["headers"]["Location"][0], "https://example.com{http.request.uri}");
        let text = serde_json::to_string(&routes[0]).unwrap();
        assert!(text.contains("\"/api/*\"") && text.contains("127.0.0.1:20005"));
        assert!(text.contains("\"/index.html\""), "SPA: запасной index.html");
        assert!(!text.contains("\"status_code\":404"), "у SPA нет своей 404");
        assert!(text.contains("Strict-Transport-Security"));
        assert!(text.contains("\"precompressed\""));
        let host = serde_json::to_string(&routes[2]).unwrap();
        assert!(host.contains("\"/s/land/*\""));
    }

    #[test]
    fn port_443() {
        let c = HostConfig { public_port: 443, ..cfg() };
        let v = build(&c, &[], &[]);
        assert_eq!(v["apps"]["http"]["servers"]["proto-host"]["listen"][0], ":443");
    }
}
