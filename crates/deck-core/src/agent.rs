//! Канал efc для агентов: серверы, кнопки, ph и команды на сервере. Что опасно (по уровню и настройке
//! `agent.confirm` в deck.json) — только с подтверждения человека: вызов ждёт (`ЖДЁТ` в efc diag), человек
//! отвечает в окне Deck или в консоли `ph agent serve`.

// Outcome как ошибка — естественная форма для efc; читалка вывода — замыкание с потоком
#![allow(clippy::result_large_err, clippy::type_complexity)]

use crate::actions::{self, Action, Level};
use crate::config::DeckConfig;
use crate::output::{hide_secrets, visible, Chunks};
use crate::trust::Trust;
use crate::{recipes, ssh};
use efc_core::model::{CommandInfo, Op};
use efc_core::server::{Ctx, Handler, Outcome};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Кто отвечает на «разрешить?». `false` — отказ. Текст уже безопасен для показа: управляющие символы видны.
pub trait Confirm: Send + Sync {
    fn confirm(&self, text: &str) -> bool;

    /// То же, но вопрос снимается, когда `cancelled` становится истиной (агент отменил вызов или вышел срок).
    fn confirm_until(&self, text: &str, cancelled: &dyn Fn() -> bool) -> bool {
        let _ = cancelled;
        self.confirm(text)
    }
}

/// Кто показывает работу агента человеку (Deck — вкладкой терминала сервера).
pub trait Observer: Send + Sync {
    /// Начало команды на сервере; возвращает номер для вывода и конца.
    fn start(&self, server: &str, title: &str) -> u64;
    fn output(&self, id: u64, text: &str);
    fn end(&self, id: u64, code: i32);
}

pub struct Agent {
    config_path: PathBuf,
    /// Программа ph (для `ph …` от имени агента).
    ph: PathBuf,
    confirm: Arc<dyn Confirm>,
    observer: Option<Arc<dyn Observer>>,
}

/// Папка рядом с deck.json, файлы из которой агент берёт и куда кладёт без вопроса. Относительные пути — от неё.
pub const FILES_DIR: &str = "agent";

/// Пометка в вопросе о том, чего владелец ещё не видел.
const CHANGED: &str =
    " [ВНИМАНИЕ: в deck.json это изменено после вашего разрешения; принять изменения — ph agent trust]";

/// Строже — больше: `none` < `danger` < `change`. Незнакомое значение — как `danger`.
fn strictness(policy: &str) -> u8 {
    match policy {
        "none" => 0,
        "change" => 2,
        _ => 1,
    }
}

