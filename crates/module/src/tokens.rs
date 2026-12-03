//! Токены игроков: `полезная_часть.подпись`. Полезная часть — base64url(«id|срок_unix»), подпись — base64url
//! HMAC-SHA256 ключом модуля (token.key, 32 байта, создаётся сам). Формат SDK на .NET.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use std::path::Path;

pub struct Tokens {
    key: [u8; 32],
    /// Срок жизни, с (по умолчанию 30 дней).
    pub lifetime: i64,
}

impl Tokens {
    pub fn with_key(key: [u8; 32]) -> Tokens {
        Tokens { key, lifetime: 30 * 86400 }
    }

    pub fn load_or_create(path: &Path) -> std::io::Result<Tokens> {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
                return Ok(Tokens::with_key(key));
            }
        }
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        std::fs::write(path, key)?;
        Ok(Tokens::with_key(key))
    }

    pub fn issue(&self, player: &str) -> String {
        self.issue_until(player, now() + self.lifetime)
    }

    pub fn issue_until(&self, player: &str, expires: i64) -> String {
        let payload = B64.encode(format!("{player}|{expires}"));
        let sig = self.sign(&payload);
        format!("{payload}.{sig}")
    }

    /// Id игрока или `None` (подделка, срок вышел, мусор).
    pub fn validate(&self, token: &str) -> Option<String> {
        let (payload, sig) = token.split_once('.')?;
        if payload.is_empty() || sig.is_empty() {
            return None;
        }
        let expected = self.sign(payload);
        if expected.len() != sig.len() || expected.bytes().zip(sig.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
            return None;
        }
        let text = String::from_utf8(B64.decode(payload).ok()?).ok()?;
        let (player, expires) = text.rsplit_once('|')?;
        let expires: i64 = expires.parse().ok()?;
        if player.is_empty() || now() > expires {
            return None;
        }
        Some(player.to_string())
    }

    fn sign(&self, payload: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("ключ HMAC");
        mac.update(payload.as_bytes());
        B64.encode(mac.finalize().into_bytes())
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tamper() {
        let t = Tokens::with_key([7u8; 32]);
        let tok = t.issue("anon:abc");
        assert_eq!(t.validate(&tok).as_deref(), Some("anon:abc"));
        assert!(t.validate(&tok.replace('.', ".x")).is_none());
        assert!(t.validate("x").is_none());
        assert!(t.validate(&t.issue_until("anon:abc", 1)).is_none(), "просроченный");
        assert!(Tokens::with_key([8u8; 32]).validate(&tok).is_none(), "чужой ключ");
    }

    #[test]
    fn same_as_dotnet() {
        // ключ 0..31, игрок anon:abc, срок 2000000000 — вектор, посчитанный так же, как в SDK на .NET
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let t = Tokens::with_key(key);
        let vector = include_str!("../tests/token_vector.txt").trim();
        assert_eq!(t.issue_until("anon:abc", 2_000_000_000), vector);
        assert_eq!(t.validate(vector).as_deref(), Some("anon:abc"));
    }
}
