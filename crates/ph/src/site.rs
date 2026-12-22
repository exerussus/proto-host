//! `ph site …` — сайты: публикация, релизы, домены, пути к модулям, ключи публикации.

use crate::api::{typed, Api};
use crate::commands::{only_flags, take_option, Global};
use crate::error::{PhError, Result};
use crate::http::Body;
use crate::{fail, print};
use protohost_contracts::{is_valid_id, PlanAnswer, PublishFile, PublishPlan, SiteRoute, SiteStatus, ID_RULE};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
Сайты (статика без своего процесса, раздаёт Caddy)
  ph site list                              все сайты
  ph site status <id>                       релизы, адреса, домены, пути к модулям
  ph site publish <id> <папка> [--add]      опубликовать (новый сайт создаётся); --add — только добавить и заменить
  ph site publish <id> <папка> --key <ключ> --url <адрес хоста>   по ключу сайта, без доступа к серверу
  ph site rollback <id> [релиз]             вернуть прошлый (или указанный) релиз
  ph site domain <id> [<домен> | --remove <домен>]   свой домен сайта (первый — основной)
  ph site alias <id> [<домен> | --remove <домен>]    домен, который перенаправляется на основной (www)
  ph site route <id> [<путь> <модуль> | <путь> --remove]   путь на домене сайта → модуль: /api → api
  ph site key <id> [new <имя> | revoke <имя>]        ключи публикации (ключ показывается один раз)
  ph site download <id> [файл.zip]          текущий релиз одним архивом
  ph site remove <id>                       удалить сайт (в корзину на сервере)
В корне папки можно положить proto-site.json: { \"spa\": true, \"csp\": \"…\", \"headers\": {…}, \"redirects\": [{ \"from\": \"/a\", \"to\": \"/b\" }] }
";

pub fn run(g: &Global, api: &dyn Fn() -> Result<Api>, mut args: Vec<String>) -> Result<()> {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let sub = args.remove(0);
    only_flags(
        &args,
        match sub.as_str() {
            "publish" => &["--add", "--key=", "--url="],
            "domain" | "alias" | "route" => &["--remove"],
            _ => &[],
        },
    )?;
    // публикация по ключу сайта — без профиля сервера
    if sub == "publish" {
        match (take_option(&mut args, "--key")?, take_option(&mut args, "--url")?) {
            (Some(key), Some(url)) => return publish(g, &Api::https(&url, &key)?, args, true),
            (None, None) => {}
            (Some(_), None) => fail!("с --key нужен --url <адрес хоста>"),
            (None, Some(_)) => fail!("--url — только вместе с --key; сервер выбирается через -s <имя>"),
        }
    }
    let api = &api()?;
    match sub.as_str() {
        "list" => {
            let v = api.get("/admin/sites")?;
            if g.json {
                print::json(&v);
                return Ok(());
            }
            let list: Vec<SiteStatus> = typed(&v)?;
            if list.is_empty() {
                println!("сайтов нет — ph site publish <id> <папка>");
            }
            for s in &list {
                println!("{:<16} релиз {:<3} {}", s.id, s.release, address(s));
            }
            Ok(())
        }
        "status" => {
            need(&args, 1, "ph site status <id>")?;
            let v = api.get(&format!("/admin/sites/{}", id(&args[0])?))?;
            out(g, &v)
        }
        "publish" => publish(g, api, args, false),
        "rollback" => {
            need(&args, 1, "ph site rollback <id> [релиз]")?;
            let id = id(&args[0])?;
            let q = match args.get(1) {
                Some(n) => format!("?to={}", n.parse::<i64>().map_err(|_| PhError::new("релиз — число"))?),
                None => String::new(),
            };
            let v = api.value("POST", &format!("/admin/sites/{id}/rollback{q}"), Body::Empty)?;
            out(g, &v)
        }
        "domain" | "alias" => domains(g, api, &sub, args),
        "route" => routes(g, api, args),
        "key" => keys(g, api, args),
        "download" => {
            need(&args, 1, "ph site download <id> [файл.zip]")?;
            let id = id(&args[0])?;
            let base = format!("{id}-site-{}", print::stamp_utc());
            let (file, size) = api.download_named(&format!("/admin/sites/{id}/download"), args.get(1), &base)?;
            let full = std::fs::canonicalize(&file).unwrap_or(file);
            if g.json {
                print::json(&json!({ "file": full.display().to_string(), "bytes": size }));
            } else {
                println!("сохранено: {}", full.display());
            }
            Ok(())
        }
        "remove" => {
            need(&args, 1, "ph site remove <id>")?;
            let id = id(&args[0])?;
            if !g.yes {
                eprint!("Удалить сайт {id}? Он уйдёт в корзину на сервере. Введите id ещё раз: ");
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                if line.trim() != id {
                    fail!("отменено");
                }
            }
            api.value("DELETE", &format!("/admin/sites/{id}"), Body::Empty)?;
            if g.json {
                print::json(&json!({ "ok": true, "id": id }));
            } else {
                println!("удалён");
            }
            Ok(())
        }
        _ => {
            if !g.json {
                print!("{HELP}");
            }
            Err(PhError::usage(format!("нет команды «site {sub}»")))
        }
    }
}

fn publish(g: &Global, api: &Api, mut args: Vec<String>, by_key: bool) -> Result<()> {
    let add = take_flag(&mut args, "--add");
    need(&args, 2, "ph site publish <id> <папка> [--add]")?;
    let id = id(&args[0])?;
    let dir = PathBuf::from(&args[1]);
    if !dir.is_dir() {
        fail!("нет папки «{}»", dir.display());
    }
    let base = if by_key { format!("/_sites/{id}") } else { format!("/admin/sites/{id}") };

    let files = scan(&dir)?;
    if files.is_empty() {
        fail!("папка «{}» пуста", dir.display());
    }
    let total: u64 = files.iter().map(|(f, _)| f.size).sum();
    let plan = PublishPlan {
        mode: if add { "add" } else { "replace" }.into(),
        files: files.iter().map(|(f, _)| f.clone()).collect(),
    };
    let answer: PlanAnswer = typed(&api.value("POST", &format!("{base}/plan"), Body::json(&plan))?)?;

    let mut sent_bytes = 0u64;
    if !answer.missing.is_empty() {
        let zip = std::env::temp_dir().join(format!("ph-site-{}-{}.zip", std::process::id(), answer.upload));
        let packed = (|| -> std::io::Result<u64> {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zip)?);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .compression_level(Some(1))
                .large_file(true);
            let mut done = std::collections::BTreeSet::new();
            let mut bytes = 0;
            for (f, path) in &files {
                if answer.missing.contains(&f.sha256) && done.insert(f.sha256.clone()) {
                    w.start_file(f.sha256.as_str(), opts).map_err(std::io::Error::other)?;
                    bytes += std::io::copy(&mut std::fs::File::open(path)?, &mut w)?;
                }
            }
            w.finish().map_err(std::io::Error::other)?;
            Ok(bytes)
        })();
        let result = packed.map_err(|e| PhError::new(format!("упаковка: {e}"))).and_then(|bytes| {
            sent_bytes = bytes;
            let body = Body::File { path: zip.clone(), content_type: "application/zip" };
            api.value("POST", &format!("{base}/upload/{}", answer.upload), body)
        });
        let _ = std::fs::remove_file(&zip);
        result?;
    }
    let v = api.value("POST", &format!("{base}/commit/{}", answer.upload), Body::Empty)?;
    if g.json {
        print::json(
            &json!({ "site": v, "files": files.len(), "bytes": total, "sentFiles": answer.missing.len(), "sentBytes": sent_bytes }),
        );
        return Ok(());
    }
    let s: SiteStatus = typed(&v)?;
    println!(
        "релиз {}: файлов {} ({:.1} МБ), отправлено {} ({:.1} МБ)",
        s.release,
        files.len(),
        total as f64 / 1048576.0,
        answer.missing.len(),
        sent_bytes as f64 / 1048576.0
    );
    if s.domain_urls.is_empty() {
        println!("  {}", address(&s));
    }
    for u in &s.domain_urls {
        println!("  {u}");
    }
    Ok(())
}