/// Запуск без окна консоли (Windows): окно Deck не мигает чёрными окнами при каждом вызове агента.
pub fn hide_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Уровень команды ph по её аргументам. Известное перечислено явно; всё остальное (вход на другой сервер, смена
/// профилей, `server …`, незнакомые ключи) — опасное.
pub fn ph_level(args: &[String]) -> Level {
    let a: Vec<&str> = args.iter().map(String::as_str).filter(|x| *x != "--json").collect();
    let plain = |v: &[&str]| v.iter().all(|x| !x.starts_with('-'));
    let read = match a.as_slice() {
        ["status" | "version" | "profiles" | "servers"] => true,
        ["logs" | "backups" | "secret" | "domain", id] => plain(&[id]),
        ["logs", id, n] => plain(&[id, n]),
        ["site" | "sites", "list"] | ["sites"] => true,
        ["site" | "sites", "status" | "domain" | "alias" | "route" | "key", id] => plain(&[id]),
        ["server" | "servers", "list"] => true,
        ["server" | "servers", "actions", name] => plain(&[name]),
        _ => false,
    };
    if read {
        return Level::Read;
    }
    let change = match a.as_slice() {
        ["on" | "off" | "restart" | "rollback" | "backup", id] => plain(&[id]),
        ["deploy" | "backup", id, path] => plain(&[id, path]),
        ["secret", id, pairs @ ..] => plain(&[id]) && plain(pairs) && pairs.iter().all(|p| p.contains('=')),
        ["domain", id, d] | ["domain", id, "--remove", d] => plain(&[id, d]),
        ["site" | "sites", "publish", rest @ ..] => {
            let rest: Vec<&str> = rest.iter().copied().filter(|x| *x != "--add").collect();
            rest.len() == 2 && plain(&rest)
        }
        ["site" | "sites", "rollback" | "download", id] => plain(&[id]),
        ["site" | "sites", "rollback" | "download", id, x] => plain(&[id, x]),
        ["site" | "sites", "domain" | "alias", id, d]
        | ["site" | "sites", "domain" | "alias", id, "--remove", d]
        | ["site" | "sites", "route", id, d, "--remove"] => plain(&[id, d]),
        ["site" | "sites", "route", id, path, module] => plain(&[id, path, module]),
        // новый ключ — доступ к сайту в обход канала, поэтому он не здесь
        ["site" | "sites", "key", id, "revoke", name] => plain(&[id, name]),
        _ => false,
    };
    if change {
        Level::Change
    } else {
        Level::Danger
    }
}

/// Файлы этого ПК, которые затронет команда: (путь, ph в него пишет).
fn local_paths(args: &[String]) -> Vec<(&str, bool)> {
    let a: Vec<&str> = args.iter().map(String::as_str).filter(|x| *x != "--json" && *x != "--add").collect();
    match a.as_slice() {
        ["deploy", _, p] | ["site" | "sites", "publish", _, p] => vec![(p, false)],
        ["backup", _, p] | ["site" | "sites", "download", _, p] => vec![(p, true)],
        _ => vec![],
    }
}

/// Путь строго внутри папки `root` (по ссылкам, с учётом `..`); для записи — ещё и новый файл в существующей папке.
fn inside(root: &Path, path: &str, write: bool) -> bool {
    // сетевой путь Windows не трогать даже проверкой: обращение к чужому серверу выдало бы ему учётные данные
    if path.len() > 1 && path.bytes().take(2).all(|c| matches!(c, b'/' | b'\\')) {
        return false;
    }
    let Ok(root) = root.canonicalize() else { return false };
    let full = root.join(path);
    if !write {
        return full.canonicalize().is_ok_and(|p| p.starts_with(&root) && p != root);
    }
    let Some(parent) = full.parent() else { return false };
    let ends_with_name = matches!(full.components().next_back(), Some(Component::Normal(_)));
    ends_with_name && full.symlink_metadata().is_err() && parent.canonicalize().is_ok_and(|p| p.starts_with(&root))
}

/// Ключи, которыми ph выбирает сервер и отвечает «да»: их ставит канал, а не агент.
fn reserved_flag(args: &[String]) -> Option<&String> {
    args.iter().find(|a| {
        matches!(a.as_str(), "-s" | "--server" | "-y" | "--yes") || a.starts_with("--server=") || a.starts_with("-s=")
    })
}

/// Аргументы одной строкой, как их понял бы человек: с пробелами и особыми символами — в кавычках.
fn show_args(args: &[String]) -> String {
    let simple = |a: &str| !a.is_empty() && a.chars().all(|c| c.is_alphanumeric() || "-_./:=,@+\\".contains(c));
    args.iter().map(|a| if simple(a) { a.clone() } else { recipes::shell_quote(a) }).collect::<Vec<_>>().join(" ")
}

pub fn needs_confirm(level: Level, policy: &str) -> bool {
    match policy {
        "none" => false,
        "change" => level != Level::Read,
        _ => level == Level::Danger,
    }
}

impl Agent {
    pub fn new(
        config_path: PathBuf,
        ph: PathBuf,
        confirm: Arc<dyn Confirm>,
        observer: Option<Arc<dyn Observer>>,
    ) -> Result<Agent, String> {
        let config = DeckConfig::load(&config_path)?;
        if matches!(Trust::load(&config_path), Ok(None)) {
            Trust::first(&config)?;
        }
        if config.dir().is_dir() {
            let _ = std::fs::create_dir(config.dir().join(FILES_DIR));
        }
        Ok(Agent { config_path, ph, confirm, observer })
    }

    /// Разрешённое владельцем; не читается — не разрешено ничего.
    fn trust(&self) -> Trust {
        Trust::load(&self.config_path).ok().flatten().unwrap_or_else(Trust::nothing)
    }

    fn config(&self) -> Result<DeckConfig, String> {
        DeckConfig::load(&self.config_path)
    }

    /// Политика — разрешённая владельцем; deck.json может её только ужесточить.
    fn policy(&self) -> String {
        let trusted = self.trust().confirm;
        match self.config() {
            Ok(c) if strictness(&c.agent.confirm) > strictness(&trusted) => c.agent.confirm,
            _ => trusted,
        }
    }

    fn gate(&self, ctx: &Ctx, level: Level, what: &str) -> Result<(), Outcome> {
        if !needs_confirm(level, &self.policy()) {
            return Ok(());
        }
        let what = visible(what);
        ctx.ask_human(&format!("Разрешить агенту: {what}?"));
        let ok = self.confirm.confirm_until(&what, &|| ctx.cancelled());
        ctx.resume();
        if ctx.cancelled() {
            Err(Outcome::cancelled())
        } else if ok {
            Ok(())
        } else {
            Err(Outcome::fail(8, "человек не разрешил", Some("no-approval")))
        }
    }

    /// Кнопка с учётом того, что видел владелец: новая, изменённая или убранная своя — опасная.
    fn action_changed(&self, config: &DeckConfig, a: &Action) -> bool {
        let find = |list: &[Action]| list.iter().rfind(|x| x.set == a.set && x.id == a.id).cloned();
        find(&config.actions) != find(&self.trust().actions)
    }

    fn recipe_changed(&self, config: &DeckConfig, r: &recipes::Recipe, text: &str) -> bool {
        let trust = self.trust();
        let find = |list: &[recipes::Recipe]| list.iter().rfind(|x| x.id == r.id).cloned();
        find(&config.recipes) != find(&trust.recipes)
            || (!r.script.is_empty() && trust.scripts.get(&r.id).map(String::as_str) != Some(text))
    }

    /// Уровень рецепта. Установщику агент сам может дать только прежний домен: чужая сборка (`--archive`), другой
    /// адрес или порт хоста — с подтверждения.
    fn recipe_level(r: &recipes::Recipe, args: &[String], s: &crate::Server) -> Level {
        let installer = r.id == "proto-host" && r.script.is_empty();
        if installer && !matches!(args, [d] if !s.domain.is_empty() && *d == s.domain) {
            return Level::Danger;
        }
        r.level
    }

    fn run_inner(&self, ctx: &Ctx, op: &Op) -> Result<Outcome, Outcome> {
        let bad = |m: String| Outcome::fail(2, m, Some("bad-request"));
        let config = self.config().map_err(|e| Outcome::fail(1, e, None))?;
        let args = &op.args;
        let server = |i: usize| -> Result<crate::Server, Outcome> {
            let name = args.get(i).ok_or_else(|| bad("нужно имя сервера".into()))?;
            config.server(name).cloned().map_err(bad)
        };
        // сервер, которого владелец не видел (или видел другим), — всё, кроме чтения списка, с вопросом
        let known = |s: &crate::Server| self.trust().servers.iter().any(|x| x == s);
        let level_for = |s: &crate::Server, level: Level, changed: bool, what: String| {
            if changed || !known(s) {
                (Level::Danger, what + CHANGED)
            } else {
                (level, what)
            }
        };
        match op.command.as_str() {
            "servers" => {
                let list: Vec<Value> = config
                    .servers
                    .iter()
                    .map(|s| json!({ "name": s.name, "host": s.host, "domain": s.domain, "sets": s.sets, "note": s.note }))
                    .collect();
                let text = config
                    .servers
                    .iter()
                    .map(|s| format!("{}  {}  {}", s.name, s.host, s.domain))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(Outcome::ok(text + "\n").with_data(Value::Array(list)))
            }
            "actions" => {
                let s = server(0)?;
                let list = actions::for_server(&config, &s);
                let text = list
                    .iter()
                    .map(|a| format!("{:<14} {:<7} {}", a.id, level_name(a.level), a.title))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(Outcome::ok(text + "\n").with_data(serde_json::to_value(&list).unwrap_or_default()))
            }
            "action" => {
                let s = server(0)?;
                let id = args.get(1).ok_or_else(|| bad("action <сервер> <кнопка>".into()))?;
                let a = actions::for_server(&config, &s)
                    .into_iter()
                    .find(|a| &a.id == id)
                    .ok_or_else(|| bad(format!("нет кнопки «{id}»")))?;
                let what = format!("{} на {}: {}", a.title, s.name, a.cmd);
                let (level, what) = level_for(&s, a.level, self.action_changed(&config, &a), what);
                self.gate(ctx, level, &what)?;
                Ok(self.remote(ctx, &s.name, &a.title, &a.cmd, None))
            }
            "exec" => {
                let s = server(0)?;
                if args.len() < 2 {
                    return Err(bad("exec <сервер> <команда…>".into()));
                }
                let cmd = args[1..].join(" ");
                let (level, what) =
                    level_for(&s, Level::Danger, false, format!("команда на {} от root: {cmd}", s.name));
                self.gate(ctx, level, &what)?;
                Ok(self.remote(ctx, &s.name, &cmd, &cmd, None))
            }
            "ph" => {
                let s = server(0)?;
                let rest: Vec<String> = args[1..].to_vec();
                if rest.is_empty() {
                    return Err(bad("ph <сервер> <команда ph…>".into()));
                }
                if let Some(f) = reserved_flag(&rest) {
                    return Err(bad(format!("{f}: сервер — первый аргумент команды ph, подтверждает человек")));
                }
                if rest.iter().find(|a| !a.starts_with('-')).is_some_and(|a| a == "agent") {
                    return Err(bad("ph agent — только для владельца".into()));
                }
                let files = config.dir().join(FILES_DIR);
                // саму папку могли подменить ссылкой на чужую
                let own = match (config.dir().canonicalize(), files.canonicalize()) {
                    (Ok(dir), Ok(files)) => files == dir.join(FILES_DIR),
                    _ => false,
                };
                let mut level = ph_level(&rest);
                let outside = local_paths(&rest).into_iter().find(|(p, write)| !own || !inside(&files, p, *write));
                let mut what = format!("ph {} на {}", show_args(&rest), s.name);
                if let Some((p, write)) = outside {
                    level = Level::Danger;
                    what.push_str(&if write {
                        format!(" (запись на этот ПК: «{p}» — вне папки {FILES_DIR} или уже есть)")
                    } else {
                        format!(" (читает с этого ПК «{p}» — вне папки {FILES_DIR})")
                    });
                }
                let (level, what) = level_for(&s, level, false, what);
                self.gate(ctx, level, &what)?;
                let mut cmd = Command::new(&self.ph);
                cmd.arg("-s").arg(&s.name).arg("--json").arg("--yes").args(&rest);
                // относительные пути — от той же папки, по которой их проверяли
                if let Some(dir) = [files, config.dir()].into_iter().find(|d| d.is_dir()) {
                    cmd.current_dir(dir);
                }
                let mut out = self.exec(ctx, &s.name, &format!("ph {}", show_args(&rest)), &mut cmd, None);
                if out.exit == 0 {
                    if let Ok(v) = serde_json::from_str::<Value>(&out.output) {
                        out.data = v;
                    }
                }
                Ok(out)
            }
            "status" => {
                let s = server(0)?;
                let (level, what) = level_for(&s, Level::Read, false, format!("ph status на {}", s.name));
                self.gate(ctx, level, &what)?;
                let mut cmd = Command::new(&self.ph);
                cmd.args(["-s", &s.name, "--json", "status"]);
                let mut out = self.exec(ctx, &s.name, "ph status", &mut cmd, None);
                if let Ok(v) = serde_json::from_str::<Value>(&out.output) {
                    out.data = v;
                }
                Ok(out)
            }
            "recipe" => {
                let s = server(0)?;
                let id = args.get(1).ok_or_else(|| bad("recipe <сервер> <рецепт> [аргументы…]".into()))?;
                let r = recipes::find(&config, id).map_err(bad)?;
                let (text, rargs) = recipes::script(&config, &r, &s, &args[2..]).map_err(bad)?;
                let mut what = format!("рецепт «{}» ({}) на {}", r.title, r.id, s.name);
                if !rargs.is_empty() {
                    what.push_str(&format!(", аргументы: {}", show_args(&rargs)));
                }
                let changed = self.recipe_changed(&config, &r, &text);
                let (level, what) = level_for(&s, Self::recipe_level(&r, &rargs, &s), changed, what);
                self.gate(ctx, level, &what)?;
                let remote = recipes::remote_command(&rargs);
                let out = self.remote(ctx, &s.name, &r.title, &remote, Some(recipes::payload(&text)));
                if out.exit == 0 && !recipes::succeeded(&r, &out.output) {
                    let m = format!("рецепт «{}» не дошёл до конца: нет строки RESULT", r.title);
                    return Ok(Outcome::fail(1, m, None).with_output(out.output));
                }
                Ok(out)
            }
            other => Err(Outcome::fail(3, format!("нет команды «{other}»"), Some("unknown-command"))),
        }
    }

    /// Команда на сервере. Отмена останавливает и её, а не только ssh на этом ПК.
    fn remote(&self, ctx: &Ctx, server: &str, title: &str, command: &str, stdin: Option<Vec<u8>>) -> Outcome {
        let job = ssh::RemoteJob::new(command);
        let mut cmd = Command::new(ssh::ssh_program());
        cmd.args(ssh::batch_args(server, &job.command));
        let out = self.exec(ctx, server, title, &mut cmd, stdin);
        if ctx.cancelled() {
            job.stop(server);
        }
        out
    }

    /// Запустить процесс без окна, писать вывод в лог вызова и наблюдателю, остановить по отмене.
    /// Ключи доступа агенту не показываются, человеку — показываются.
    fn exec(&self, ctx: &Ctx, server: &str, title: &str, cmd: &mut Command, stdin: Option<Vec<u8>>) -> Outcome {
        hide_window(cmd);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let watch = self.observer.clone().map(|o| {
            let id = o.start(server, &visible(title));
            (o, id)
        });
        let finish = |out: Outcome| {
            if let Some((o, id)) = &watch {
                o.end(*id, out.exit);
            }
            out
        };
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return finish(Outcome::fail(1, format!("не запустить: {e}"), None)),
        };
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = pipe.write_all(&data);
            });
        }
        let sink = ctx.log_sink();
        let observe = |w: Option<(Arc<dyn Observer>, u64)>| {
            move |t: &str| {
                if let Some((o, id)) = &w {
                    o.output(*id, t);
                }
            }
        };
        let out_rx = read_pipe(child.stdout.take(), observe(watch.clone()), sink);
        let err_rx = read_pipe(child.stderr.take(), observe(watch.clone()), |_: &str| {});
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if ctx.cancelled() => {
                    kill_tree(&mut child);
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break None,
            }
        };
        // после отмены вывод не ждём бесконечно: его может держать потомок убитого процесса
        let wait = if status.is_some() { ctx.remaining().max(Duration::from_secs(5)) } else { Duration::from_secs(3) };
        let until = Instant::now() + wait;
        let take = |rx: mpsc::Receiver<Vec<u8>>| {
            let left = until.saturating_duration_since(Instant::now());
            hide_secrets(&String::from_utf8_lossy(&rx.recv_timeout(left).unwrap_or_default()))
        };
        let output = take(out_rx);
        let error = take(err_rx);
        finish(match status {
            None => Outcome::cancelled().with_output(output),
            Some(s) if s.success() => Outcome::ok(output),
            Some(s) => {
                let e = error.trim().lines().last().unwrap_or("").to_string();
                let msg = if e.is_empty() { format!("код {}", s.code().unwrap_or(-1)) } else { e };
                Outcome::fail(1, msg, None).with_output(output)
            }
        })
    }
}

