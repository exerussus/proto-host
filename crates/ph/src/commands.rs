use crate::api::{typed, Api};
use crate::config::{PhConfig, Profile};
use crate::error::{PhError, Result};
use crate::http::Body;
use crate::target::HttpTarget;
use crate::{fail, pack, print, protect};
use protohost_contracts::{
    is_valid_id, normalize_domain, HostStatus, ModuleStatus, DOMAIN_RULE, ID_RULE, MANIFEST_FILE,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
ph — управление proto-host.

Серверы
  ph login <адрес> <ключ> [--name <имя>]       сервер по HTTPS и админ-ключу: ph login https://api.example.com:8443 PHK-…
  ph connect <имя> <ssh-цель> [--url <адрес>]  сервер через ssh (хост 1.0+): ph connect s2 root@203.0.113.5
  ph profiles                                  список серверов, * — текущий
  ph use <имя>                                 сделать сервер текущим
  ph forget <имя>                              забыть сервер

Модули
  ph status                      хост и все модули
  ph deploy <id> <папка|zip>     выкатить модуль (новый — сразу включается)
  ph on|off|restart <id>         включить, выключить, перезапустить
  ph rollback <id>               вернуть прошлый выпуск
  ph logs <id> [строк]           последние строки лога (по умолчанию 200)
  ph secret <id>                 имена секретов модуля
  ph secret <id> ИМЯ=значение…   задать секреты (ИМЯ= — удалить); модуль перезапустится
  ph domain <id>                 свои домены модуля
  ph domain <id> <домен>         отдать модулю свой домен (нужна A-запись на сервер)
  ph domain <id> --remove <домен>  снять домен
  ph backup <id> [файл.zip]      скачать данные модуля (снимок согласован: модуль на миг замирает)
  ph backups <id>                ночные бэкапы на сервере
  ph restore <id> <файл.zip>     заменить данные модуля бэкапом (прежние — в корзину на сервере)
  ph restore <id> --from <имя>   то же из ночного бэкапа на сервере
  ph remove <id>                 удалить модуль (папка уходит в корзину на сервере)
  ph self-update <папка|zip>     обновить сам хост (сборка linux-x64)

Сайты — ph site help
Серверы (ssh-доступ, подготовка, кнопки, канал для агентов) — ph server help

Для любой команды
  -s <имя>, --server <имя>       выполнить на другом сервере, не меняя текущий
  --json                         ответ как JSON (для программ и агентов)
  --yes                          не спрашивать подтверждение
";

/// Флаги, общие для всех команд.
#[derive(Debug, Default)]
pub struct Global {
    pub server: Option<String>,
    pub json: bool,
    pub yes: bool,
}

/// Вынимает общие флаги из любого места строки.
pub fn split_globals(args: Vec<String>) -> Result<(Global, Vec<String>)> {
    let mut g = Global::default();
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => g.json = true,
            "--yes" | "-y" => g.yes = true,
            "-s" | "--server" => match it.next() {
                Some(v) => g.server = Some(v),
                None => return Err(PhError::usage(format!("{a} <имя сервера>"))),
            },
            _ if a.starts_with("--server=") => g.server = Some(a["--server=".len()..].to_string()),
            _ => rest.push(a),
        }
    }
    Ok((g, rest))
}

/// Вынимает `--имя значение`.
fn take_option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        return Err(PhError::usage(format!("{name} <значение>")));
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Ok(Some(value))
}

