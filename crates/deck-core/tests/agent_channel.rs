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

    let mut config = DeckConfig::load(&dir.join("deck.json")).unwrap();
    config.upsert(Server { name: "s1".into(), host: "203.0.113.5".into(), ..Default::default() });
    config.save().unwrap();

    let answer = Arc::new(Answer { yes: AtomicBool::new(false), asked: AtomicUsize::new(0) });
    let watch = Arc::new(Watch::default());
    let agent = Agent {
        config_path: config.path.clone(),
        ph: "/bin/echo".into(),
        confirm: answer.clone(),
        observer: Some(watch.clone()),
    };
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

    // свой рецепт: скрипт через stdin, аргументы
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
    let (code, out, _, _) = call(&client, "recipe", &["s1", "hello", "мир"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("рецепт мир") && out.contains("RESULT=ok"));

    let (code, _, reason, _) = call(&client, "exec", &["nope", "true"]);
    assert_eq!((code, reason.as_deref()), (2, Some("bad-request")));

    // проверочный набор протокола efc
    for r in efc_core::check::run(&channel) {
        assert!(r.ok, "efc check «{}»: {}", r.name, r.detail);
    }

    server.stop(std::time::Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}
