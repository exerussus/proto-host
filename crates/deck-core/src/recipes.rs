//! Рецепты — скрипты подготовки сервера: стандартные (base, proto-host, ssh-harden) и свои из deck.json.
//! Скрипт идёт на сервер через stdin: `ssh <алиас> 'bash -s -- <аргументы>'`. Итог — строка RESULT=… в выводе.

use crate::actions::Level;
use crate::config::{DeckConfig, Server};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    pub id: String,
    pub title: String,
    /// Путь к скрипту относительно папки deck.json (для своих рецептов).
    #[serde(default)]
    pub script: String,
    /// Какие наборы кнопок появляются у сервера после рецепта.
    #[serde(default)]
    pub sets: Vec<String>,
    #[serde(default = "default_level")]
    pub level: Level,
}

fn default_level() -> Level {
    Level::Change
}

const BASE: &str = include_str!("../../../deploy/recipes/base.sh");
const SSH_HARDEN: &str = include_str!("../../../deploy/recipes/ssh-harden.sh");

pub fn builtin() -> Vec<Recipe> {
    vec![
        Recipe {
            id: "base".into(),
            title: "Подготовить сервер".into(),
            script: String::new(),
            sets: vec![],
            level: Level::Change,
        },
        Recipe {
            id: "proto-host".into(),
            title: "Установить или обновить proto-host".into(),
            script: String::new(),
            sets: vec!["proto-host".into()],
            level: Level::Change,
        },
        Recipe {
            id: "ssh-harden".into(),
            title: "Вход только по ключу".into(),
            script: String::new(),
            sets: vec![],
            level: Level::Danger,
        },
    ]
}

pub fn all(config: &DeckConfig) -> Vec<Recipe> {
    let mut list = builtin();
    for r in &config.recipes {
        match list.iter_mut().find(|x| x.id == r.id) {
            Some(x) => *x = r.clone(),
            None => list.push(r.clone()),
        }
    }
    list
}

pub fn find(config: &DeckConfig, id: &str) -> Result<Recipe, String> {
    all(config).into_iter().find(|r| r.id == id).ok_or_else(|| format!("нет рецепта «{id}»"))
}

/// Текст скрипта и аргументы для `bash -s --`.
pub fn script(
    config: &DeckConfig,
    recipe: &Recipe,
    server: &Server,
    args: &[String],
) -> Result<(String, Vec<String>), String> {
    if !recipe.script.is_empty() {
        let path = config.dir().join(&recipe.script);
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok((text, args.to_vec()));
    }
    match recipe.id.as_str() {
        "base" => Ok((BASE.to_string(), vec![])),
        "ssh-harden" => Ok((SSH_HARDEN.to_string(), vec![])),
        "proto-host" => {
            let mut a = args.to_vec();
            if a.first().map(|x| x.starts_with('-')).unwrap_or(true) {
                if server.domain.is_empty() {
                    return Err("нужен домен: рецепт proto-host <домен> [--port 443]".into());
                }
                a.insert(0, server.domain.clone());
            }
            let text = "set -e\nf=\"$(mktemp)\"\ntrap 'rm -f \"$f\"' EXIT\ncurl -fsSL \"https://github.com/${PROTOHOST_REPO:-exerussus/proto-host}/releases/latest/download/install.sh\" -o \"$f\"\nbash \"$f\" \"$@\"\n";
            Ok((text.to_string(), a))
        }
        other => Err(format!("у рецепта «{other}» не указан скрипт")),
    }
}

/// Последняя строка скрипта при передаче: нет её — связь оборвалась, половина скрипта не выполняется.
const PAYLOAD_END: &str = "# deck-end";

/// Скрипт для передачи через stdin.
pub fn payload(text: &str) -> Vec<u8> {
    format!("{}\n{PAYLOAD_END}\n", text.replace("\r\n", "\n")).into_bytes()
}

/// Команда сервера: принять скрипт со stdin целиком и только потом запустить (программы внутри скрипта не
/// вычитают его остаток). Аргументы — в одинарных кавычках.
pub fn remote_command(args: &[String]) -> String {
    let mut cmd = format!(
        "bash -c 'f=$(mktemp) && cat > \"$f\" && if [ \"$(tail -n 1 \"$f\")\" = \"{PAYLOAD_END}\" ]; then bash \"$f\" \"$@\" </dev/null; else echo \"скрипт пришёл не целиком\" >&2; false; fi; r=$?; rm -f \"$f\"; exit $r' deck"
    );
    for a in args {
        cmd.push(' ');
        cmd.push_str(&shell_quote(a));
    }
    cmd
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Прошёл ли рецепт по его выводу: `RESULT=error` — нет; стандартный рецепт обязан напечатать RESULT.
pub fn succeeded(recipe: &Recipe, output: &str) -> bool {
    match result_value(output, "RESULT").as_deref() {
        Some("error") => false,
        Some(_) => true,
        None => !recipe.script.is_empty(),
    }
}

/// `KEY=value` из вывода рецепта (последнее значение).
pub fn result_value(output: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    output.lines().rev().find_map(|l| l.trim().strip_prefix(&prefix).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proto_host_args() {
        let config = DeckConfig::default();
        let s = Server { domain: "api.example.com".into(), ..Default::default() };
        let r = find(&config, "proto-host").unwrap();
        let (_, a) = script(&config, &r, &s, &["--port".into(), "443".into()]).unwrap();
        assert_eq!(a, ["api.example.com", "--port", "443"]);
        let (_, a) = script(&config, &r, &s, &["other.example.com".into()]).unwrap();
        assert_eq!(a, ["other.example.com"]);
        assert!(script(&config, &r, &Server::default(), &[]).is_err());
        assert!(remote_command(&["a b".into(), "it's".into()]).ends_with(" deck 'a b' 'it'\\''s'"));
        assert!(succeeded(&r, "RESULT=ok\n") && !succeeded(&r, "RESULT=error\n") && !succeeded(&r, "оборвалось"));
        assert_eq!(result_value("x\nRESULT=ok\n", "RESULT").as_deref(), Some("ok"));
        assert!(BASE.contains("RESULT=ok") && SSH_HARDEN.contains("PasswordAuthentication no"));
    }
}
