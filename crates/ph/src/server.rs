//! `ph server …` — серверы: доступ по ssh-ключу за пару шагов, рецепты подготовки, кнопки, команды.
//! `ph agent serve` — канал efc для агентов (опасное — с подтверждения в этой консоли).

use crate::api::{typed, Api};
use crate::commands::Global;
use crate::config::{PhConfig, Profile};
use crate::error::{PhError, Result};
use crate::{fail, print};
use deck_core::agent::{Agent, Confirm};
use deck_core::config::{is_valid_host, is_valid_name};
use deck_core::{actions, recipes, ssh, DeckConfig};
use protohost_contracts::HostStatus;
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub const HELP: &str = "\
Серверы (deck.json: какие серверы есть; ssh-доступ по ключу)
  ph server list                                 серверы
  ph server add <имя> <IP> [--domain <домен>] [--user root] [--port 22]
                                                 ключ этого ПК → сервер (пароль root вводится один раз прямо в ssh),
                                                 алиас «ssh <имя>», профиль ph, если на сервере уже есть proto-host
  ph server setup <имя> <рецепт> [аргументы…]    рецепт: base — подготовить; proto-host [<домен>] [--port 443];
                                                 ssh-harden — вход только по ключу; свои — из deck.json
  ph server ssh <имя>                            открыть терминал сервера
  ph server exec <имя> <команда…>                команда на сервере
  ph server actions <имя>                        кнопки сервера
  ph server action <имя> <кнопка>                нажать кнопку
  ph server remove <имя>                         убрать из deck.json и ~/.ssh/config (на сервере ничего не меняется)
  ph server config [<путь к deck.json>]          где лежит описание серверов
  ph agent serve                                 канал efc для агентов (рядом с deck.json, папка .efc-deck)
";

pub fn deck_path(config: &PhConfig) -> PathBuf {
    if config.deck.is_empty() {
        deck_core::config::default_path()
    } else {
        PathBuf::from(&config.deck)
    }
}

fn load() -> Result<(PhConfig, DeckConfig)> {
    let ph = PhConfig::load()?;
    let deck = DeckConfig::load(&deck_path(&ph)).map_err(PhError::new)?;
    Ok((ph, deck))
}

pub fn run(g: &Global, mut args: Vec<String>) -> Result<()> {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let sub = args.remove(0);
    match sub.as_str() {
        "list" => {
            let (_, deck) = load()?;
            if g.json {
                print::json(&serde_json::to_value(&deck.servers).unwrap_or_default());
            } else if deck.servers.is_empty() {
                println!("серверов нет: ph server add <имя> <IP>   ({})", deck.path.display());
            } else {
                for s in &deck.servers {
                    println!("{:<12} {:<18} {:<28} {}", s.name, s.host, s.domain, s.sets.join(" "));
                }
            }
            Ok(())
        }
        "add" => add(g, args),
        "setup" | "recipe" => setup(args),
        "ssh" => {
            need(&args, 1, "ph server ssh <имя>")?;
            let (_, deck) = load()?;
            let s = deck.server(&args[0]).map_err(PhError::new)?;
            let status = Command::new(ssh::ssh_program()).arg(&s.name).status()?;
            exit_ok(status.success(), "ssh")
        }
        "exec" => {
            need(&args, 2, "ph server exec <имя> <команда…>")?;
            let (_, deck) = load()?;
            let s = deck.server(&args[0]).map_err(PhError::new)?;
            let status =
                Command::new(ssh::ssh_program()).args(ssh::batch_args(&s.name, &args[1..].join(" "))).status()?;
            exit_ok(status.success(), "команда")
        }
        "actions" => {
            need(&args, 1, "ph server actions <имя>")?;
            let (_, deck) = load()?;
            let s = deck.server(&args[0]).map_err(PhError::new)?;
            let list = actions::for_server(&deck, s);
            if g.json {
                print::json(&serde_json::to_value(&list).unwrap_or_default());
            } else {
                for a in list {
                    println!("{:<14} {:<12} {:<26} {}", a.id, a.set, a.title, a.cmd);
                }
            }
            Ok(())
        }
        "action" => {
            need(&args, 2, "ph server action <имя> <кнопка>")?;
            let (_, deck) = load()?;
            let s = deck.server(&args[0]).map_err(PhError::new)?;
            let Some(a) = actions::for_server(&deck, s).into_iter().find(|a| a.id == args[1]) else {
                fail!("у сервера {} нет кнопки «{}» (список: ph server actions {})", s.name, args[1], s.name)
            };
            if a.level == deck_core::Level::Danger
                && !g.yes
                && !ask(&format!("{} на {}: {}. Выполнить? [да/нет] ", a.title, s.name, a.cmd))
            {
                fail!("отменено");
            }
            let status = Command::new(ssh::ssh_program()).args(ssh::batch_args(&s.name, &a.cmd)).status()?;
            exit_ok(status.success(), &a.title)
        }
        "remove" => {
            need(&args, 1, "ph server remove <имя>")?;
            let (_, mut deck) = load()?;
            deck.server(&args[0]).map_err(PhError::new)?;
            deck.servers.retain(|s| s.name != args[0]);
            deck.save().map_err(PhError::new)?;
            ssh::delete_alias(&args[0]).map_err(PhError::new)?;
            println!("сервер {} убран из deck.json и ~/.ssh/config", args[0]);
            Ok(())
        }
        "config" => {
            let mut ph = PhConfig::load()?;
            if let Some(p) = args.first() {
                let p = PathBuf::from(p);
                let p = if p.is_dir() { p.join("deck.json") } else { p };
                let full = std::path::absolute(&p).unwrap_or(p);
                ph.deck = full.display().to_string();
                ph.save()?;
            }
            println!("{}", deck_path(&ph).display());
            Ok(())
        }
        _ => {
            print!("{HELP}");
            Err(PhError::usage(format!("нет команды «server {sub}»")))
        }
    }
}

