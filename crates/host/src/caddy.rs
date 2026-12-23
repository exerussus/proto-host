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
    /// `None` — модуль выключен или не выкачен: адреса отвечают 503.
    pub port: Option<u16>,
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

/// Сжатые файлы веб-сборок Unity на сайтах. Список короче, чем у модулей: сайт раздаёт и чужие `.gz` — архивы, данные,
/// которые клиент распаковывает сам, — их браузер получать распакованными не должен.
const BUILD_FILES: [(&str, &str); 4] = [
    ("wasm", "application/wasm"),
    ("js", "application/javascript"),
    ("data", "application/octet-stream"),
    ("symbols.json", "application/json"),
];
/// Имя целиком из хеша — «Name Files As Hashes» в Unity: `Build/<32 знака>.data.br`, `….loader.js`.
const HASH_NAME: &str =
    r"/[0-9a-f]{32}(\.(loader|framework|worker|symbols))?\.(js|json|wasm|data)(\.(br|gz|unityweb))?$";

/// Сайт с портами модулей для его путей.
#[derive(Debug, Clone)]
pub struct SiteRoute {
    pub info: SiteRouteInfo,
    /// (путь, порт модуля; `None` — модуль выключен или удалён)
    pub ports: Vec<(String, Option<u16>)>,
}

/// Имена файлов с хешем сборки: `main.4OKZPFFG.js`, `index-a1b2c3d4.css` (8+ символов, есть цифра).
const HASHED: &str = r"[.-][A-Za-z0-9_]{8,}\.(js|mjs|css|woff2?|ttf|otf|png|jpe?g|gif|webp|avif|svg|wasm|map)$";
/// Не хеш: слово, слово с номером (`hero-background2.webp`), число, дата или размер (`photo-20240115_093000.jpg`, `banner-1920x1080.webp`).
const NOT_HASHED: &str =
    r"[.-]([A-Za-z_]+[0-9]*|[0-9]+([xT_][0-9]+)*)\.(js|mjs|css|woff2?|ttf|otf|png|jpe?g|gif|webp|avif|svg|wasm|map)$";