/// Читать вывод процесса в своём потоке: `human` получает всё сразу, `agent` — построчно и без ключей доступа.
/// В канал приходит весь вывод, когда он кончился.
fn read_pipe(
    pipe: Option<impl Read + Send + 'static>,
    human: impl Fn(&str) + Send + 'static,
    agent: impl Fn(&str) + Send + 'static,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let Some(mut pipe) = pipe else {
        let _ = tx.send(Vec::new());
        return rx;
    };
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let mut buf = [0u8; 8192];
        let mut chunks = Chunks::default();
        let mut held = String::new();
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
            let text = chunks.push(&buf[..n]);
            if !text.is_empty() {
                human(&text);
            }
            held.push_str(&text);
            // ключ может прийти двумя кусками, поэтому агенту — только целые строки
            let ready = held.rfind(['\n', '\r']).map(|i| i + 1).unwrap_or(0);
            let ready = if ready == 0 && held.len() > 16 * 1024 { held.len() } else { ready };
            if ready > 0 {
                agent(&hide_secrets(&held[..ready]));
                held.drain(..ready);
            }
        }
        let tail = chunks.finish();
        if !tail.is_empty() {
            human(&tail);
        }
        held.push_str(&tail);
        if !held.is_empty() {
            agent(&hide_secrets(&held));
        }
        let _ = tx.send(all);
    });
    rx
}

