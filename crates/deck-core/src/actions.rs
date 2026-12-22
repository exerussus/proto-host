//! Кнопки Deck: команда для терминала сервера и уровень опасности. Стандартные наборы — `server` и `proto-host`;
//! свои — в deck.json. В команде подставляются `{name}`, `{host}`, `{domain}`.

use crate::config::{DeckConfig, Server};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Только смотрит.
    #[default]
    Read,
    /// Меняет состояние.
    Change,
    /// Может сломать или потерять данные — агенту только с подтверждения человека.
    Danger,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    pub set: String,
    pub id: String,
    pub title: String,
    pub cmd: String,
    #[serde(default)]
    pub level: Level,
}

fn a(set: &str, id: &str, title: &str, level: Level, cmd: &str) -> Action {
    Action { set: set.into(), id: id.into(), title: title.into(), cmd: cmd.into(), level }
}

pub fn builtin() -> Vec<Action> {
    use Level::*;
    vec![
        a("server", "state", "Состояние", Read, "uptime; echo; free -h; echo; df -h /; echo; systemctl --failed --no-pager"),
        a("server", "top", "Нагрузка", Read, "top -b -n 1 | head -n 25"),
        a("server", "ports", "Порты", Read, "ss -ltnup"),
        a("server", "firewall", "Брандмауэр", Read, "ufw status verbose"),
        a("server", "journal", "Журнал (предупреждения)", Read, "journalctl -p warning -n 100 --no-pager"),
        a("server", "upgrade", "Обновить систему", Change, "DEBIAN_FRONTEND=noninteractive apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get -y upgrade"),
        a("server", "reboot", "Перезагрузить", Danger, "systemctl reboot"),
        a("proto-host", "status", "Статус", Read, "ph status"),
        a("proto-host", "sites", "Сайты", Read, "ph site list"),
        a("proto-host", "host-log", "Лог хоста", Read, "journalctl -u proto-host -n 100 --no-pager"),
        a("proto-host", "caddy-log", "Лог Caddy", Read, "journalctl -u caddy -n 100 --no-pager"),
        a("proto-host", "backups", "Бэкапы", Read, "ls -la /var/lib/proto-host/backups/*/ 2>/dev/null | tail -n 40"),
        a("proto-host", "restart-host", "Перезапустить хост", Change, "systemctl restart proto-host && sleep 2 && ph status"),
        a(
            "proto-host",
            "update",
            "Обновить proto-host",
            Change,
            // сначала скачать целиком, потом запускать: оборванная загрузка не должна выполниться или сойти за успех
            "(f=$(mktemp) && curl -fsSL https://github.com/exerussus/proto-host/releases/latest/download/install.sh -o \"$f\" && bash \"$f\" {domain}; r=$?; rm -f \"$f\"; exit $r)",
        ),
    ]
}

/// Кнопки сервера: стандартные и свои из deck.json для его наборов. Своя кнопка с тем же id заменяет стандартную.
pub fn for_server(config: &DeckConfig, server: &Server) -> Vec<Action> {
    let mut list: Vec<Action> = builtin().into_iter().filter(|x| server.sets.contains(&x.set)).collect();
    for custom in config.actions.iter().filter(|x| server.sets.contains(&x.set)) {
        match list.iter_mut().find(|x| x.set == custom.set && x.id == custom.id) {
            Some(x) => *x = custom.clone(),
            None => list.push(custom.clone()),
        }
    }
    list.into_iter().map(|x| Action { cmd: substitute(&x.cmd, server), ..x }).collect()
}

/// Значения попадают в команду root как есть, поэтому подставляются только правильные имя, адрес и домен
/// (deck.json правят и руками, и программы).
pub fn substitute(cmd: &str, s: &Server) -> String {
    let name = if crate::config::is_valid_name(&s.name) { s.name.as_str() } else { "" };
    let host = if crate::config::is_valid_host(&s.host) { s.host.as_str() } else { "" };
    let domain = protohost_contracts::normalize_domain(&s.domain).unwrap_or_default();
    cmd.replace("{name}", name).replace("{host}", host).replace("{domain}", &domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_and_overrides() {
        let server = Server {
            name: "s1".into(),
            domain: "api.example.com".into(),
            sets: vec!["server".into(), "proto-host".into(), "relay".into()],
            ..Default::default()
        };
        let config = DeckConfig {
            actions: vec![
                Action {
                    set: "relay".into(),
                    id: "st".into(),
                    title: "Relay".into(),
                    cmd: "systemctl status relay".into(),
                    level: Level::Read,
                },
                Action {
                    set: "server".into(),
                    id: "reboot".into(),
                    title: "Перезагрузка".into(),
                    cmd: "shutdown -r +1".into(),
                    level: Level::Danger,
                },
            ],
            ..Default::default()
        };
        let list = for_server(&config, &server);
        assert!(list.iter().any(|x| x.id == "st"));
        assert_eq!(list.iter().find(|x| x.id == "reboot").unwrap().cmd, "shutdown -r +1");
        assert!(list.iter().find(|x| x.id == "update").unwrap().cmd.contains("bash \"$f\" api.example.com;"));
        let evil = Server { domain: "x; id".into(), ..server.clone() };
        assert!(!for_server(&config, &evil).iter().any(|x| x.cmd.contains("; id")));
        let bare = Server { sets: vec!["server".into()], ..Default::default() };
        assert!(for_server(&config, &bare).iter().all(|x| x.set == "server"));
    }
}