/// Где открывается сайт; без домена — что сделать.
fn address(s: &SiteStatus) -> String {
    match s.domain_urls.first() {
        Some(u) => u.clone(),
        None => format!("нет домена: ph site domain {} <домен>", s.id),
    }
}

/// Файлы папки: путь через `/`, SHA-256, размер. Служебное (.git, мусор ОС) пропускается.
fn scan(dir: &Path) -> Result<Vec<(PublishFile, PathBuf)>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | ".svn" | ".DS_Store" | "Thumbs.db" | "desktop.ini") {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                let path = entry.path();
                let rel = path.strip_prefix(dir).map_err(|e| PhError::new(e.to_string()))?;
                let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                let (sha256, size) = hash_file(&path)?;
                out.push((PublishFile { path: rel, sha256, size }, path));
            } else {
                eprintln!("пропущено (ссылка или не файл): {}", entry.path().display());
            }
        }
    }
    out.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    Ok(out)
}

fn hash_file(path: &Path) -> Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += n as u64;
    }
    Ok((h.finalize().iter().map(|b| format!("{b:02x}")).collect(), size))
}

fn domains(g: &Global, api: &Api, which: &str, args: Vec<String>) -> Result<()> {
    need(&args, 1, &format!("ph site {which} <id> [<домен> | --remove <домен>]"))?;
    let id = id(&args[0])?;
    let s: SiteStatus = typed(&api.get(&format!("/admin/sites/{id}"))?)?;
    let (mut domains, mut aliases) = (s.domains.clone(), s.aliases.clone());
    let list = if which == "domain" { &mut domains } else { &mut aliases };
    if args.len() == 1 {
        if g.json {
            print::json(&json!({ "domains": s.domains, "aliases": s.aliases, "domainUrls": s.domain_urls }));
        } else if list.is_empty() {
            println!(
                "{}",
                if which == "domain" {
                    "своих доменов нет"
                } else {
                    "перенаправлений нет"
                }
            );
        } else {
            println!("{}", list.join("\n"));
        }
        return Ok(());
    }
    let remove = args[1] == "--remove";
    need(&args, if remove { 3 } else { 2 }, &format!("ph site {which} <id> [<домен> | --remove <домен>]"))?;
    let d = (if remove { &args[2] } else { &args[1] }).trim().to_lowercase();
    if remove {
        let before = list.len();
        list.retain(|x| *x != d);
        if list.len() == before {
            fail!("у сайта {id} нет {d}");
        }
    } else if !list.contains(&d) {
        list.push(d);
    }
    let v = api.value(
        "PUT",
        &format!("/admin/sites/{id}/domains"),
        Body::json(&json!({ "domains": domains, "aliases": aliases })),
    )?;
    out(g, &v)?;
    if !remove && !g.json {
        println!(
            "сертификат выпускается автоматически за несколько секунд; A-запись домена должна указывать на сервер"
        );
    }
    Ok(())
}