pub fn build(c: &HostConfig, modules: &[ModuleRoute], sites: &[SiteRoute]) -> Value {
    let mut top = Vec::new();

    // свои домены модулей: весь запрос модулю как есть
    for m in modules.iter().filter(|m| !m.domains.is_empty()) {
        top.push(json!({
            "match": [{ "host": m.domains }],
            "handle": [module(m.port, None)],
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

    // адрес хоста: /m/<id>/www/ — статика, /m/<id>/… — модуль без префикса, /s/<id>/ — перенаправление на домен
    // сайта, остальное — сам хост
    let mut host = Vec::new();
    for site in sites {
        // сам сайт здесь не раздаётся: на одном адресе сайты и модули видели бы cookie и хранилище друг друга
        let prefix = format!("/s/{}", site.info.id);
        let answer = match site.info.domains.first() {
            Some(d) => json!({
                "handler": "static_response",
                "status_code": 308,
                "headers": { "Location": [format!("{}{{http.request.uri}}", c.domain_url(d).trim_end_matches('/'))] }
            }),
            None => json!({
                "handler": "static_response",
                "status_code": 404,
                "headers": { "Content-Type": ["text/plain; charset=utf-8"] },
                "body": "у сайта нет домена"
            }),
        };
        host.push(json!({
            "match": [{ "path": [prefix, format!("{prefix}/*")] }],
            "handle": [{ "handler": "rewrite", "strip_path_prefix": prefix }, answer],
            "terminal": true
        }));
    }
    for m in modules {
        let prefix = format!("/m/{}", m.id);
        if let (Some(dir), true) = (&m.static_dir, m.port.is_some()) {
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
                module(m.port, Some(&prefix))
            ],
            "terminal": true
        }));
    }
    host.push(json!({ "handle": [proxy(c.listen_port, None)] }));
    // первым: домен хоста, даже если его раньше отдали модулю или сайту, ведёт к хосту и /admin
    top.insert(
        0,
        json!({
            "match": [{ "host": [c.domain] }],
            "handle": [{ "handler": "subroute", "routes": host }],
            "terminal": true
        }),
    );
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

/// Значение из настроек сайта — обычным текстом: Caddy раскрывает `{file.…}`, `{env.…}` и другие подстановки, и
/// сайт читал бы файлы сервера. Проверка есть и при публикации, но откат возвращает и старые релизы.
fn literal(value: &str) -> Option<String> {
    (!protohost_contracts::has_placeholder(value)).then(|| value.replace('{', "\\{"))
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
    if let Some(csp) = literal(&s.csp).filter(|v| !v.is_empty()) {
        headers.insert("Content-Security-Policy".into(), json!([csp]));
    }
    let mut own_cache = false;
    for (k, v) in &s.headers {
        let Some(v) = literal(v) else { continue };
        own_cache |= k.eq_ignore_ascii_case("cache-control");
        headers.retain(|x, _| !x.eq_ignore_ascii_case(k));
        headers.insert(k.clone(), json!([v]));
    }
    if !headers.is_empty() {
        routes.push(json!({ "handle": [{ "handler": "headers", "response": { "set": headers } }] }));
    }

    // более точный путь раньше: /api/pay, потом /api
    let mut ports: Vec<_> = site.ports.iter().collect();
    ports.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    for (path, port) in ports {
        routes.push(json!({
            "match": [{ "path": [path, format!("{path}/*")] }],
            "handle": [module(*port, None)],
            "terminal": true
        }));
    }
    let plain_path = |p: &String| !p.contains(['{', '}']);
    for r in s.redirects.iter().filter(|r| plain_path(&r.from)) {
        let Some(to) = literal(&r.to) else { continue };
        routes.push(json!({
            "match": [{ "path": [r.from] }],
            "handle": [{ "handler": "static_response", "status_code": r.status, "headers": { "Location": [to] } }],
            "terminal": true
        }));
    }

    // кэш: по умолчанию переспрашивать (ETag → 304); неизменяемое — на год
    if !own_cache {
        routes.push(
            json!({ "handle": [{ "handler": "headers", "response": { "set": { "Cache-Control": ["no-cache"] } } }] }),
        );
    }
    // «на год» — только если файл есть: иначе под именем скрипта закэшировалась бы запасная страница
    let exists = json!({ "root": root, "try_files": ["{http.request.uri.path}"] });
    let immutable = json!({ "handler": "headers", "response": { "set": { "Cache-Control": ["public, max-age=31536000, immutable"] } } });
    routes.push(json!({
        "match": [{ "path_regexp": { "pattern": HASHED }, "not": [{ "path_regexp": { "pattern": NOT_HASHED } }], "file": exists.clone() }],
        "handle": [immutable.clone()]
    }));
    routes.push(json!({
        "match": [{ "path_regexp": { "pattern": HASH_NAME }, "file": exists.clone() }],
        "handle": [immutable.clone()]
    }));
    let mut patterns = vec!["/_app/immutable/*".to_string()];
    patterns.extend(s.immutable.iter().filter(|p| plain_path(p)).cloned());
    routes.push(json!({ "match": [{ "path": patterns, "file": exists.clone() }], "handle": [immutable] }));

    // уже сжатое при сборке: браузер должен знать, чем распаковать и что внутри
    for (suffix, encoding) in [("br", "br"), ("gz", "gzip")] {
        for (ext, content_type) in BUILD_FILES {
            routes.push(json!({
                "match": [{ "path": [format!("*.{ext}.{suffix}")], "file": exists.clone() }],
                "handle": [set_headers(encoding, content_type)]
            }));
        }
    }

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

fn module(port: Option<u16>, prefix: Option<&str>) -> Value {
    match port {
        Some(port) => proxy(port, prefix),
        None => json!({
            "handler": "static_response",
            "status_code": 503,
            "headers": {
                "Content-Type": ["application/json; charset=utf-8"],
                "Cache-Control": ["no-store"],
                "Access-Control-Allow-Origin": ["*"]
            },
            "body": "{\"error\":\"модуль выключен\"}"
        }),
    }
}

fn proxy(port: u16, prefix: Option<&str>) -> Value {
    // свой X-Forwarded-Prefix клиент прислать не может
    let request = match prefix {
        Some(prefix) => json!({ "set": { "X-Forwarded-Prefix": [prefix] } }),
        None => json!({ "delete": ["X-Forwarded-Prefix"] }),
    };
    json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": format!("127.0.0.1:{port}") }],
        "headers": { "request": request },
        // смена маршрутов (публикация любого сайта) не рвёт открытые WebSocket
        "stream_close_delay": "24h"
    })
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

/// Почему конфиг не загрузился.
pub struct LoadError {
    pub message: String,
    /// Caddy ответил отказом (сам конфиг негоден), а не был недоступен.
    pub rejected: bool,
}

impl From<String> for LoadError {
    fn from(message: String) -> Self {
        LoadError { message, rejected: false }
    }
}

const LOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Загрузить конфиг в работающий Caddy (`POST /load`).
pub async fn load(admin: &str, config: &Value) -> Result<(), LoadError> {
    match tokio::time::timeout(LOAD_TIMEOUT, post_load(admin, config)).await {
        Ok(r) => r,
        Err(_) => Err(format!("Caddy не ответил за {} с", LOAD_TIMEOUT.as_secs()).into()),
    }
}

async fn post_load(admin: &str, config: &Value) -> Result<(), LoadError> {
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
        Err(LoadError { message: format!("Caddy ответил {status}: {}", text.trim()), rejected: status == 400 })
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
            ModuleRoute {
                id: "wiki".into(),
                port: Some(20001),
                domains: vec!["wiki.example.com".into()],
                static_dir: None,
            },
            ModuleRoute {
                id: "game".into(),
                port: Some(20002),
                domains: vec![],
                static_dir: Some("/var/lib/proto-host/modules/game/releases/3/www".into()),
            },
        ];
        let v = build(&cfg(), &modules, &[]);
        let server = &v["apps"]["http"]["servers"]["proto-host"];
        assert_eq!(server["listen"][0], ":8443");
        assert_eq!(v["apps"]["http"]["https_port"], 8443);
        let routes = server["routes"].as_array().unwrap();
        // адрес хоста, домен модуля, 404
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[1]["match"][0]["host"][0], "wiki.example.com");
        assert_eq!(routes[1]["handle"][0]["upstreams"][0]["dial"], "127.0.0.1:20001");
        assert_eq!(routes[0]["match"][0]["host"][0], "api.example.com");
        assert_eq!(routes[2]["handle"][0]["status_code"], 404);

        let host = routes[0]["handle"][0]["routes"].as_array().unwrap();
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
        let site = SiteRoute { info, ports: vec![("/api".into(), Some(20005)), ("/api/pay".into(), None)] };
        let v = build(&HostConfig { public_port: 443, ..cfg() }, &[], &[site]);
        let routes = v["apps"]["http"]["servers"]["proto-host"]["routes"].as_array().unwrap();
        assert_eq!(routes[1]["match"][0]["host"][0], "example.com");
        assert_eq!(routes[2]["handle"][0]["headers"]["Location"][0], "https://example.com{http.request.uri}");
        let text = serde_json::to_string(&routes[1]).unwrap();
        assert!(text.find("\"/api/pay/*\"").unwrap() < text.find("\"/api/*\"").unwrap(), "точный путь раньше");
        assert!(text.contains("\"status_code\":503"), "выключенный модуль — 503");
        assert!(text.contains("\"/api/*\"") && text.contains("127.0.0.1:20005"));
        assert!(text.contains("\"/index.html\""), "SPA: запасной index.html");
        assert!(!text.contains("\"status_code\":404"), "у SPA нет своей 404");
        assert!(text.contains("Strict-Transport-Security"));
        assert!(text.contains("\"precompressed\""));
        let host = serde_json::to_string(&routes[0]).unwrap();
        assert!(host.contains("\"/s/land/*\"") && host.contains("https://example.com{http.request.uri}"));
        assert!(!host.contains("releases/2"), "с адреса хоста файлы сайта не раздаются");
    }

    fn site_with(settings: protohost_contracts::SiteSettings) -> SiteRoute {
        let info = SiteRouteInfo {
            id: "x".into(),
            root: "/r".into(),
            settings,
            has_404: false,
            domains: vec!["x.example.com".into()],
            aliases: vec![],
            routes: vec![],
        };
        SiteRoute { info, ports: vec![] }
    }

    #[test]
    fn site_settings_are_plain_text() {
        let json = r#"{"group":"csp"}"#;
        let s = protohost_contracts::SiteSettings {
            csp: "{file./k1}".into(),
            headers: [
                ("X-A".into(), "a {file./k2}".into()),
                ("X-B".into(), "\\{env.K3}".into()),
                ("Report-To".into(), json.into()),
                ("x-frame-options".into(), "DENY".into()),
                ("Service-Worker-Allowed".into(), "/".into()),
            ]
            .into(),
            redirects: vec![
                protohost_contracts::SiteRedirect { from: "/a".into(), to: "/{env.K4}".into(), status: 308 },
                protohost_contracts::SiteRedirect { from: "/{env.K5}".into(), to: "/b".into(), status: 308 },
            ],
            immutable: vec!["/{file./k6}".into()],
            ..Default::default()
        };
        let own = site_routes(&cfg(), &site_with(s));
        let text = serde_json::to_string(&own).unwrap();
        for k in ["k1", "k2", "K3", "K4", "K5", "k6"] {
            assert!(!text.contains(k), "{k}: {text}");
        }
        let set = &own[1]["handle"][0]["response"]["set"];
        assert_eq!(set["Report-To"][0], r#"\{"group":"csp"}"#);
        assert_eq!(set["x-frame-options"][0], "DENY");
        assert!(set.get("X-Frame-Options").is_none(), "заголовок не двоится из-за регистра");
        assert_eq!(set["Service-Worker-Allowed"][0], "/");
    }

    #[test]
    fn site_serves_compressed_builds() {
        let own = site_routes(&cfg(), &site_with(Default::default()));
        let set = |path: &str| {
            own.iter().find(|r| r["match"][0]["path"][0] == path).map(|r| {
                assert!(r["match"][0]["file"].is_object(), "{path}: только для существующего файла");
                r["handle"][0]["response"]["set"].clone()
            })
        };
        let wasm = set("*.wasm.br").unwrap();
        assert_eq!(
            (&wasm["Content-Encoding"][0], &wasm["Content-Type"][0]),
            (&json!("br"), &json!("application/wasm"))
        );
        assert_eq!(set("*.data.gz").unwrap()["Content-Encoding"][0], "gzip");
        for other in ["*.gz", "*.br", "*.json.gz", "*.txt.gz"] {
            assert!(set(other).is_none(), "{other}: файл отдаётся как есть");
        }
    }

    #[test]
    fn disabled_module_answers_503() {
        let off = ModuleRoute {
            id: "game".into(),
            port: None,
            domains: vec!["g.example.com".into()],
            static_dir: Some("/w".into()),
        };
        let v = build(&cfg(), &[off], &[]);
        let routes = v["apps"]["http"]["servers"]["proto-host"]["routes"].as_array().unwrap();
        assert_eq!(routes[1]["handle"][0]["status_code"], 503);
        let host = serde_json::to_string(&routes[0]).unwrap();
        assert!(host.contains("\"/m/game/*\"") && !host.contains("/m/game/www"));
    }

    #[test]
    fn port_443() {
        let c = HostConfig { public_port: 443, ..cfg() };
        let v = build(&c, &[], &[]);
        assert_eq!(v["apps"]["http"]["servers"]["proto-host"]["listen"][0], ":443");
    }
}