/// Остановить процесс вместе с запущенными им (ph держит внутри ещё и ssh).
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut kill = Command::new("taskkill");
        hide_window(&mut kill);
        let _ = kill.args(["/T", "/F", "/PID", &child.id().to_string()]).output();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]).output();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Read => "чтение",
        Level::Change => "изменение",
        Level::Danger => "ОПАСНО",
    }
}

impl Handler for Agent {
    fn commands(&self) -> Vec<CommandInfo> {
        vec![
            CommandInfo::new("servers", "Серверы из deck.json", "servers").read_only(),
            CommandInfo::new("status", "Хост proto-host и модули (ph status)", "status <сервер>").read_only(),
            CommandInfo::new("actions", "Кнопки сервера и их уровни", "actions <сервер>").read_only(),
            CommandInfo::new("action", "Нажать кнопку", "action <сервер> <кнопка>").long(),
            CommandInfo::new(
                "ph",
                "Команда ph на сервере (ответ JSON); опасные — с подтверждения",
                "ph <сервер> <команда ph…>",
            )
            .long(),
            CommandInfo::new(
                "exec",
                "Команда на сервере от root — только с подтверждения человека",
                "exec <сервер> <команда…>",
            )
            .long(),
            CommandInfo::new(
                "recipe",
                "Рецепт: base, proto-host <домен> [--port 443], ssh-harden или свой",
                "recipe <сервер> <рецепт> [аргументы…]",
            )
            .long(),
        ]
    }