fn routes(g: &Global, api: &Api, args: Vec<String>) -> Result<()> {
    need(&args, 1, "ph site route <id> [<путь> <модуль> | <путь> --remove]")?;
    let id = id(&args[0])?;
    let s: SiteStatus = typed(&api.get(&format!("/admin/sites/{id}"))?)?;
    let mut routes = s.routes.clone();
    if args.len() == 1 {
        if g.json {
            print::json(&json!(routes));
        } else if routes.is_empty() {
            println!("путей к модулям нет");
        } else {
            for r in &routes {
                println!("{:<20} → {}", r.path, r.module);
            }
        }
        return Ok(());
    }
    need(&args, 3, "ph site route <id> <путь> <модуль> | ph site route <id> <путь> --remove")?;
    let path = args[1].trim_end_matches('/').to_string();
    if args[2] == "--remove" {
        let before = routes.len();
        routes.retain(|r| r.path != path);
        if routes.len() == before {
            fail!("у сайта {id} нет пути {path}");
        }
    } else {
        routes.retain(|r| r.path != path);
        routes.push(SiteRoute { path, module: args[2].clone() });
    }
    let v = api.value("PUT", &format!("/admin/sites/{id}/routes"), Body::json(&routes))?;
    out(g, &v)
}

fn keys(g: &Global, api: &Api, args: Vec<String>) -> Result<()> {
    need(&args, 1, "ph site key <id> [new <имя> | revoke <имя>]")?;
    let id = id(&args[0])?;
    match args.get(1).map(String::as_str) {
        None => {
            let s: SiteStatus = typed(&api.get(&format!("/admin/sites/{id}"))?)?;
            if g.json {
                print::json(&json!(s.keys));
            } else if s.keys.is_empty() {
                println!("ключей публикации нет");
            } else {
                println!("{}", s.keys.join("\n"));
            }
            Ok(())
        }
        Some("new") => {
            need(&args, 3, "ph site key <id> new <имя>")?;
            let v = api.value("POST", &format!("/admin/sites/{id}/keys"), Body::json(&json!({ "name": args[2] })))?;
            if g.json {
                print::json(&v);
            } else {
                println!("ключ «{}» (показывается один раз):", args[2]);
                println!("  {}", v.get("key").and_then(Value::as_str).unwrap_or("?"));
            }
            Ok(())
        }
        Some("revoke") => {
            need(&args, 3, "ph site key <id> revoke <имя>")?;
            api.value("DELETE", &format!("/admin/sites/{id}/keys/{}", args[2]), Body::Empty)?;
            if g.json {
                print::json(&json!({ "ok": true }));
            } else {
                println!("ключ «{}» отозван", args[2]);
            }
            Ok(())
        }
        Some(other) => Err(PhError::usage(format!("ph site key <id> [new <имя> | revoke <имя>] — нет «{other}»"))),
    }
}

fn out(g: &Global, v: &Value) -> Result<()> {
    if g.json {
        print::json(v);
        return Ok(());
    }
    let s: SiteStatus = typed(v)?;
    println!("{:<16} релиз {}   {}", s.id, s.release, address(&s));
    for u in s.domain_urls.iter().skip(1) {
        println!("{:<16} {u}", "");
    }
    for a in &s.aliases {
        println!("{:<16} {a} → {}", "", s.domains.first().map(String::as_str).unwrap_or("?"));
    }
    for r in &s.routes {
        println!("{:<16} {} → модуль {}", "", r.path, r.module);
    }
    if let Some(r) = s.releases.first() {
        println!(
            "{:<16} последний: {} файлов, {:.1} МБ, {} ({})",
            "",
            r.files,
            r.bytes as f64 / 1048576.0,
            r.published_at,
            r.by
        );
    }
    Ok(())
}

fn id(raw: &str) -> Result<String> {
    if !is_valid_id(raw) {
        fail!("{ID_RULE}");
    }
    Ok(raw.to_string())
}

fn need(args: &[String], n: usize, usage: &str) -> Result<()> {
    if args.len() < n {
        return Err(PhError::usage(usage));
    }
    Ok(())
}

fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}
