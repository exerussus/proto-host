//! Что владелец разрешил агенту: политика, серверы, кнопки, рецепты и их скрипты — такими, какими он их видел.
//! Хранится отдельно от deck.json (`agent-trust-….json` рядом с ph.json): deck.json часто лежит в проекте, куда у
//! агента есть доступ, и правка файла не должна сама давать ему новые права — даже после перезапуска.

use crate::actions::Action;
use crate::config::{DeckConfig, Server};
use crate::recipes::Recipe;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trust {
    pub confirm: String,
    pub servers: Vec<Server>,
    pub actions: Vec<Action>,
    pub recipes: Vec<Recipe>,
    /// id рецепта → текст его скрипта
    pub scripts: BTreeMap<String, String>,
}

impl Trust {
    pub fn of(config: &DeckConfig) -> Trust {
        Trust {
            confirm: config.agent.confirm.clone(),
            servers: config.servers.clone(),
            actions: config.actions.clone(),
            recipes: config.recipes.clone(),
            scripts: config
                .recipes
                .iter()
                .filter(|r| !r.script.is_empty())
                .filter_map(|r| std::fs::read_to_string(config.dir().join(&r.script)).ok().map(|t| (r.id.clone(), t)))
                .collect(),
        }
    }

    fn dir() -> PathBuf {
        std::env::var_os("DECK_TRUST_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::config::config_dir().join("proto-host"))
    }

    /// Имя — по пути как он записан, без раскрытия ссылок: иначе, подменив deck.json или папку над ним ссылкой, агент
    /// получил бы «новый» файл, который ещё не разрешали.
    fn path(deck: &Path) -> PathBuf {
        let mut full = std::path::absolute(deck).unwrap_or_else(|_| deck.to_path_buf()).to_string_lossy().to_string();
        if cfg!(windows) {
            full = full.to_lowercase();
        }
        // FNV-1a: имя должно быть одинаковым у всех программ и версий
        let hash =
            full.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        Trust::dir().join(format!("agent-trust-{hash:016x}.json"))
    }

    /// Разрешённое раньше; `None` — агента ещё не подключали.
    pub fn load(deck: &Path) -> Result<Option<Trust>, String> {
        let path = Trust::path(deck);
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Ничего не разрешено.
    pub fn nothing() -> Trust {
        Trust { confirm: "change".into(), servers: vec![], actions: vec![], recipes: vec![], scripts: BTreeMap::new() }
    }

    /// Первое подключение на этом ПК: владелец открыл канал сам, и разрешается то, что в файле сейчас. Если же
    /// разрешения уже есть, а этого deck.json среди них нет (файл перенесли), нужен `ph agent trust`.
    pub fn first(config: &DeckConfig) -> Result<(), String> {
        let any = std::fs::read_dir(Trust::dir())
            .map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with("agent-trust-")))
            .unwrap_or(false);
        if any {
            return Ok(());
        }
        Trust::of(config).save(&config.path)
    }

    /// Записать разрешение — ровно то, что показали владельцу.
    pub fn save(&self, deck: &Path) -> Result<(), String> {
        let path = Trust::path(deck);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::lock::replace_file(&path, text.as_bytes(), true)
    }

    /// Правка разрешения командой владельца `ph server …`. Нет его или не читается — править нечего: агент и так
    /// обо всём спрашивает.
    fn update(deck: &Path, f: impl FnOnce(&mut Trust)) -> Result<(), String> {
        let _lock = crate::lock::FileLock::acquire(&Trust::path(deck))?;
        let Ok(Some(mut t)) = Trust::load(deck) else { return Ok(()) };
        f(&mut t);
        t.save(deck)
    }

    /// Владелец сам добавил или изменил сервер. `change` — только то, что задала его команда: остальное в deck.json
    /// мог поменять кто-то другой.
    pub fn accept_server(deck: &Path, name: &str, change: impl FnOnce(&mut Server)) -> Result<(), String> {
        Trust::update(deck, |t| {
            if !t.servers.iter().any(|s| s.name == name) {
                t.servers.push(Server { name: name.to_string(), ..Default::default() });
            }
            if let Some(s) = t.servers.iter_mut().find(|s| s.name == name) {
                change(s);
            }
        })
    }

    pub fn forget_server(deck: &Path, name: &str) -> Result<(), String> {
        Trust::update(deck, |t| t.servers.retain(|s| s.name != name))
    }

    /// Чем deck.json отличается от разрешённого — для показа владельцу.
    pub fn changes(&self, now: &Trust) -> Vec<String> {
        let mut out = Vec::new();
        if self.confirm != now.confirm {
            out.push(format!("подтверждения: {} → {}", self.confirm, now.confirm));
        }
        let mut diff = |what: &str, a: Vec<(String, String)>, b: Vec<(String, String)>| {
            for (id, v) in &b {
                match a.iter().find(|(x, _)| x == id) {
                    None => out.push(format!("{what} «{id}»: новый — {v}")),
                    Some((_, old)) if old != v => out.push(format!("{what} «{id}»: изменён — {v}")),
                    _ => {}
                }
            }
            for (id, _) in a.iter().filter(|(id, _)| !b.iter().any(|(x, _)| x == id)) {
                out.push(format!("{what} «{id}»: убран"));
            }
        };
        let servers = |t: &Trust| {
            t.servers.iter().map(|s| (s.name.clone(), serde_json::to_string(s).unwrap_or_default())).collect::<Vec<_>>()
        };
        let actions = |t: &Trust| {
            t.actions
                .iter()
                .map(|a| (format!("{}/{}", a.set, a.id), serde_json::to_string(a).unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        let recipes = |t: &Trust| {
            t.recipes.iter().map(|r| (r.id.clone(), serde_json::to_string(r).unwrap_or_default())).collect::<Vec<_>>()
        };
        diff("сервер", servers(self), servers(now));
        diff("кнопка", actions(self), actions(now));
        diff("рецепт", recipes(self), recipes(now));
        for (id, text) in now.scripts.iter().filter(|(id, text)| self.scripts.get(*id) != Some(text)) {
            out.push(format!("скрипт рецепта «{id}»:\n{text}"));
        }
        out
    }
}