pub fn run(g: Global, mut args: Vec<String>) -> Result<()> {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let command = args.remove(0);
    match command.as_str() {
        "version" | "--version" | "-V" => {
            println!("ph {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "login" => login(&g, args),
        "connect" => connect(&g, args),
        "profiles" => profiles(&g),
        "use" => use_profile(&g, &args),
        "forget" => forget(&g, &args),
        "server" | "servers" => {
            let args = if command == "servers" && args.is_empty() { vec!["list".to_string()] } else { args };
            crate::server::run(&g, args)
        }
        "agent" => crate::server::agent(args),
        "site" | "sites" => {
            let config = PhConfig::load()?;
            let api = match config.pick(g.server.as_deref()) {
                Ok((_, profile)) => Some(Api::for_profile(&profile)?),
                Err(_) => local_api(&g, &config),
            };
            let args = if command == "sites" && args.is_empty() { vec!["list".to_string()] } else { args };
            crate::site::run(&g, api.as_ref(), args)
        }
        _ => {
            let config = PhConfig::load()?;
            let api = match config.pick(g.server.as_deref()) {
                Ok((_, profile)) => Api::for_profile(&profile)?,
                Err(e) => local_api(&g, &config).ok_or(e)?,
            };
            module_command(&g, &api, &command, args)
        }
    }
}

fn module_command(g: &Global, api: &Api, command: &str, args: Vec<String>) -> Result<()> {
    match command {
        "status" => {
            let v = api.get("/admin/status")?;
            if g.json {
                print::json(&v);
            } else {
                print::status(&typed::<HostStatus>(&v)?);
            }
            Ok(())
        }
        "deploy" => {
            need(&args, 2, "ph deploy <id> <папка|zip>")?;
            let id = id(&args[0])?;
            let packed = pack::pack(Path::new(&args[1]), &[MANIFEST_FILE])?;
            let size = std::fs::metadata(&packed.path)?.len();
            if !g.json {
                println!("выкатываю {id}: {:.1} МБ…", size as f64 / 1024.0 / 1024.0);
            }
            let body = Body::File { path: packed.path.clone(), content_type: "application/zip" };
            let v = api.value("POST", &format!("/admin/modules/{id}/deploy"), body)?;
            module_out(g, &v)
        }
        "on" | "off" | "restart" | "rollback" => {
            need(&args, 1, &format!("ph {command} <id>"))?;
            let id = id(&args[0])?;
            let v = api.value("POST", &format!("/admin/modules/{id}/{command}"), Body::Empty)?;
            module_out(g, &v)
        }
        "logs" => {
            need(&args, 1, "ph logs <id> [строк]")?;
            let id = id(&args[0])?;
            let lines = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(200);
            let text = api.text(&format!("/admin/modules/{id}/logs?lines={lines}"))?;
            if g.json {
                print::json(&json!({ "id": id, "log": text }));
            } else {
                println!("{}", text.trim_end());
            }
            Ok(())
        }
        "secret" => {
            need(&args, 1, "ph secret <id> [ИМЯ=значение…]")?;
            secrets(g, api, &args)
        }
        "domain" => {
            need(&args, 1, "ph domain <id> [<домен> | --remove <домен>]")?;
            domain(g, api, &args)
        }
        "backup" => {
            need(&args, 1, "ph backup <id> [файл.zip]")?;
            let id = id(&args[0])?;
            let file = match args.get(1) {
                Some(f) => PathBuf::from(f),
                None => PathBuf::from(format!("{id}-{}.zip", print::stamp_utc())),
            };
            let size = api.download(&format!("/admin/modules/{id}/backup"), &file)?;
            let full = std::fs::canonicalize(&file).unwrap_or(file);
            if g.json {
                print::json(&json!({ "file": full.display().to_string(), "bytes": size }));
            } else {
                println!("сохранено: {}", full.display());
            }
            Ok(())
        }
        "backups" => {
            need(&args, 1, "ph backups <id>")?;
            let id = id(&args[0])?;
            let v = api.get(&format!("/admin/modules/{id}/backups"))?;
            if g.json {
                print::json(&v);
            } else {
                let list = v.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("ночных бэкапов нет");
                }
                for b in list {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("?");
                    let bytes = b.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                    println!("{name}   {:.1} МБ", bytes as f64 / 1024.0 / 1024.0);
                }
            }
            Ok(())
        }
        "restore" => {
            let mut args = args;
            let from = take_option(&mut args, "--from")?;
            need(
                &args,
                if from.is_some() { 1 } else { 2 },
                "ph restore <id> <файл.zip> | ph restore <id> --from <имя>",
            )?;
            let id = id(&args[0])?;
            if !g.yes && !g.json {
                print!("Данные модуля {id} будут заменены (прежние уйдут в корзину на сервере). Введите id ещё раз: ");
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                if line.trim() != id {
                    fail!("отменено");
                }
            }
            let v = match from {
                Some(name) => api.value("POST", &format!("/admin/modules/{id}/restore?from={name}"), Body::Empty)?,
                None => {
                    let path = PathBuf::from(&args[1]);
                    if !path.is_file() {
                        fail!("нет файла «{}»", path.display());
                    }
                    api.value(
                        "POST",
                        &format!("/admin/modules/{id}/restore"),
                        Body::File { path, content_type: "application/zip" },
                    )?
                }
            };
            module_out(g, &v)
        }
        "remove" => {
            need(&args, 1, "ph remove <id>")?;
            let id = id(&args[0])?;
            if !g.yes {
                print!("Удалить модуль {id}? Данные останутся в корзине на сервере. Введите id ещё раз: ");
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                if line.trim() != id {
                    fail!("отменено");
                }
            }
            api.value("DELETE", &format!("/admin/modules/{id}"), Body::Empty)?;
            if g.json {
                print::json(&json!({ "ok": true, "id": id }));
            } else {
                println!("удалён");
            }
            Ok(())
        }
        "self-update" => {
            need(&args, 1, "ph self-update <папка|zip>")?;
            let packed = pack::pack(Path::new(&args[0]), &["protohost", "ProtoHost"])?;
            let size = std::fs::metadata(&packed.path)?.len();
            if !g.json {
                println!("отправляю сборку хоста: {:.1} МБ…", size as f64 / 1024.0 / 1024.0);
            }
            let body = Body::File { path: packed.path.clone(), content_type: "application/zip" };
            let v = api.value("POST", "/admin/self-update", body)?;
            if g.json {
                print::json(&v);
            } else {
                let release = v.get("release").and_then(Value::as_str).unwrap_or("?");
                println!("принято ({release}), хост перезапускается. Проверка через пару секунд: ph status");
            }
            Ok(())
        }
        _ => {
            print!("{HELP}");
            Err(PhError::usage(format!("нет команды «{command}»")))
        }
    }
}

/// На сервере без настроенных профилей — прямо в хост этой машины.
#[cfg(unix)]
fn local_api(g: &Global, config: &PhConfig) -> Option<Api> {
    if g.server.is_some() || !config.current.is_empty() {
        return None;
    }
    crate::transport::local_socket().map(Api::local)
}

#[cfg(not(unix))]
fn local_api(_g: &Global, _config: &PhConfig) -> Option<Api> {
    None
}

// -- серверы ---------------------------------------------------------------

fn login(g: &Global, mut args: Vec<String>) -> Result<()> {
    let name = take_option(&mut args, "--name")?;
    need(&args, 2, "ph login <адрес> <ключ> [--name <имя>]")?;
    let url = HttpTarget::parse(&args[0])?.url();
    let key = args[1].trim().to_string();

    let mut config = PhConfig::load()?;
    let name = profile_name(&config, name)?;
    let status: HostStatus = typed(&Api::https(&url, &key)?.get("/admin/status")?)?;

    config.profiles.insert(name.clone(), Profile { url, ssh: String::new(), key: protect::protect(&key)? });
    config.current = name.clone();
    config.save()?;
    report_saved(g, &name, &status)
}

fn connect(g: &Global, mut args: Vec<String>) -> Result<()> {
    let url = take_option(&mut args, "--url")?;
    need(&args, 2, "ph connect <имя> <ssh-цель> [--url <адрес>]")?;
    let mut config = PhConfig::load()?;
    let name = profile_name(&config, Some(args[0].clone()))?;
    let ssh = args[1].trim().to_string();
    if ssh.is_empty() || ssh.starts_with('-') || ssh.contains(char::is_whitespace) {
        fail!("«{ssh}»: нужна цель ssh вида root@203.0.113.5 или имя из ~/.ssh/config");
    }
    let status: HostStatus = typed(&Api::ssh(&ssh).get("/admin/status")?)?;
    let url = match url {
        Some(u) => HttpTarget::parse(&u)?.url(),
        None => status.url.clone(),
    };
    config.profiles.insert(name.clone(), Profile { url, ssh, key: String::new() });
    config.current = name.clone();
    config.save()?;
    report_saved(g, &name, &status)
}

fn report_saved(g: &Global, name: &str, status: &HostStatus) -> Result<()> {
    if g.json {
        print::json(&json!({ "profile": name, "url": status.url, "version": status.version }));
    } else {
        println!("на связи: {}, версия {}", status.url, status.version);
        println!("сервер «{name}» запомнен и стал текущим ({})", crate::config::file_path().display());
    }
    Ok(())
}

/// Имя из `--name`, иначе `main` для первого сервера.
fn profile_name(config: &PhConfig, name: Option<String>) -> Result<String> {
    let name = match name {
        Some(n) => n,
        None if config.profiles.is_empty() => "main".into(),
        None if config.profiles.len() == 1 && config.profiles.contains_key("main") => "main".into(),
        None => fail!("серверов уже несколько — укажите имя: --name <имя>"),
    };
    if !is_valid_id(&name) {
        fail!("имя сервера: латиница в нижнем регистре, цифры и дефис, до 32 символов");
    }
    Ok(name)
}

fn profiles(g: &Global) -> Result<()> {
    let config = PhConfig::load()?;
    if g.json {
        let list: Vec<Value> = config
            .profiles
            .iter()
            .map(|(n, p)| {
                json!({ "name": n, "current": *n == config.current, "transport": p.transport_name(), "url": p.url, "ssh": p.ssh })
            })
            .collect();
        print::json(&Value::Array(list));
        return Ok(());
    }
    if config.profiles.is_empty() {
        println!("серверов нет: ph login <адрес> <ключ> или ph connect <имя> <ssh-цель>");
        return Ok(());
    }
    for (name, p) in &config.profiles {
        let mark = if *name == config.current { "*" } else { " " };
        let via = if p.ssh.is_empty() { "https".to_string() } else { format!("ssh {}", p.ssh) };
        println!("{mark} {name:<16} {:<40} {via}", p.url);
    }
    Ok(())
}

fn use_profile(g: &Global, args: &[String]) -> Result<()> {
    need(args, 1, "ph use <имя>")?;
    let mut config = PhConfig::load()?;
    let (name, _) = config.pick(Some(&args[0]))?;
    config.current = name.clone();
    config.save()?;
    if g.json {
        print::json(&json!({ "current": name }));
    } else {
        println!("текущий сервер: {name}");
    }
    Ok(())
}

fn forget(g: &Global, args: &[String]) -> Result<()> {
    need(args, 1, "ph forget <имя>")?;
    let mut config = PhConfig::load()?;
    if config.profiles.remove(&args[0]).is_none() {
        fail!("нет сервера «{}»", args[0]);
    }
    if config.current == args[0] {
        config.current = config.profiles.keys().next().cloned().unwrap_or_default();
    }
    config.save()?;
    if g.json {
        print::json(&json!({ "current": config.current }));
    } else if config.current.is_empty() {
        println!("забыт; серверов не осталось");
    } else {
        println!("забыт; текущий сервер: {}", config.current);
    }
    Ok(())
}

// -- модули ----------------------------------------------------------------

fn secrets(g: &Global, api: &Api, args: &[String]) -> Result<()> {
    let id = id(&args[0])?;
    let path = format!("/admin/modules/{id}/secrets");
    let v = if args.len() == 1 {
        api.get(&path)?
    } else {
        let mut changes = BTreeMap::new();
        for pair in &args[1..] {
            match pair.split_once('=') {
                Some((name, value)) if !name.is_empty() => {
                    changes.insert(name.to_string(), value.to_string());
                }
                _ => fail!("«{pair}»: нужно ИМЯ=значение"),
            }
        }
        api.value("PUT", &path, Body::json(&changes))?
    };
    let names: Vec<String> = typed(&v)?;
    if g.json {
        print::json(&v);
    } else if args.len() == 1 {
        println!("{}", if names.is_empty() { "секретов нет".to_string() } else { names.join("\n") });
    } else {
        println!("секреты: {}", if names.is_empty() { "нет".to_string() } else { names.join(", ") });
    }
    Ok(())
}

fn domain(g: &Global, api: &Api, args: &[String]) -> Result<()> {
    let id = id(&args[0])?;
    let status: HostStatus = typed(&api.get("/admin/status")?)?;
    let Some(module) = status.modules.into_iter().find(|m| m.id == id) else { fail!("модуля {id} нет") };
    if args.len() == 1 {
        if g.json {
            print::json(&json!({ "id": id, "domains": module.domains, "domainUrls": module.domain_urls }));
        } else if module.domains.is_empty() {
            println!("своих доменов нет");
        } else {
            println!("{}", module.domain_urls.join("\n"));
        }
        return Ok(());
    }

    let remove = args[1] == "--remove";
    need(args, if remove { 3 } else { 2 }, "ph domain <id> [<домен> | --remove <домен>]")?;
    let raw = if remove { &args[2] } else { &args[1] };
    let Some(domain) = normalize_domain(raw) else { fail!("{DOMAIN_RULE}") };
    let mut domains = module.domains;
    if remove {
        let before = domains.len();
        domains.retain(|d| *d != domain);
        if domains.len() == before {
            fail!("у модуля {id} нет домена {domain}");
        }
    } else if !domains.contains(&domain) {
        domains.push(domain);
    }
    let v = api.value("PUT", &format!("/admin/modules/{id}/domains"), Body::json(&domains))?;
    module_out(g, &v)?;
    if !remove && !g.json {
        println!("сертификат выпускается при первом заходе на домен (несколько секунд); A-запись домена должна указывать на сервер");
    }
    Ok(())
}

fn module_out(g: &Global, v: &Value) -> Result<()> {
    if g.json {
        print::json(v);
    } else {
        print::module(&typed::<ModuleStatus>(v)?);
    }
    Ok(())
}

fn id(raw: &str) -> Result<String> {
    if !is_valid_id(raw) {
        fail!("{ID_RULE}");
    }
    Ok(raw.to_string())
}

fn need(args: &[String], count: usize, usage: &str) -> Result<()> {
    if args.len() < count {
        return Err(PhError::usage(usage));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn globals_anywhere() {
        let (g, rest) = split_globals(s(&["status", "-s", "s2", "--json"])).unwrap();
        assert_eq!(g.server.as_deref(), Some("s2"));
        assert!(g.json);
        assert_eq!(rest, s(&["status"]));
        let (g, rest) = split_globals(s(&["--server=s1", "remove", "echo", "--yes"])).unwrap();
        assert_eq!(g.server.as_deref(), Some("s1"));
        assert!(g.yes);
        assert_eq!(rest, s(&["remove", "echo"]));
        assert!(split_globals(s(&["status", "-s"])).is_err());
    }

    #[test]
    fn options() {
        let mut a = s(&["https://x", "--name", "s1", "KEY"]);
        assert_eq!(take_option(&mut a, "--name").unwrap().as_deref(), Some("s1"));
        assert_eq!(a, s(&["https://x", "KEY"]));
        assert_eq!(take_option(&mut a, "--url").unwrap(), None);
    }
}
