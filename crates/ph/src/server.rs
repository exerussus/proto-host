//! `ph server …` — серверы: доступ по ssh-ключу за пару шагов, рецепты подготовки, кнопки, команды.
//! `ph agent serve` — канал efc для агентов (опасное — с подтверждения в этой консоли).

use crate::api::{typed, Api};
use crate::commands::{only_flags, take_option, Global};
use crate::config::{PhConfig, Profile};
use crate::error::{PhError, Result};
use crate::{fail, print};
use deck_core::agent::{Agent, Confirm};
use deck_core::config::{is_valid_host, is_valid_name};
use deck_core::output::visible;
use deck_core::trust::Trust;
use deck_core::{actions, recipes, ssh, DeckConfig};
use protohost_contracts::{normalize_domain, HostStatus, DOMAIN_RULE};
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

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
  ph agent trust                                 принять изменения deck.json: что агенту можно без вопроса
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
        "setup" | "recipe" => setup(g, args),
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
            let name = &args[0];
            // алиас мог остаться и без записи в deck.json (прерванное добавление) — убирается в любом случае
            let alias = ssh::read_config().map_err(PhError::new)?;
            ssh::delete_alias(name).map_err(PhError::new)?;
            let had_alias = alias != ssh::read_config().map_err(PhError::new)?;
            let known = DeckConfig::update(&deck_path(&PhConfig::load()?), |deck| {
                let before = deck.servers.len();
                deck.servers.retain(|s| s.name != *name);
                Trust::forget_server(&deck.path, name)?;
                Ok(deck.servers.len() != before)
            })
            .map_err(PhError::new)?;
            if !known && !had_alias {
                fail!("нет сервера «{name}» (список: ph server list)");
            }
            if g.json {
                print::json(&json!({ "ok": true, "server": name }));
            } else {
                println!("сервер {name} убран из deck.json и ~/.ssh/config");
            }
            Ok(())
        }
        "config" => {
            if let Some(p) = args.first() {
                let p = PathBuf::from(p);
                let p = if p.is_dir() { p.join("deck.json") } else { p };
                let full = std::path::absolute(&p).unwrap_or(p);
                PhConfig::update(|c| {
                    c.deck = full.display().to_string();
                    Ok(())
                })?;
            }
            println!("{}", deck_path(&PhConfig::load()?).display());
            Ok(())
        }
        _ => {
            if !g.json {
                print!("{HELP}");
            }
            Err(PhError::usage(format!("нет команды «server {sub}»")))
        }
    }
}

fn add(g: &Global, mut args: Vec<String>) -> Result<()> {
    let domain = match take_option(&mut args, "--domain")? {
        Some(d) => normalize_domain(&d).ok_or_else(|| PhError::new(DOMAIN_RULE))?,
        None => String::new(),
    };
    let user = take_option(&mut args, "--user")?.unwrap_or_else(|| "root".into());
    let port: u16 = take_option(&mut args, "--port")?
        .map(|p| p.parse())
        .transpose()
        .map_err(|_| PhError::new("--port: число"))?
        .unwrap_or(22);
    only_flags(&args, &[])?;
    need(&args, 2, "ph server add <имя> <IP> [--domain <домен>] [--user root] [--port 22]")?;
    let (name, host) = (args[0].clone(), args[1].clone());
    if !is_valid_name(&name) {
        fail!("имя сервера: латиница в нижнем регистре, цифры и дефис, до 32 символов");
    }
    if !is_valid_host(&host) || !user.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)) {
        fail!("адрес или пользователь недопустимы");
    }
    let (_, deck) = load()?;
    let mut server = deck.server(&name).cloned().unwrap_or_default();
    server.name = name.clone();
    server.host = host;
    server.user = user;
    server.port = port;
    // только заданное этой командой: остальное в записи мог поменять агент, и принимать это молча нельзя
    let mut accepted = (server.host.clone(), server.user.clone(), port, None);
    if !domain.is_empty() {
        server.domain = domain.clone();
        accepted.3 = Some(domain);
    }

    let (public_key, created) = ssh::ensure_key().map_err(PhError::new)?;
    if created {
        note(g, &format!("создан ssh-ключ этого ПК: {}", ssh::key_path().display()));
    }
    // не вышло — алиас возвращается как был: иначе команды пошли бы на адрес, который не заработал
    let before = ssh::read_config().map_err(PhError::new)?;
    ssh::write_alias(&server).map_err(PhError::new)?;
    let ours = ssh::read_config().map_err(PhError::new)?;
    let ready =
        ssh::check_effective(&server).map_err(PhError::new).and_then(|()| open_access(g, &name, &server, &public_key));
    if ready.is_err() {
        ssh::restore_config(before, ours);
    }
    ready?;

    let probe = ssh::run_batch(&name, ". /etc/os-release 2>/dev/null; echo \"OS=$PRETTY_NAME\"; command -v protohost >/dev/null && echo HAS_PROTOHOST=1; true", None)
        .map_err(PhError::new)?;
    let text = String::from_utf8_lossy(&probe.stdout).to_string();
    let os = recipes::result_value(&text, "OS").unwrap_or_default();
    let has_host = recipes::result_value(&text, "HAS_PROTOHOST").is_some();
    if has_host && !server.sets.iter().any(|s| s == "proto-host") {
        server.sets.push("proto-host".into());
    }
    if has_host {
        if let Some(d) = connect_profile(g, &name)?.filter(|_| server.domain.is_empty()) {
            server.domain = d.clone();
            accepted.3 = Some(d);
        }
    }
    let added = server.clone();
    DeckConfig::update(&deck.path, |deck| {
        deck.upsert(added);
        Trust::accept_server(&deck.path, &name, |s| {
            (s.host, s.user, s.port) = (accepted.0, accepted.1, accepted.2);
            if let Some(d) = accepted.3 {
                s.domain = d;
            }
            if has_host && !s.sets.iter().any(|x| x == "proto-host") {
                s.sets.push("proto-host".into());
            }
        })
    })
    .map_err(PhError::new)?;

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

