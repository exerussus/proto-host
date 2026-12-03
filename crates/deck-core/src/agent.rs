//! Канал efc для агентов: серверы, кнопки, ph и команды на сервере. Что опасно (по уровню и настройке
//! `agent.confirm` в deck.json) — только с подтверждения человека: вызов ждёт (`ЖДЁТ` в efc diag), человек
//! отвечает в окне Deck или в консоли `ph agent serve`.

// Outcome как ошибка — естественная форма для efc; читалка вывода — замыкание с потоком
#![allow(clippy::result_large_err, clippy::type_complexity)]

use crate::actions::{self, Level};
use crate::config::DeckConfig;
use crate::{recipes, ssh};
use efc_core::model::{CommandInfo, Op};
use efc_core::server::{Ctx, Handler, Outcome};
use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// Кто отвечает на «разрешить?». `false` — отказ.
pub trait Confirm: Send + Sync {
    fn confirm(&self, text: &str) -> bool;
}

/// Кто показывает работу агента человеку (Deck — вкладкой терминала сервера).
pub trait Observer: Send + Sync {
    /// Начало команды на сервере; возвращает номер для вывода и конца.
    fn start(&self, server: &str, title: &str) -> u64;
    fn output(&self, id: u64, text: &str);
    fn end(&self, id: u64, code: i32);
}

pub struct Agent {
    pub config_path: PathBuf,
    /// Программа ph (для `ph …` от имени агента).
    pub ph: PathBuf,
    pub confirm: Arc<dyn Confirm>,
    pub observer: Option<Arc<dyn Observer>>,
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

/// Уровень команды ph по её аргументам.
pub fn ph_level(args: &[String]) -> Level {
    let a: Vec<&str> = args.iter().map(String::as_str).filter(|x| !x.starts_with("--")).collect();
    match a.as_slice() {
        ["status"] | ["logs", ..] | ["backups", ..] | ["profiles"] | ["secret", _] | ["domain", _] | ["version"] => {
            Level::Read
        }
        ["site", "list"]
        | ["site", "status", ..]
        | ["site", "domain", _]
        | ["site", "alias", _]
        | ["site", "route", _]
        | ["site", "key", _] => Level::Read,
        ["remove", ..] | ["restore", ..] | ["self-update", ..] | ["site", "remove", ..] | ["forget", ..] => {
            Level::Danger
        }
        _ => Level::Change,
    }
}

pub fn needs_confirm(level: Level, policy: &str) -> bool {
    match policy {
        "none" => false,
        "change" => level != Level::Read,
        _ => level == Level::Danger,
    }
}

impl Agent {
    fn config(&self) -> Result<DeckConfig, String> {
        DeckConfig::load(&self.config_path)
    }

    fn gate(&self, ctx: &Ctx, level: Level, what: &str) -> Result<(), Outcome> {
        let policy = self.config().map(|c| c.agent.confirm).unwrap_or_else(|_| "danger".into());
        if !needs_confirm(level, &policy) {
            return Ok(());
        }
        ctx.ask_human(&format!("Разрешить агенту: {what}?"));
        let ok = self.confirm.confirm(what);
        ctx.resume();
        if ok {
            Ok(())
        } else {
            Err(Outcome::fail(8, "человек не разрешил", Some("no-approval")))
        }
    }