    fn run(&self, ctx: &Ctx, op: &Op) -> Outcome {
        match self.run_inner(ctx, op) {
            Ok(o) | Err(o) => o,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn levels() {
        assert_eq!(ph_level(&s(&["status"])), Level::Read);
        assert_eq!(ph_level(&s(&["logs", "echo", "50"])), Level::Read);
        assert_eq!(ph_level(&s(&["secret", "echo"])), Level::Read);
        assert_eq!(ph_level(&s(&["secret", "echo", "A=1"])), Level::Change);
        assert_eq!(ph_level(&s(&["deploy", "echo", "out"])), Level::Change);
        assert_eq!(ph_level(&s(&["remove", "echo"])), Level::Danger);
        assert_eq!(ph_level(&s(&["site", "remove", "land"])), Level::Danger);
        assert_eq!(ph_level(&s(&["site", "status", "land"])), Level::Read);
        for danger in [
            &["server", "exec", "s1", "id"][..],
            &["server", "action", "s1", "reboot"],
            &["server", "config", "x"],
            &["sites", "remove", "land"],
            &["login", "https://x", "K", "--name", "s1"],
            &["connect", "s1", "root@x"],
            &["use", "s2"],
            &["agent", "serve"],
            &["site", "publish", "land", "dir", "--key", "K", "--url", "https://x"],
            &["secret", "echo", "--A=1"],
            &["site", "key", "land", "new", "ci"],
            &["что-то", "новое"],
            &[],
        ] {
            assert_eq!(ph_level(&s(danger)), Level::Danger, "{danger:?}");
        }
        assert_eq!(ph_level(&s(&["site", "publish", "land", "dir", "--add"])), Level::Change);
        assert_eq!(ph_level(&s(&["domain", "echo", "--remove", "a.b"])), Level::Change);
        assert_eq!(ph_level(&s(&["backup", "echo"])), Level::Change);
        assert!(reserved_flag(&s(&["remove", "echo", "-y"])).is_some());
        assert!(reserved_flag(&s(&["status", "--server=s2"])).is_some());
        assert!(reserved_flag(&s(&["secret", "echo", "A=-y"])).is_none());
        assert!(needs_confirm(Level::Danger, "danger"));
        assert!(!needs_confirm(Level::Change, "danger"));
        assert!(needs_confirm(Level::Change, "change"));
        assert!(!needs_confirm(Level::Danger, "none"));
    }
    #[test]
    fn local_files() {
        let root = std::env::temp_dir().join(format!("deck-inside-{}", std::process::id()));
        std::fs::create_dir_all(root.join("deck/out")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("deck/deck.json"), "{}").unwrap();
        let deck = root.join("deck");
        assert!(inside(&deck, "out", false));
        assert!(!inside(&deck, ".", false), "сама папка — не «внутри»");
        assert!(!inside(&deck, "out/..", false));
        for net in ["\\\\host\\x", "//host/x", "/\\host/x", "\\/host/x"] {
            assert!(!inside(&deck, net, false), "{net}");
        }
        assert!(!inside(&deck, "../home", false));
        assert!(!inside(&deck, &root.join("home").display().to_string(), false));
        assert!(inside(&deck, "new.zip", true));
        assert!(!inside(&deck, "deck.json", true), "готовый файл не перезаписывается");
        assert!(!inside(&deck, "../home/x.zip", true));
        assert!(!inside(&deck, "out/..", true));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("home"), deck.join("link")).unwrap();
            assert!(!inside(&deck, "link", false));
            assert!(!inside(&deck, "link/x.zip", true));
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