/// Сообщения о ходе: при `--json` — в stderr, чтобы ответ остался чистым JSON.
fn note(g: &Global, text: &str) {
    if g.json {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}

/// Пускает ли сервер по ключу; нет — поставить ключ (пароль человек вводит в ssh).
fn open_access(g: &Global, name: &str, server: &deck_core::Server, public_key: &str) -> Result<()> {
    if ssh::check(name).is_ok() {
        note(g, "ключ уже работает");
        return Ok(());
    }
    note(
        g,
        &format!("Добавляю ключ на сервер. Введите пароль {} (его выдал хостинг; нигде не сохраняется):", server.user),
    );
    let install = ssh::install_key_args(server, public_key).map_err(PhError::new)?;
    let out = if g.json { Stdio::null() } else { Stdio::inherit() };
    let status = Command::new(ssh::ssh_program()).args(install).stdout(out).status()?;
    if !status.success() {
        fail!("ключ не добавлен (ssh завершился с ошибкой)");
    }
    ssh::check(name).map_err(|e| PhError::new(format!("ключ добавлен, но вход по нему не работает: {e}")))?;
    note(g, &format!("вход по ключу работает: ssh {name}"));
    Ok(())
}

/// Профиль ph через ssh-алиас; не вышло (хост старый) — профиль не трогается. Возвращает домен хоста.
fn connect_profile(g: &Global, name: &str) -> Result<Option<String>> {
    match Api::ssh(name).get("/admin/status").and_then(|v| typed::<HostStatus>(&v)) {
        Ok(status) => {
            PhConfig::update(|ph| {
                ph.profiles.insert(
                    name.to_string(),
                    Profile { url: status.url.clone(), ssh: name.to_string(), key: String::new() },
                );
                if ph.current.is_empty() {
                    ph.current = name.to_string();
                }
                Ok(())
            })?;
            note(g, &format!("профиль ph «{name}»: {} (версия {})", status.url, status.version));
            Ok(crate::target::HttpTarget::parse(&status.url).ok().and_then(|t| normalize_domain(&t.host)))
        }
        Err(e) => {
            note(
                g,
                &format!(
                    "профиль ph не создан: {} (хост 0.x — после обновления: ph server add {name} … ещё раз)",
                    e.message
                ),
            );
            Ok(None)
        }
    }
}

fn setup(g: &Global, mut args: Vec<String>) -> Result<()> {
    need(&args, 2, "ph server setup <имя> <рецепт> [аргументы…]")?;
    let name = args.remove(0);
    let id = args.remove(0);
    let (_, deck) = load()?;
    let server = deck.server(&name).map_err(PhError::new)?.clone();
    let recipe = recipes::find(&deck, &id).map_err(PhError::new)?;
    let (text, rargs) = recipes::script(&deck, &recipe, &server, &args).map_err(PhError::new)?;
    if recipe.level == deck_core::Level::Danger
        && !g.yes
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
            let _ = pipe.write_all(&recipes::payload(&text));
        });
    }
    let mut collected = String::new();
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).split(b'\n').map_while(std::result::Result::ok) {
            let line = String::from_utf8_lossy(&line).trim_end_matches('\r').to_string();
            note(g, &line);
            collected.push_str(&line);
            collected.push('\n');
        }
    }
    let status = child.wait()?;
    if !status.success() || !recipes::succeeded(&recipe, &collected) {
        fail!("рецепт «{}» не прошёл", recipe.title);
    }
    // наборы кнопок и домен — в deck.json; после установки хоста — профиль ph
    let domain = (recipe.id == "proto-host").then(|| rargs.first().filter(|d| !d.starts_with('-')).cloned()).flatten();
    DeckConfig::update(&deck.path, |deck| {
        let done = |s: &mut deck_core::Server| {
            for set in &recipe.sets {
                if !s.sets.contains(set) {
                    s.sets.push(set.clone());
                }
            }
            if let Some(d) = &domain {
                s.domain = d.clone();
            }
        };
        // за время рецепта сервер могли убрать — тогда не возвращать
        if let Some(s) = deck.servers.iter_mut().find(|s| s.name == name) {
            done(s);
            Trust::accept_server(&deck.path, &name, done)?;
        }
        Ok(())
    })
    .map_err(PhError::new)?;
    if recipe.id == "proto-host" {
        connect_profile(g, &name)?;
    }
    if g.json {
        print::json(&json!({ "ok": true, "server": name, "recipe": recipe.id }));
    }
    Ok(())
}

