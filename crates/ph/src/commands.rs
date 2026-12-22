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
use std::io::BufRead;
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
Адрес http:// (без шифрования) принимается только для этой же машины; PH_ALLOW_HTTP=1 — разрешить и другие.
";

/// Флаги, общие для всех команд.
#[derive(Debug, Default)]
pub struct Global {
    pub server: Option<String>,
    pub json: bool,
    pub yes: bool,
}

/// Вынимает общие флаги из любого места строки. Команда для сервера (`server exec <имя> …`) дальше не разбирается:
/// `-y` или `-s` в ней — её собственные.
pub fn split_globals(args: Vec<String>) -> Result<(Global, Vec<String>)> {
    let mut g = Global::default();
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if rest.len() >= 3 && matches!(rest[0].as_str(), "server" | "servers") && rest[1] == "exec" {
            rest.push(a);
            continue;
        }
        match a.as_str() {
            "--json" => g.json = true,
            "--yes" | "-y" => g.yes = true,
            "-s" | "--server" => match it.next() {
                Some(v) => g.server = Some(v),
                None => return Err(PhError::usage(format!("{a} <имя сервера>"))),
            },
            _ if a.starts_with("--server=") || a.starts_with("-s=") => {
                g.server = a.split_once('=').map(|(_, v)| v.to_string());
            }
            _ => rest.push(a),
        }
    }
    Ok((g, rest))
}

/// Вынимает `--имя значение` или `--имя=значение`.
pub fn take_option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    if let Some(i) = args.iter().position(|a| a.strip_prefix(name).is_some_and(|r| r.starts_with('='))) {
        return Ok(Some(args.remove(i)[name.len() + 1..].to_string()));
    }
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        return Err(PhError::usage(format!("{name} <значение>")));
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Ok(Some(value))
}

/// Незнакомый ключ — ошибка: опечатка не должна молча менять смысл команды. `--имя=` в списке — ключ со значением.
pub fn only_flags(args: &[String], known: &[&str]) -> Result<()> {
    let unknown = args.iter().find(|a| {
        let name = a.split('=').next().unwrap_or("");
        let fits = |k: &&str| k.strip_suffix('=').map_or(*k == a.as_str(), |k| k == name);
        name.len() > 1 && name.starts_with('-') && !known.iter().any(fits)
    });
    match unknown {
        Some(a) => Err(PhError {
            message: format!("незнакомый ключ «{}»", a.split('=').next().unwrap_or(a)), code: 2
        }),
        None => Ok(()),
    }
}

