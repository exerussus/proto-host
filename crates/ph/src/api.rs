//! Вызовы админ-API хоста поверх выбранного транспорта.

use crate::config::Profile;
use crate::error::{PhError, Result};
use crate::http::{Body, Request, Response};
use crate::protect;
use crate::target::HttpTarget;
use crate::transport::Transport;
use protohost_contracts::ErrorResponse;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;

pub struct Api {
    transport: Transport,
    bearer: Option<String>,
}

impl Api {
    pub fn for_profile(profile: &Profile) -> Result<Api> {
        if !profile.ssh.is_empty() {
            return Ok(Api { transport: Transport::Ssh(profile.ssh.clone()), bearer: None });
        }
        let target = HttpTarget::parse(&profile.url)?;
        let key = protect::unprotect(&profile.key)?;
        if !key.is_empty() {
            need_tls(&target)?;
        }
        Ok(Api { transport: Transport::Http(target), bearer: (!key.is_empty()).then_some(key) })
    }

    pub fn https(url: &str, key: &str) -> Result<Api> {
        let target = HttpTarget::parse(url)?;
        need_tls(&target)?;
        Ok(Api { transport: Transport::Http(target), bearer: Some(key.to_string()) })
    }

    #[cfg(unix)]
    pub fn local(socket: std::path::PathBuf) -> Api {
        Api { transport: Transport::Local(socket), bearer: None }
    }

    pub fn ssh(target: &str) -> Api {
        Api { transport: Transport::Ssh(target.to_string()), bearer: None }
    }

    /// Запрос; не 2xx — ошибка с текстом сервера.
    pub fn send(&self, mut req: Request) -> Result<Response> {
        req.bearer = self.bearer.clone();
        let resp = self.transport.send(req)?;
        if resp.ok() {
            return Ok(resp);
        }
        let status = resp.status;
        let bytes = resp.bytes().unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let message = match serde_json::from_slice::<ErrorResponse>(&bytes) {
            Ok(e) if !e.error.is_empty() => e.error,
            _ if text.trim().is_empty() => reason(status).to_string(),
            _ => text.chars().take(300).collect(),
        };
        Err(PhError::new(format!("{status}: {message}")))
    }

    pub fn value(&self, method: &'static str, path: &str, body: Body) -> Result<Value> {
        let bytes = self.send(Request::new(method, path).body(body))?.bytes()?;
        if bytes.is_empty() {
            return Err(PhError::new("пустой ответ сервера"));
        }
        serde_json::from_slice(&bytes).map_err(|e| PhError::new(format!("непонятный ответ сервера: {e}")))
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.value("GET", path, Body::Empty)
    }

    pub fn text(&self, path: &str) -> Result<String> {
        let bytes = self.send(Request::new("GET", path))?.bytes()?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    /// Скачать в `file`, а без него — под свободным именем `<base>.zip`; возвращает имя и размер.
    pub fn download_named(&self, path: &str, file: Option<&String>, base: &str) -> Result<(PathBuf, u64)> {
        let (tmp, size) = self.fetch(path, file.map_or(base, String::as_str))?;
        let file = match file {
            Some(f) => Ok(PathBuf::from(f)),
            // имя занимается в самом конце: прерванная загрузка не должна оставить пустой «бэкап»
            None => crate::print::free_name(base, "zip"),
        };
        match file.and_then(|f| std::fs::rename(&tmp, &f).map(|()| f)) {
            Ok(f) => Ok((f, size)),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e.into())
            }
        }
    }

    /// Скачать во временный файл `<near>.….part`; недокачанный удаляется.
    fn fetch(&self, path: &str, near: &str) -> Result<(PathBuf, u64)> {
        let mut resp = self.send(Request::new("GET", path))?;
        let tmp = PathBuf::from(format!("{near}.{}.part", deck_core::lock::unique()));
        let result = (|| -> Result<u64> {
            let mut out = std::fs::File::create(&tmp)?;
            let n =
                std::io::copy(&mut resp.body, &mut out).map_err(|e| PhError::new(format!("обрыв загрузки: {e}")))?;
            out.flush()?;
            Ok(n)
        })();
        match result {
            Ok(n) => Ok((tmp, n)),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

/// Ключ — только по шифрованному соединению.
fn need_tls(t: &HttpTarget) -> Result<()> {
    if t.tls || t.is_loopback() || std::env::var("PH_ALLOW_HTTP").is_ok_and(|v| v == "1") {
        return Ok(());
    }
    Err(PhError::new(format!("{}: ключ ушёл бы открытым текстом — нужен https:// (или PH_ALLOW_HTTP=1)", t.url())))
}

/// Значение JSON → тип.
pub fn typed<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(|e| PhError::new(format!("непонятный ответ сервера: {e}")))
}

fn reason(status: u16) -> &'static str {
    match status {
        400 => "неверный запрос",
        401 => "неверный админ-ключ",
        403 => "нет доступа",
        404 => "не найдено",
        409 => "конфликт",
        413 => "слишком большой файл",
        500 => "ошибка на сервере",
        502..=504 => "хост недоступен",
        _ => "ошибка",
    }
}