fn add(g: &Global, mut args: Vec<String>) -> Result<()> {
    let domain = take(&mut args, "--domain")?.unwrap_or_default();
    let user = take(&mut args, "--user")?.unwrap_or_else(|| "root".into());
    let port: u16 = take(&mut args, "--port")?
        .map(|p| p.parse())
        .transpose()
        .map_err(|_| PhError::new("--port: число"))?
        .unwrap_or(22);
    need(&args, 2, "ph server add <имя> <IP> [--domain <домен>] [--user root] [--port 22]")?;
    let (name, host) = (args[0].clone(), args[1].clone());
    if !is_valid_name(&name) {
        fail!("имя сервера: латиница в нижнем регистре, цифры и дефис, до 32 символов");
    }
    if !is_valid_host(&host) || !user.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)) {
        fail!("адрес или пользователь недопустимы");
    }
    let (mut ph, mut deck) = load()?;
    let mut server = deck.server(&name).cloned().unwrap_or_default();
    server.name = name.clone();
    server.host = host;
    server.user = user;
    server.port = port;
    if !domain.is_empty() {
        server.domain = domain;
    }

    let (public_key, created) = ssh::ensure_key().map_err(PhError::new)?;
    if created {
        println!("создан ssh-ключ этого ПК: {}", ssh::key_path().display());
    }
    ssh::write_alias(&server).map_err(PhError::new)?;

    if ssh::check(&name).is_ok() {
        println!("ключ уже работает");
    } else {
        println!("Добавляю ключ на сервер. Введите пароль {} (его выдал хостинг; нигде не сохраняется):", server.user);
        let install = ssh::install_key_args(&server, &public_key).map_err(PhError::new)?;
        let status = Command::new(ssh::ssh_program()).args(install).status()?;
        if !status.success() {
            fail!("ключ не добавлен (ssh завершился с ошибкой)");
        }
        ssh::check(&name).map_err(|e| PhError::new(format!("ключ добавлен, но вход по нему не работает: {e}")))?;
        println!("вход по ключу работает: ssh {name}");
    }

    let probe = ssh::run_batch(&name, ". /etc/os-release 2>/dev/null; echo \"OS=$PRETTY_NAME\"; command -v protohost >/dev/null && echo HAS_PROTOHOST=1; true", None)
        .map_err(PhError::new)?;
    let text = String::from_utf8_lossy(&probe.stdout).to_string();
    let os = recipes::result_value(&text, "OS").unwrap_or_default();
    let has_host = recipes::result_value(&text, "HAS_PROTOHOST").is_some();
    if has_host && !server.sets.iter().any(|s| s == "proto-host") {
        server.sets.push("proto-host".into());
    }
    if has_host {
        connect_profile(&mut ph, &name)?;
    }
    deck.upsert(server.clone());
    deck.save().map_err(PhError::new)?;

    if g.json {
        print::json(
            &json!({ "server": server, "os": os, "protohost": has_host, "deck": deck.path.display().to_string() }),
        );
        return Ok(());
    }
    println!("сервер «{name}»: {os}; записан в {}", deck.path.display());
    if has_host {
        println!("proto-host найден: ph -s {name} status");
    } else {
        println!("дальше: ph server setup {name} base   и   ph server setup {name} proto-host <домен> [--port 443]");
    }
    println!("вход только по ключу (пароль отключить): ph server setup {name} ssh-harden");
    Ok(())
}