/// `ph agent serve`: канал efc рядом с deck.json, подтверждения — в этой консоли.
/// `ph agent trust`: принять deck.json как есть.
pub fn agent(g: &Global, args: Vec<String>) -> Result<()> {
    let (ph, deck) = load()?;
    match args.first().map(String::as_str) {
        Some("serve") => {}
        Some("trust") => {
            // показывается и записывается один и тот же снимок: файлы за время ответа могли подменить
            let now = Trust::of(&deck);
            let before = Trust::load(&deck.path).ok().flatten();
            let changes = before.as_ref().unwrap_or(&Trust::nothing()).changes(&now);
            if before.is_none() || !changes.is_empty() {
                note(g, &format!("Ещё не разрешено в {}:", deck.path.display()));
                for line in changes.iter().flat_map(|c| c.lines()) {
                    note(g, &format!("  {}", visible(line)));
                }
                if !g.yes && !ask("Принять? [да/нет] ") {
                    fail!("отменено");
                }
                now.save(&deck.path).map_err(PhError::new)?;
            }
            if g.json {
                print::json(&json!({ "ok": true, "changes": changes }));
            } else {
                println!("{}", if changes.is_empty() { "изменений нет" } else { "принято" });
            }
            return Ok(());
        }
        _ => return Err(PhError::usage("ph agent serve | trust")),
    }
    let channel = deck.channel_dir();
    let mut cfg = efc_core::server::ServerConfig::new(&channel, "ph-agent", env!("CARGO_PKG_VERSION"));
    cfg.title = "Серверы: proto-host и команды (ph agent serve)".into();
    cfg.how_to_start = "На ПК пользователя: ph agent serve (или открыть Deck)".into();
    let agent = Agent::new(deck_path(&ph), std::env::current_exe()?, Arc::new(ConsoleConfirm::start()), None)
        .map_err(PhError::new)?;
    let server =
        efc_core::server::Server::start(cfg, Arc::new(agent)).map_err(|e| PhError::new(format!("канал efc: {e:?}")))?;
    println!("канал для агентов: {}", channel.display());
    println!(
        "файлы агента: {} — берёт и кладёт без вопроса только там",
        deck.dir().join(deck_core::agent::FILES_DIR).display()
    );
    let trusted = Trust::load(&deck.path).ok().flatten().unwrap_or_else(Trust::nothing);
    let changes = trusted.changes(&Trust::of(&deck)).len();
    if changes > 0 {
        println!("в deck.json есть то, чего вы ещё не разрешали ({changes}): посмотреть и принять — ph agent trust");
    }
    println!("опасные команды ждут подтверждения здесь. Остановить: Ctrl+C");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
        let _ = server.running();
    }
}

/// Ответы человека читает один поток: вопрос можно снять, не дожидаясь строки, а строка, набранная до вопроса,
/// ответом на него не считается.
struct ConsoleConfirm(Mutex<(mpsc::Receiver<String>, u32)>);

impl ConsoleConfirm {
    fn start() -> ConsoleConfirm {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(std::result::Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        ConsoleConfirm(Mutex::new((rx, 10)))
    }
}

impl Confirm for ConsoleConfirm {
    fn confirm(&self, text: &str) -> bool {
        self.confirm_until(text, &|| false)
    }

    fn confirm_until(&self, text: &str, cancelled: &dyn Fn() -> bool) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if cancelled() {
            return false;
        }
        // номер в ответе: «да» на снятый вопрос не должно достаться следующему
        state.1 = if state.1 >= 99 { 10 } else { state.1 + 1 };
        let (rx, n) = (&state.0, state.1);
        while rx.try_recv().is_ok() {}
        print!("\nАгент просит: {text}\nРазрешить — наберите «да {n}», отказать — «нет»: ");
        let _ = std::io::stdout().flush();
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    let line = line.trim().to_string();
                    match line.rsplit_once(char::is_whitespace) {
                        Some((yes, code)) if is_yes(yes) => {
                            if code == n.to_string() {
                                return true;
                            }
                        }
                        _ if is_yes(&line) => {}
                        _ => return false,
                    }
                    print!("Для этого вопроса — «да {n}» или «нет»: ");
                    let _ = std::io::stdout().flush();
                }
                Err(mpsc::RecvTimeoutError::Timeout) if cancelled() => {
                    println!("\n(вопрос снят: агент отменил вызов или вышел срок)");
                    return false;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

fn ask(question: &str) -> bool {
    eprint!("{question}");
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    is_yes(&line)
}

fn is_yes(line: &str) -> bool {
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
