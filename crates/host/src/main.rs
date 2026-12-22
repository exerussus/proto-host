//! proto-host — хост модулей-бэкендов (Linux).
//!
//! Запросы из интернета идут через Caddy прямо в модули; хост запускает и сторожит модули, ведёт маршруты Caddy,
//! данные, бэкапы и админ-API (unix-сокет для ssh и HTTP с ключом для совместимости).

#[cfg(unix)]
mod admin;
#[cfg(unix)]
mod archive;
#[cfg(unix)]
mod backup;
#[cfg(unix)]
mod bridge;
#[cfg(unix)]
mod caddy;
#[cfg(unix)]
mod cgroup;
#[cfg(unix)]
mod clock;
#[cfg(unix)]
mod config;
#[cfg(unix)]
mod error;
#[cfg(unix)]
mod files;
#[cfg(unix)]
mod isolation;
#[cfg(unix)]
mod manifest;
#[cfg(unix)]
mod modlog;
#[cfg(unix)]
mod paths;
#[cfg(unix)]
mod runner;
#[cfg(unix)]
mod selfupdate;
#[cfg(unix)]
mod sites;
#[cfg(unix)]
mod supervisor;
#[cfg(unix)]
mod web;

#[cfg(unix)]
use config::HostConfig;
#[cfg(unix)]
use paths::HostPaths;
#[cfg(unix)]
use runner::RunEnv;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use supervisor::{log, Supervisor};

#[cfg(unix)]
const HELP: &str = "\
proto-host — хост модулей-бэкендов.
  protohost run                                   запуск (так стартует служба)
  protohost init --domain <домен> [--public-port 8443] [--new-key]
  protohost admin-key --new                       новый админ-ключ (старый сразу перестанет действовать)
  protohost api                                   мост к админ-API для ph через ssh (stdin/stdout)
  protohost caddy-config                          записать caddy.json по текущим модулям
  protohost version
Данные: PROTOHOST_ROOT (по умолчанию /var/lib/proto-host).
";

#[cfg(not(unix))]
fn main() {
    eprintln!("protohost работает только на Linux (на ПК нужен только ph)");
    std::process::exit(1);
}

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = HostPaths::from_env();
    let command = args.first().map(String::as_str).unwrap_or("run");
    let code = match command {
        "run" => run(paths),
        "init" => init(&paths, &args),
        "admin-key" => admin_key(&paths, &args),
        "api" => bridge::run(&paths),
        "caddy-config" => caddy_config(&paths),
        "version" | "--version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            print!("{HELP}");
            1
        }
    };
    std::process::exit(code);
}

#[cfg(unix)]
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).map(String::as_str)
}

#[cfg(unix)]
fn load_config(paths: &HostPaths) -> Option<HostConfig> {
    match files::read_json::<HostConfig>(&paths.config()) {
        Ok(Some(c)) if !c.domain.is_empty() => Some(c),
        Ok(_) => None,
        Err(e) => {
            eprintln!("{e}");
            None
        }
    }
}

#[cfg(unix)]
fn init(paths: &HostPaths, args: &[String]) -> i32 {
    let Some(domain) = option(args, "--domain").map(|d| d.trim().to_lowercase()).filter(|d| !d.is_empty()) else {
        eprintln!("Укажите домен: protohost init --domain api.example.com");
        return 1;
    };
    if let Err(e) = paths.ensure_base() {
        eprintln!("{}: {e}", paths.root.display());
        return 1;
    }
    // испорченный файл не заменяется настройками по умолчанию: пропали бы ключ, порт и копии бэкапов
    let mut c = match files::read_json::<HostConfig>(&paths.config()) {
        Ok(c) => c.unwrap_or_default(),
        Err(e) => {
            eprintln!("{e}\nФайл не изменён: исправьте его или уберите, если настройки не нужны.");
            return 1;
        }
    };
    c.domain = domain;
    if let Some(p) = option(args, "--public-port") {
        match p.parse() {
            Ok(p) => c.public_port = p,
            Err(_) => {
                eprintln!("--public-port: нужен номер порта");
                return 1;
            }
        }
    }
    let mut key = None;
    if c.admin_key_hash.is_empty() || args.iter().any(|a| a == "--new-key") {
        let k = config::generate_admin_key();
        c.admin_key_hash = config::hash_admin_key(&k);
        key = Some(k);
    }
    if let Err(e) = files::write_json(&paths.config(), &c, 0o600) {
        eprintln!("{}: {e}", paths.config().display());
        return 1;
    }
    println!("Настройки: {}", paths.config().display());
    println!("Адрес: {}", c.public_url());
    match key {
        Some(k) => println!("ADMIN_KEY={k}"),
        None => println!("Админ-ключ не менялся (новый: protohost admin-key --new)."),
    }
    0
}