/// Профиль ph через ssh-алиас; не вышло (хост старый) — профиль не трогается.
fn connect_profile(ph: &mut PhConfig, name: &str) -> Result<()> {
    match Api::ssh(name).get("/admin/status").and_then(|v| typed::<HostStatus>(&v)) {
        Ok(status) => {
            ph.profiles.insert(
                name.to_string(),
                Profile { url: status.url.clone(), ssh: name.to_string(), key: String::new() },
            );
            if ph.current.is_empty() {
                ph.current = name.to_string();
            }
            ph.save()?;
            println!("профиль ph «{name}»: {} (версия {})", status.url, status.version);
        }
        Err(e) => println!(
            "профиль ph не создан: {} (хост 0.x — после обновления: ph server add {name} … ещё раз)",
            e.message
        ),
    }
    Ok(())
}

fn setup(mut args: Vec<String>) -> Result<()> {
    need(&args, 2, "ph server setup <имя> <рецепт> [аргументы…]")?;
    let name = args.remove(0);
    let id = args.remove(0);
    let (mut ph, mut deck) = load()?;
    let server = deck.server(&name).map_err(PhError::new)?.clone();
    let recipe = recipes::find(&deck, &id).map_err(PhError::new)?;
    let (text, rargs) = recipes::script(&deck, &recipe, &server, &args).map_err(PhError::new)?;
    if recipe.level == deck_core::Level::Danger
        && !ask(&format!("Рецепт «{}» на {name}. Выполнить? [да/нет] ", recipe.title))
    {
        fail!("отменено");
    }
    // вывод — сразу в консоль и в память (для RESULT=…)
    let mut child = Command::new(ssh::ssh_program())
        .args(ssh::batch_args(&name, &recipes::remote_command(&rargs)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    let mut collected = String::new();
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).lines().map_while(std::result::Result::ok) {
            println!("{line}");
            collected.push_str(&line);
            collected.push('\n');
        }
    }
    let status = child.wait()?;
    let result = recipes::result_value(&collected, "RESULT");
    if !status.success() || matches!(result.as_deref(), Some("error")) {
        fail!("рецепт «{}» не прошёл", recipe.title);
    }
    // наборы кнопок и домен — в deck.json; после установки хоста — профиль ph
    let mut server = server;
    for set in &recipe.sets {
        if !server.sets.contains(set) {
            server.sets.push(set.clone());
        }
    }
    if recipe.id == "proto-host" {
        if let Some(d) = rargs.first().filter(|d| !d.starts_with('-')) {
            server.domain = d.clone();
        }
    }
    deck.upsert(server);
    deck.save().map_err(PhError::new)?;
    if recipe.id == "proto-host" {
        connect_profile(&mut ph, &name)?;
    }
    Ok(())
}

/// `ph agent serve`: канал efc рядом с deck.json, подтверждения — в этой консоли.
pub fn agent(args: Vec<String>) -> Result<()> {
    if args.first().map(String::as_str) != Some("serve") {
        return Err(PhError::usage("ph agent serve"));
    }
    let (ph, deck) = load()?;
    let channel = deck.channel_dir();
    let mut cfg = efc_core::server::ServerConfig::new(&channel, "ph-agent", env!("CARGO_PKG_VERSION"));
    cfg.title = "Серверы: proto-host и команды (ph agent serve)".into();
    cfg.how_to_start = "На ПК пользователя: ph agent serve (или открыть Deck)".into();
    let agent = Agent {
        config_path: deck_path(&ph),
        ph: std::env::current_exe()?,
        confirm: Arc::new(ConsoleConfirm(Mutex::new(()))),
        observer: None,
    };
    let server =
        efc_core::server::Server::start(cfg, Arc::new(agent)).map_err(|e| PhError::new(format!("канал efc: {e:?}")))?;
    println!("канал для агентов: {}", channel.display());
    println!("опасные команды ждут подтверждения здесь. Остановить: Ctrl+C");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
        let _ = server.running();
    }
}

struct ConsoleConfirm(Mutex<()>);

impl Confirm for ConsoleConfirm {
    fn confirm(&self, text: &str) -> bool {
        let _one = self.0.lock();
        ask(&format!("\nАгент просит: {text}\nРазрешить? [да/нет] "))
    }
}

fn ask(question: &str) -> bool {
    print!("{question}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim().to_lowercase().as_str(), "да" | "д" | "y" | "yes")
}

fn exit_ok(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(PhError::new(format!("{what}: завершилось с ошибкой")))
    }
}

fn need(args: &[String], n: usize, usage: &str) -> Result<()> {
    if args.len() < n {
        return Err(PhError::usage(usage));
    }
    Ok(())
}

fn take(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        return Err(PhError::usage(format!("{name} <значение>")));
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Ok(Some(v))
}
