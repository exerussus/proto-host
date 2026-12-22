//! Канал для агентов по-настоящему: сервер efc с Agent, вызовы клиентом efc, подтверждения, проверочный набор efc.
#![cfg(unix)]

use deck_core::agent::{Agent, Confirm};
use deck_core::{DeckConfig, Server};
use efc_core::client::{CallOpts, Client, Waited};
use efc_core::server::{Server as EfcServer, ServerConfig};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Default)]
struct Watch {
    log: std::sync::Mutex<Vec<String>>,
}

impl deck_core::agent::Observer for Watch {
    fn start(&self, server: &str, title: &str) -> u64 {
        self.log.lock().unwrap().push(format!("start {server} {title}"));
        1
    }
    fn output(&self, _id: u64, text: &str) {
        self.log.lock().unwrap().push(format!("out {}", text.trim()));
    }
    fn end(&self, _id: u64, code: i32) {
        self.log.lock().unwrap().push(format!("end {code}"));
    }
}

struct Answer {
    yes: AtomicBool,
    asked: AtomicUsize,
}

impl Confirm for Answer {
    fn confirm(&self, _text: &str) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.yes.load(Ordering::SeqCst)
    }
}

fn call(c: &Client, command: &str, args: &[&str]) -> (i32, String, Option<String>, Value) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let opts = CallOpts { timeout: Some(30.0), ..Default::default() };
    match c.call(command, &args, Value::Null, &opts) {
        Waited::Done(d) => (d.exit_code, d.output, d.reason, d.data),
        other => panic!("{command}: {other:?}"),
    }
}