#[cfg(unix)]
fn admin_key(paths: &HostPaths, args: &[String]) -> i32 {
    if !args.iter().any(|a| a == "--new") {
        println!("Ключ хранится только в виде хеша и показать его нельзя. Новый ключ: protohost admin-key --new");
        return 1;
    }
    let Some(mut c) = load_config(paths) else {
        eprintln!("Хост не настроен: protohost init --domain <домен>");
        return 2;
    };
    let k = config::generate_admin_key();
    c.admin_key_hash = config::hash_admin_key(&k);
    if let Err(e) = files::write_json(&paths.config(), &c, 0o600) {
        eprintln!("{e}");
        return 1;
    }
    println!("ADMIN_KEY={k}");
    println!("Старый ключ больше не действует. На ПК: ph login {} <ключ>", c.public_url());
    0
}

/// caddy.json по текущему состоянию модулей — для первого запуска Caddy из установщика.
#[cfg(unix)]
fn caddy_config(paths: &HostPaths) -> i32 {
    let Some(c) = load_config(paths) else {
        eprintln!("Хост не настроен: protohost init --domain <домен>");
        return 2;
    };
    let env = Arc::new(RunEnv {
        paths: paths.clone(),
        config: Arc::new(c),
        isolate: false,
        cgroups: None,
        stopping: Default::default(),
    });
    let sup = Supervisor::new(env);
    sup.load_without_start();
    let config = sup.caddy_config();
    match files::write_json(&paths.caddy_config(), &config, 0o644) {
        Ok(()) => {
            println!("{}", paths.caddy_config().display());
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(unix)]
fn run(paths: HostPaths) -> i32 {
    let Some(config) = load_config(&paths) else {
        eprintln!("Хост не настроен: нет {}. Выполните: protohost init --domain <домен>", paths.config().display());
        return 2;
    };
    if let Err(e) = paths.ensure_base() {
        eprintln!("{}: {e}", paths.root.display());
        return 1;
    }
    // остатки прерванных загрузок и снимков; только здесь: `init` запускают и при работающем хосте
    if let Ok(rd) = std::fs::read_dir(paths.incoming()) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                files::remove_dir_quiet(&e.path());
            } else {
                files::remove_file_quiet(&e.path());
            }
        }
    }
    let root = isolation::is_root();
    let isolate = config.isolate && root;
    if config.isolate && !root {
        log("хост запущен не от root: модули работают от пользователя хоста");
    }
    if isolate {
        if let Err(e) = paths.secure_base() {
            eprintln!("права папок хоста: {e}");
            return 1;
        }
    }
    let cgroups = if root {
        match cgroup::Cgroups::init() {
            Ok(c) => Some(c),
            Err(e) => {
                log(&format!("лимит памяти — замером, без cgroup: {e}"));
                None
            }
        }
    } else {
        None
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tokio: {e}");
            return 1;
        }
    };
    let config = Arc::new(config);
    let code = runtime.block_on(async move {
        let env = Arc::new(RunEnv {
            paths: paths.clone(),
            config: config.clone(),
            isolate,
            cgroups,
            stopping: Default::default(),
        });
        let sup = Supervisor::new(env);
        let shutdown = Arc::new(tokio::sync::Notify::new());
        let app = Arc::new(admin::App {
            sup: sup.clone(),
            shutdown: shutdown.clone(),
            big_plans: tokio::sync::Semaphore::new(4),
            planning: Default::default(),
        });

        // админ-сокет: только владелец (root)
        let socket = paths.admin_socket();
        let _ = std::fs::remove_file(&socket);
        let unix = match tokio::net::UnixListener::bind(&socket) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{}: {e}", socket.display());
                return 1;
            }
        };
        let _ = files::chmod(&socket, 0o600);
        let tcp = match tokio::net::TcpListener::bind(("127.0.0.1", config.listen_port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("127.0.0.1:{}: {e}", config.listen_port);
                return 1;
            }
        };

        if let Err(e) = sup.start_all().await {
            eprintln!("модули: {e}");
            return 1;
        }
        tokio::spawn(sup.clone().caddy_loop());
        tokio::spawn(backup::nightly_loop(sup.clone()));
        {
            let sup = sup.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
                loop {
                    tick.tick().await;
                    sup.check_memory();
                }
            });
        }
        let trusted = app.clone();
        tokio::spawn(web::serve_unix(unix, Arc::new(move |req| Box::pin(trusted.clone().handle(req, true)))));
        let public = app.clone();
        tokio::spawn(web::serve_tcp(tcp, Arc::new(move |req| Box::pin(public.clone().handle(req, false)))));
        log(&format!(
            "proto-host {}: модулей {}, адрес {}, изоляция {}, cgroup {}",
            env!("CARGO_PKG_VERSION"),
            sup.snapshot().len(),
            config.public_url(),
            if isolate { "да" } else { "нет" },
            if sup.env.cgroups.is_some() { "да" } else { "нет" }
        ));

        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = term.recv() => log("получен SIGTERM — остановка"),
            _ = tokio::signal::ctrl_c() => log("остановка"),
            _ = shutdown.notified() => log("перезапуск после самообновления"),
        }
        sup.stop_all().await;
        let _ = std::fs::remove_file(&socket);
        0
    });
    // копия бэкапа на другой сервер может висеть долго — выход её не ждёт
    runtime.shutdown_timeout(std::time::Duration::from_secs(5));
    code
}
