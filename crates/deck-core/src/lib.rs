//! Ядро Deck: описание серверов (deck.json), ssh-доступ (ключ, алиас в ~/.ssh/config), рецепты подготовки,
//! наборы действий с уровнями опасности и канал efc для агентов. Общее для `ph server …` и окна Deck.

pub mod actions;
pub mod agent;
pub mod config;
pub mod lock;
pub mod output;
pub mod recipes;
pub mod ssh;
pub mod trust;

pub use actions::{Action, Level};
pub use config::{DeckConfig, Server};