pub fn run(g: Global, mut args: Vec<String>) -> Result<()> {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let command = args.remove(0);
    PhConfig::drop_plain_key();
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
        "agent" => crate::server::agent(&g, args),
        "site" | "sites" => {
            // сервер нужен не всякой команде: справка и публикация по ключу сайта обходятся без профиля
            let api = || -> Result<Api> {
                let config = PhConfig::load()?;
                match config.pick(g.server.as_deref()) {
                    Ok((_, profile)) => Api::for_profile(&profile),
                    Err(e) => local_api(&g, &config).ok_or(e),
                }
            };
            let args = if command == "sites" && args.is_empty() { vec!["list".to_string()] } else { args };
            crate::site::run(&g, &api, args)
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
    only_flags(
        &args,
        match command {
            "domain" => &["--remove"],
            "restore" => &["--from="],
            _ => &[],
        },
    )?;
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
            let base = format!("{id}-{}", print::stamp_utc());
            let (file, size) = api.download_named(&format!("/admin/modules/{id}/backup"), args.get(1), &base)?;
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
            if !g.yes && g.json {
                return Err(PhError::usage("restore заменяет данные модуля: вместе с --json нужен --yes"));
            }
            if !g.yes {
                eprint!("Данные модуля {id} будут заменены (прежние уйдут в корзину на сервере). Введите id ещё раз: ");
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
                eprint!("Удалить модуль {id}? Данные останутся в корзине на сервере. Введите id ещё раз: ");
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
            if !g.json {
                print!("{HELP}");
            }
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
    only_flags(&args, &[])?;
    need(&args, 2, "ph login <адрес> <ключ> [--name <имя>]")?;
    let url = HttpTarget::parse(&args[0])?.url();
    let key = args[1].trim().to_string();

    let before = PhConfig::load()?;
    let auto = name.is_none();
    let name = profile_name(&before, name)?;
    let status: HostStatus = typed(&Api::https(&url, &key)?.get("/admin/status")?)?;

    let profile = Profile { url, ssh: String::new(), key: protect::protect(&key)? };
    PhConfig::update(|c| {
        if auto && !same_server(c.profiles.get(&name), before.profiles.get(&name)) {
            fail!("пока шёл вход, сервер «{name}» запомнила другая команда — повторите с --name <имя>");
        }
        c.profiles.insert(name.clone(), profile);
        c.current = name.clone();
        Ok(())
    })?;
    report_saved(g, &name, &status)
}

/// Тот же сервер с тем же ключом. Шифрованный ключ сравнивать нельзя: DPAPI каждый раз шифрует по-разному.
fn same_server(a: Option<&Profile>, b: Option<&Profile>) -> bool {
    let key = |p: &Profile| protect::unprotect(&p.key).unwrap_or_else(|_| p.key.clone());
    match (a, b) {
        (Some(a), Some(b)) => a.url == b.url && a.ssh == b.ssh && key(a) == key(b),
        (None, None) => true,
        _ => false,
    }
}

fn connect(g: &Global, mut args: Vec<String>) -> Result<()> {
    let url = take_option(&mut args, "--url")?;
    only_flags(&args, &[])?;
    need(&args, 2, "ph connect <имя> <ssh-цель> [--url <адрес>]")?;
    let name = profile_name(&PhConfig::load()?, Some(args[0].clone()))?;
    let ssh = args[1].trim().to_string();
    if ssh.is_empty() || ssh.starts_with('-') || ssh.contains(char::is_whitespace) {
        fail!("«{ssh}»: нужна цель ssh вида root@203.0.113.5 или имя из ~/.ssh/config");
    }
    let status: HostStatus = typed(&Api::ssh(&ssh).get("/admin/status")?)?;
    let url = match url {
        Some(u) => HttpTarget::parse(&u)?.url(),
        None => status.url.clone(),
    };
    PhConfig::update(|c| {
        c.profiles.insert(name.clone(), Profile { url, ssh, key: String::new() });
        c.current = name.clone();
        Ok(())
    })?;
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
    let name = PhConfig::update(|c| {
        let (name, _) = c.pick(Some(&args[0]))?;
        c.current = name.clone();
        Ok(name)
    })?;
    if g.json {
        print::json(&json!({ "current": name }));
    } else {
        println!("текущий сервер: {name}");
    }
    Ok(())
}

fn forget(g: &Global, args: &[String]) -> Result<()> {
    need(args, 1, "ph forget <имя>")?;
    let current = PhConfig::update(|c| {
        if c.profiles.remove(&args[0]).is_none() {
            fail!("нет сервера «{}»", args[0]);
        }
        if c.current == args[0] {
            c.current = c.profiles.keys().next().cloned().unwrap_or_default();
        }
        Ok(c.current.clone())
    })?;
    if g.json {
        print::json(&json!({ "current": current }));
    } else if current.is_empty() {
        println!("забыт; серверов не осталось");
    } else {
        println!("забыт; текущий сервер: {current}");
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
        assert_eq!(split_globals(s(&["remove", "x", "-s=s2"])).unwrap().0.server.as_deref(), Some("s2"));
        assert!(split_globals(s(&["status", "-s"])).is_err());
        let (g, rest) =
            split_globals(s(&["--json", "server", "exec", "s1", "apt-get", "-y", "-s", "x", "--json"])).unwrap();
        assert!(g.json && !g.yes && g.server.is_none());
        assert_eq!(rest, s(&["server", "exec", "s1", "apt-get", "-y", "-s", "x", "--json"]));
    }

    #[test]
    fn options() {
        let mut a = s(&["https://x", "--name", "s1", "KEY"]);
        assert_eq!(take_option(&mut a, "--name").unwrap().as_deref(), Some("s1"));
        assert_eq!(a, s(&["https://x", "KEY"]));
        assert_eq!(take_option(&mut a, "--url").unwrap(), None);
        let mut a = s(&["x", "--url=https://y"]);
        assert_eq!(take_option(&mut a, "--url").unwrap().as_deref(), Some("https://y"));
        for typo in ["--adds", "--add=1", "-add", "-x=1"] {
            assert!(only_flags(&s(&["echo", typo]), &["--add"]).is_err(), "{typo}");
        }
        assert!(only_flags(&s(&["echo", "--add", "A=--b"]), &["--add"]).is_ok());
        assert!(only_flags(&s(&["x", "--key=K", "--url", "u"]), &["--key=", "--url="]).is_ok());
        let e = only_flags(&s(&["x", "--kye=SECRET"]), &["--key="]).unwrap_err();
        assert!(!e.message.contains("SECRET"));
    }
}