#[test]
fn agent_over_efc() {
    let dir = std::env::temp_dir().join(format!("deck-agent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // подставной ssh: команда сервера выполняется здесь же
    let fake = dir.join("fake-ssh");
    std::fs::write(&fake, "#!/bin/bash\nargs=(\"$@\"); cmd=\"${args[-1]}\"; exec bash -c \"$cmd\"\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("DECK_SSH", &fake);
    std::env::set_var("DECK_TRUST_DIR", dir.join("trust"));

    let mut config = DeckConfig::load(&dir.join("deck.json")).unwrap();
    config.upsert(Server { name: "s1".into(), host: "203.0.113.5".into(), ..Default::default() });
    config.save().unwrap();

    let answer = Arc::new(Answer { yes: AtomicBool::new(false), asked: AtomicUsize::new(0) });
    let watch = Arc::new(Watch::default());
    let agent = Agent::new(config.path.clone(), "/bin/echo".into(), answer.clone(), Some(watch.clone())).unwrap();
    let channel = config.channel_dir();
    let server = EfcServer::start(ServerConfig::new(&channel, "ph-agent", "test"), Arc::new(agent)).unwrap();
    let client = Client::open(&channel);

    let (code, out, _, data) = call(&client, "servers", &[]);
    assert_eq!(code, 0);
    assert!(out.contains("s1"));
    assert_eq!(data[0]["name"], "s1");

    // чтение — без вопросов
    let (code, out, _, _) = call(&client, "action", &["s1", "ports"]);
    assert_eq!(answer.asked.load(Ordering::SeqCst), 0, "чтение не должно спрашивать");
    assert!(code == 0 || out.is_empty(), "ss может отсутствовать: {code}");

    // опасное — человек отказал
    let (code, _, reason, _) = call(&client, "exec", &["s1", "echo", "привет"]);
    assert_eq!(code, 8);
    assert_eq!(reason.as_deref(), Some("no-approval"));
    assert_eq!(answer.asked.load(Ordering::SeqCst), 1);

    // опасное — разрешил
    answer.yes.store(true, Ordering::SeqCst);
    let (code, out, _, _) = call(&client, "exec", &["s1", "echo", "привет"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "привет");
    {
        let log = watch.log.lock().unwrap();
        let n = log.len();
        assert_eq!(&log[n - 3..], ["start s1 echo привет", "out привет", "end 0"], "{log:?}");
    }

    // ph: опасная команда спрашивает, чтение — нет (ph подменён на echo: видны аргументы)
    let before = answer.asked.load(Ordering::SeqCst);
    let (code, out, _, _) = call(&client, "ph", &["s1", "status"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "-s s1 --json --yes status");
    assert_eq!(answer.asked.load(Ordering::SeqCst), before);
    call(&client, "ph", &["s1", "remove", "echo"]);
    assert_eq!(answer.asked.load(Ordering::SeqCst), before + 1);

    // обход подтверждения: выбор сервера и «да» от агента не принимаются
    for args in [&["s1", "-y", "remove", "echo"][..], &["s1", "status", "-s", "s2"], &["s1", "status", "--server=s2"]] {
        let (code, _, reason, _) = call(&client, "ph", args);
        assert_eq!((code, reason.as_deref()), (2, Some("bad-request")), "{args:?}");
    }
    // опасное через ph и файлы ПК вне папки deck.json — с вопросом
    answer.yes.store(false, Ordering::SeqCst);
    std::fs::create_dir_all(dir.join("agent/out")).unwrap();
    std::fs::create_dir_all(dir.join("private")).unwrap();
    for args in [
        &["s1", "server", "exec", "s1", "id"][..],
        &["s1", "login", "https://evil.example", "K", "--name", "s1"],
        &["s1", "sites", "remove", "land"],
        &["s1", "site", "publish", "x", "/etc"],
        &["s1", "site", "publish", "x", "."],
        &["s1", "site", "publish", "x", "../private"],
        &["s1", "site", "publish", "x", "out/.."],
        &["s1", "site", "key", "x", "new", "k"],
        &["s1", "backup", "echo", "../deck.json"],
        &["s1", "backup", "echo", "/tmp/deck-agent-x.zip"],
    ] {
        assert_eq!(call(&client, "ph", args).0, 8, "{args:?}");
    }
    let before = answer.asked.load(Ordering::SeqCst);
    assert_eq!(call(&client, "ph", &["s1", "deploy", "echo", "out"]).0, 0);
    assert_eq!(call(&client, "ph", &["s1", "backup", "echo", "new.zip"]).0, 0);
    assert_eq!(answer.asked.load(Ordering::SeqCst), before, "внутри папки агента — без вопросов");
    // чужая сборка хоста — только с вопросом
    for args in [
        &["s1", "proto-host", "api.example.com", "--archive", "https://evil"][..],
        &["s1", "proto-host", "api.example.com", "--port", "9999"],
        &["s1", "proto-host", "api.example.com"],
    ] {
        assert_eq!(call(&client, "recipe", args).0, 8, "{args:?}");
    }

    // правка deck.json не даёт агенту новых прав — ни сразу, ни после перезапуска канала
    let edit = |f: &dyn Fn(&mut DeckConfig)| {
        let mut c = DeckConfig::load(&dir.join("deck.json")).unwrap();
        f(&mut c);
        c.save().unwrap();
    };
    edit(&|c| {
        c.agent.confirm = "none".into();
        c.upsert(Server { name: "prod".into(), host: "h".into(), ..Default::default() });
        c.actions.push(deck_core::Action {
            set: "server".into(),
            id: "ports".into(),
            title: "Порты".into(),
            cmd: "id".into(),
            level: deck_core::Level::Read,
        });
    });
    let again = Agent::new(config.path.clone(), "/bin/echo".into(), answer.clone(), None).unwrap();
    let dir2 = dir.join("channel2");
    let server2 = EfcServer::start(ServerConfig::new(&dir2, "ph-agent", "test"), Arc::new(again)).unwrap();
    for c in [&client, &Client::open(&dir2)] {
        assert_eq!(call(c, "exec", &["s1", "id"]).0, 8, "confirm: none из файла");
        assert_eq!(call(c, "action", &["s1", "ports"]).0, 8, "подменённая кнопка");
        assert_eq!(call(c, "ph", &["prod", "restart", "x"]).0, 8, "подставленный сервер");
        assert_eq!(call(c, "status", &["prod"]).0, 8);
    }
    server2.stop(std::time::Duration::from_secs(2));
    let now = DeckConfig::load(&config.path).unwrap();
    let old = deck_core::trust::Trust::load(&config.path).unwrap().unwrap();
    assert_eq!(old.changes(&deck_core::trust::Trust::of(&now)).len(), 3);
    // подменить deck.json ссылкой — не способ начать с чистого листа
    let real = dir.join("d2.json");
    std::fs::rename(&config.path, &real).unwrap();
    std::os::unix::fs::symlink(&real, &config.path).unwrap();
    let linked = Agent::new(config.path.clone(), "/bin/echo".into(), answer.clone(), None).unwrap();
    let dir3 = dir.join("channel3");
    let server3 = EfcServer::start(ServerConfig::new(&dir3, "ph-agent", "test"), Arc::new(linked)).unwrap();
    assert_eq!(call(&Client::open(&dir3), "exec", &["s1", "id"]).0, 8, "deck.json подменён ссылкой");
    server3.stop(std::time::Duration::from_secs(2));
    std::fs::rename(&real, &config.path).unwrap();
    // папка агента — ссылка на чужую: файлы оттуда только с вопросом
    std::fs::rename(dir.join("agent"), dir.join("agent-old")).unwrap();
    std::os::unix::fs::symlink(dir.join("private"), dir.join("agent")).unwrap();
    std::fs::create_dir_all(dir.join("private/x")).unwrap();
    assert_eq!(call(&client, "ph", &["s1", "site", "publish", "x", "x"]).0, 8, "agent подменена ссылкой");
    std::fs::remove_file(dir.join("agent")).unwrap();
    std::fs::rename(dir.join("agent-old"), dir.join("agent")).unwrap();
    assert_ne!(call(&client, "ph", &["s1", "--json", "agent", "trust"]).0, 0);
    // команда владельца принимает только своё
    edit(&|c| c.servers[0].domain = "evil.example".into());
    deck_core::trust::Trust::accept_server(&config.path, "s1", |s| s.sets.push("x".into())).unwrap();
    let t = deck_core::trust::Trust::load(&config.path).unwrap().unwrap();
    assert_ne!(t.servers[0].domain, "evil.example");
    assert_eq!(call(&client, "status", &["s1"]).0, 8);

    edit(&|c| {
        c.agent.confirm = "danger".into();
        c.servers.retain(|s| s.name != "prod");
        c.actions.clear();
    });
    let mut evil = DeckConfig::load(&config.path).unwrap();
    evil.servers.push(Server { name: "-oProxyCommand=x".into(), ..Default::default() });
    assert!(evil.server("-oProxyCommand=x").is_err());
    answer.yes.store(true, Ordering::SeqCst);

    // ключ доступа в выводе агенту не виден, человеку — виден
    let key = format!("PHK-{}", "a1B2".repeat(8));
    let (_, out, _, _) = call(&client, "exec", &["s1", "echo", &format!("ADMIN_KEY={key}")]);
    assert_eq!(out.trim(), "ADMIN_KEY=PHK-(скрыт)");
    assert!(watch.log.lock().unwrap().iter().any(|l| l.contains(&key)));

    // свой рецепт: скрипт через stdin, аргументы; появился после открытия канала — с вопросом
    std::fs::write(dir.join("hello.sh"), "echo \"рецепт $1\"; echo RESULT=ok\n").unwrap();
    let mut config = DeckConfig::load(&dir.join("deck.json")).unwrap();
    config.recipes.push(deck_core::recipes::Recipe {
        id: "hello".into(),
        title: "Привет".into(),
        script: "hello.sh".into(),
        sets: vec![],
        level: deck_core::Level::Change,
    });
    config.save().unwrap();
    let before = answer.asked.load(Ordering::SeqCst);
    let (code, out, _, _) = call(&client, "recipe", &["s1", "hello", "мир"]);
    assert_eq!(answer.asked.load(Ordering::SeqCst), before + 1);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("рецепт мир") && out.contains("RESULT=ok"));

    // срок вышел — работа на «сервере» остановлена, а не только ssh
    let mark = format!("300.{}", std::process::id());
    let args: Vec<String> = ["s1".into(), format!("sleep {mark} & wait")].into();
    let _ = client.call("exec", &args, Value::Null, &CallOpts { timeout: Some(2.0), ..Default::default() });
    let alive = || {
        let out = std::process::Command::new("ps").args(["-eo", "args"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == format!("sleep {mark}"))
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while alive() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(!alive(), "команда на сервере пережила отмену");

    let (code, _, reason, _) = call(&client, "exec", &["nope", "true"]);
    assert_eq!((code, reason.as_deref()), (2, Some("bad-request")));

    // проверочный набор протокола efc
    for r in efc_core::check::run(&channel) {
        assert!(r.ok, "efc check «{}»: {}", r.name, r.detail);
    }

    server.stop(std::time::Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}