    fn run_inner(&self, ctx: &Ctx, op: &Op) -> Result<Outcome, Outcome> {
        let bad = |m: String| Outcome::fail(2, m, Some("bad-request"));
        let config = self.config().map_err(|e| Outcome::fail(1, e, None))?;
        let args = &op.args;
        let server = |i: usize| -> Result<crate::Server, Outcome> {
            let name = args.get(i).ok_or_else(|| bad("нужно имя сервера".into()))?;
            config.server(name).cloned().map_err(bad)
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
                self.gate(ctx, a.level, &format!("{} на {}: {}", a.title, s.name, a.cmd))?;
                let mut cmd = Command::new(ssh::ssh_program());
                cmd.args(ssh::batch_args(&s.name, &a.cmd));
                Ok(self.exec(ctx, &s.name, &a.title, &mut cmd, None))
            }
            "exec" => {
                let s = server(0)?;
                if args.len() < 2 {
                    return Err(bad("exec <сервер> <команда…>".into()));
                }
                let cmd = args[1..].join(" ");
                self.gate(ctx, Level::Danger, &format!("команда на {} от root: {cmd}", s.name))?;
                let mut c = Command::new(ssh::ssh_program());
                c.args(ssh::batch_args(&s.name, &cmd));
                Ok(self.exec(ctx, &s.name, &cmd, &mut c, None))
            }
            "ph" => {
                let s = server(0)?;
                let rest: Vec<String> = args[1..].to_vec();
                if rest.is_empty() {
                    return Err(bad("ph <сервер> <команда ph…>".into()));
                }
                self.gate(ctx, ph_level(&rest), &format!("ph {} на {}", rest.join(" "), s.name))?;
                let mut cmd = Command::new(&self.ph);
                cmd.arg("-s").arg(&s.name).arg("--json").arg("--yes").args(&rest);
                let mut out = self.exec(ctx, &s.name, &format!("ph {}", rest.join(" ")), &mut cmd, None);
                if out.exit == 0 {
                    if let Ok(v) = serde_json::from_str::<Value>(&out.output) {
                        out.data = v;
                    }
                }
                Ok(out)
            }
            "status" => {
                let s = server(0)?;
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
                self.gate(ctx, r.level, &format!("рецепт «{}» на {}", r.title, s.name))?;
                let remote = recipes::remote_command(&rargs);
                let mut cmd = Command::new(ssh::ssh_program());
                cmd.args(ssh::batch_args(&s.name, &remote));
                Ok(self.exec(ctx, &s.name, &r.title, &mut cmd, Some(text.into_bytes())))
            }
            other => Err(Outcome::fail(3, format!("нет команды «{other}»"), Some("unknown-command"))),
        }
    }

    /// Запустить процесс без окна, писать вывод в лог вызова и наблюдателю, остановить по отмене.
    fn exec(&self, ctx: &Ctx, server: &str, title: &str, cmd: &mut Command, stdin: Option<Vec<u8>>) -> Outcome {
        hide_window(cmd);
        cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let watch = self.observer.clone().map(|o| {
            let id = o.start(server, title);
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
        let reader = |mut pipe: Box<dyn Read + Send>, sink: Option<Box<dyn Fn(&str) + Send>>| {
            std::thread::spawn(move || {
                let mut all = Vec::new();
                let mut buf = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Some(s) = &sink {
                        s(&String::from_utf8_lossy(&buf[..n]));
                    }
                    all.extend_from_slice(&buf[..n]);
                }
                String::from_utf8_lossy(&all).to_string()
            })
        };
        let sink = ctx.log_sink();
        let out_watch = watch.clone();
        let out_t = reader(
            Box::new(child.stdout.take().expect("stdout")),
            Some(Box::new(move |t: &str| {
                sink(t);
                if let Some((o, id)) = &out_watch {
                    o.output(*id, t);
                }
            })),
        );
        let err_watch = watch.clone();
        let err_t = reader(
            Box::new(child.stderr.take().expect("stderr")),
            err_watch.map(|(o, id)| Box::new(move |t: &str| o.output(id, t)) as Box<dyn Fn(&str) + Send>),
        );
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if ctx.cancelled() => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break None,
            }
        };
        let output = out_t.join().unwrap_or_default();
        let error = err_t.join().unwrap_or_default();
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
        assert!(needs_confirm(Level::Danger, "danger"));
        assert!(!needs_confirm(Level::Change, "danger"));
        assert!(needs_confirm(Level::Change, "change"));
        assert!(!needs_confirm(Level::Danger, "none"));
    }
}
