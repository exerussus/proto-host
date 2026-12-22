//! Запросы к хосту. Unix-сокет (через `ssh <сервер> protohost api`) — доверенный, ключ не нужен.
//! TCP 127.0.0.1:<listenPort> (за Caddy) — /healthz, проверка домена и админ-API по ключу, как у прежнего хоста.

use crate::error::{HostError, HostResult};
use crate::selfupdate;
use crate::supervisor::{rand_suffix, Supervisor};
use crate::web::{self, Resp};
use crate::{config, files};
use hyper::body::Incoming;
use hyper::{Method, Request};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

const MAX_UPLOAD: u64 = 1 << 30;
const MAX_JSON: usize = 1 << 20;
/// План публикации: до 50 000 файлов с путями и SHA-256.
const MAX_PLAN: usize = 16 << 20;

pub struct App {
    pub sup: Arc<Supervisor>,
    pub shutdown: Arc<tokio::sync::Notify>,
    /// Больших планов публикации, принимаемых одновременно: каждый целиком в памяти.
    pub big_plans: tokio::sync::Semaphore,
    /// Сайты, чей большой план сейчас принимается по ключу: не больше одного на сайт, чтобы один ключ не занял все места.
    pub planning: Mutex<HashSet<String>>,
}

/// Место сайта в `App::planning`.
struct Planning<'a>(&'a Mutex<HashSet<String>>, String);

impl<'a> Planning<'a> {
    fn enter(set: &'a Mutex<HashSet<String>>, id: &str) -> HostResult<Planning<'a>> {
        if set.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string()) {
            return Ok(Planning(set, id.to_string()));
        }
        Err(HostError {
            status: 429, message: format!("план сайта {id} уже отправляется — повторите позже")
        })
    }
}

impl Drop for Planning<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.1);
    }
}

/// План принимается целиком за это время: медленная отправка не должна держать память.
const PLAN_TIME: std::time::Duration = std::time::Duration::from_secs(120);

impl App {
    pub async fn handle(self: Arc<Self>, req: Request<Incoming>, trusted: bool) -> Resp {
        let path = req.uri().path().to_string();
        if trusted {
            return match path.strip_prefix("/admin") {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => self.admin(req, rest.to_string()).await,
                _ => web::error(&HostError::not_found("нет такого адреса")),
            };
        }
        match (req.method(), path.as_str()) {
            (&Method::GET, "/") => web::text(200, format!("proto-host   {}", self.sup.env.config.public_url())),
            (&Method::GET, "/healthz") => web::text(200, "ok"),
            _ if path.starts_with("/_sites/") => self.site_public(req, path).await,
            _ => match path.strip_prefix("/admin") {
                Some(rest) if (rest.is_empty() || rest.starts_with('/')) && self.sup.env.config.admin_http => {
                    if !self.key_ok(&req) {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        return web::error(&HostError {
                            status: 401, message: "неверный админ-ключ".into()
                        });
                    }
                    self.admin(req, rest.to_string()).await
                }
                _ => web::error(&HostError::not_found("нет такого адреса")),
            },
        }
    }

    /// Ключ сверяется с хешем из host.json при каждом запросе: смена ключа действует без перезапуска.
    fn key_ok(&self, req: &Request<Incoming>) -> bool {
        let header = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
        let key = header.strip_prefix("Bearer ").unwrap_or("").trim();
        let hash = files::read_json::<config::HostConfig>(&self.sup.env.paths.config())
            .ok()
            .flatten()
            .map(|c| c.admin_key_hash)
            .unwrap_or_default();
        config::check_admin_key(key, &hash)
    }

    async fn admin(self: Arc<Self>, req: Request<Incoming>, rest: String) -> Resp {
        match self.route(req, &rest).await {
            Ok(r) => r,
            Err(e) => web::error(&e),
        }
    }

    async fn route(&self, req: Request<Incoming>, rest: &str) -> HostResult<Resp> {
        let sup = &self.sup;
        let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
        let method = req.method().clone();
        match (method, parts.as_slice()) {
            (Method::GET, ["status"]) => Ok(web::json(200, &sup.status())),
            (Method::GET, ["routes"]) => {
                let (config, pending) = sup.caddy_state();
                Ok(web::json(
                    200,
                    &serde_json::json!({ "loaded": pending.is_none(), "problem": pending, "caddy": config }),
                ))
            }
            (Method::POST, ["modules", id, "deploy"]) => {
                let zip = self.upload(req, MAX_UPLOAD).await?;
                let r = sup.deploy(id, &zip).await;
                files::remove_file_quiet(&zip);
                Ok(web::json(200, &r?))
            }
            (Method::POST, ["modules", id, "on"]) => Ok(web::json(200, &sup.set_enabled(id, true).await?)),
            (Method::POST, ["modules", id, "off"]) => Ok(web::json(200, &sup.set_enabled(id, false).await?)),
            (Method::POST, ["modules", id, "restart"]) => Ok(web::json(200, &sup.restart(id).await?)),
            (Method::POST, ["modules", id, "rollback"]) => Ok(web::json(200, &sup.rollback(id).await?)),
            (Method::DELETE, ["modules", id]) => {
                sup.remove(id).await?;
                Ok(web::json(200, &serde_json::json!({ "ok": true })))
            }
            (Method::GET, ["modules", id, "logs"]) => {
                let lines = web::query(&req, "lines").and_then(|v| v.parse().ok()).unwrap_or(200);
                Ok(web::text(200, sup.get(id)?.log.tail(lines)))
            }
            (Method::PUT, ["modules", id, "domains"]) => {
                let domains: Vec<String> = self.json_body(req).await?;
                Ok(web::json(200, &sup.set_domains(id, domains).await?))
            }
            (Method::GET, ["modules", id, "secrets"]) => Ok(web::json(200, &sup.secret_names(id)?)),
            (Method::PUT, ["modules", id, "secrets"]) => {
                let changes: BTreeMap<String, String> = self.json_body(req).await?;
                Ok(web::json(200, &sup.set_secrets(id, changes).await?))
            }
            (Method::GET, ["modules", id, "backup"]) => {
                let file = sup.create_backup_file(id).await?;
                web::file(file, "application/zip", true).await
            }
            (Method::GET, ["modules", id, "backups"]) => {
                sup.get(id)?;
                Ok(web::json(200, &sup.backups(id)?))
            }
            (Method::GET, ["modules", id, "backups", name]) => {
                sup.get(id)?;
                let f = sup.nightly_file(id, name)?;
                web::file(f, "application/zip", false).await
            }
            (Method::POST, ["modules", id, "restore"]) => {
                sup.get(id)?;
                match web::query(&req, "from") {
                    Some(name) => {
                        let f = sup.nightly_file(id, &name)?;
                        Ok(web::json(200, &sup.restore(id, &f).await?))
                    }
                    None => {
                        // бэкап бывает больше выкатки: предел — место на диске
                        let limit = files::disk_free(&sup.env.paths.incoming()) / 10 * 9;
                        let zip = self.upload(req, limit).await?;
                        let r = sup.restore(id, &zip).await;
                        files::remove_file_quiet(&zip);
                        Ok(web::json(200, &r?))
                    }
                }
            }
            (Method::GET, ["sites"]) => {
                let list: Vec<_> = sup.sites.ids().iter().filter_map(|id| sup.sites.status(id).ok()).collect();
                Ok(web::json(200, &list))
            }
            (Method::GET, ["sites", id]) => Ok(web::json(200, &sup.sites.status(id)?)),
            (Method::POST, ["sites", id, "plan"]) => {
                Ok(web::json(200, &self.site_plan(req, id, "admin", false).await?))
            }
            (Method::POST, ["sites", id, "upload", upload]) => self.site_upload(req, id, upload).await,
            (Method::POST, ["sites", id, "commit", upload]) => Ok(web::json(200, &sup.site_commit(id, upload).await?)),
            (Method::POST, ["sites", id, "rollback"]) => {
                let to = web::query(&req, "to").and_then(|v| v.parse().ok());
                Ok(web::json(200, &sup.site_rollback(id, to).await?))
            }
            (Method::PUT, ["sites", id, "domains"]) => {
                #[derive(serde::Deserialize)]
                struct Body {
                    #[serde(default)]
                    domains: Vec<String>,
                    #[serde(default)]
                    aliases: Vec<String>,
                }
                let b: Body = self.json_body(req).await?;
                Ok(web::json(200, &sup.site_domains(id, b.domains, b.aliases).await?))
            }
            (Method::PUT, ["sites", id, "routes"]) => {
                let routes = self.json_body(req).await?;
                Ok(web::json(200, &sup.site_routes(id, routes).await?))
            }
            (Method::POST, ["sites", id, "keys"]) => {
                #[derive(serde::Deserialize)]
                struct Body {
                    name: String,
                }
                let b: Body = self.json_body(req).await?;
                let key = sup.sites.new_key(id, &b.name)?;
                Ok(web::json(200, &serde_json::json!({ "name": b.name, "key": key })))
            }
            (Method::DELETE, ["sites", id, "keys", name]) => {
                sup.sites.revoke_key(id, name)?;
                Ok(web::json(200, &sup.sites.status(id)?))
            }
            (Method::GET, ["sites", id, "download"]) => {
                let (me, id) = (sup.clone(), id.to_string());
                let file = tokio::task::spawn_blocking(move || me.sites.download(&id))
                    .await
                    .map_err(|e| HostError::internal(e.to_string()))??;
                web::file(file, "application/zip", true).await
            }
            (Method::DELETE, ["sites", id]) => {
                sup.site_remove(id).await?;
                Ok(web::json(200, &serde_json::json!({ "ok": true })))
            }
            (Method::POST, ["self-update"]) => {
                let zip = self.upload(req, MAX_UPLOAD).await?;
                let r = selfupdate::apply(&zip).await;
                files::remove_file_quiet(&zip);
                let release = r?;
                let shutdown = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    shutdown.notify_one();
                });
                Ok(web::json(200, &serde_json::json!({ "ok": true, "release": release })))
            }
            _ => Err(HostError::not_found("нет такого адреса")),
        }
    }

    async fn site_plan(
        &self,
        req: Request<Incoming>,
        id: &str,
        by: &str,
        public: bool,
    ) -> HostResult<protohost_contracts::PlanAnswer> {
        let declared: Option<usize> =
            req.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        let plan = async {
            if declared.is_some_and(|n| n <= MAX_JSON) {
                return self.json_limited(req, MAX_JSON).await;
            }
            if !public {
                return self.json_limited(req, MAX_PLAN).await;
            }
            let _one = Planning::enter(&self.planning, id)?;
            let _slot = self.big_plans.acquire().await;
            self.json_limited(req, MAX_PLAN).await
        };
        let plan = tokio::time::timeout(PLAN_TIME, plan)
            .await
            .map_err(|_| HostError {
                status: 408, message: "план публикации не получен вовремя".into()
            })??;
        let (sup, id, by) = (self.sup.clone(), id.to_string(), by.to_string());
        tokio::task::spawn_blocking(move || sup.sites.plan(&id, plan, &by))
            .await
            .map_err(|e| HostError::internal(e.to_string()))?
    }

    async fn site_upload(&self, req: Request<Incoming>, id: &str, upload: &str) -> HostResult<Resp> {
        // до приёма тела: на чужую или устаревшую публикацию диск не тратится
        self.sup.sites.check_upload(id, upload)?;
        let zip = self.upload(req, MAX_UPLOAD).await?;
        let sup = self.sup.clone();
        let (id, upload, path) = (id.to_string(), upload.to_string(), zip.clone());
        // проверка по SHA-256 и сжатие — не в потоке обработки запросов
        let stored = tokio::task::spawn_blocking(move || sup.sites.pack(&id, &upload, &path))
            .await
            .map_err(|e| HostError::internal(e.to_string()));
        files::remove_file_quiet(&zip);
        Ok(web::json(200, &serde_json::json!({ "stored": stored?? })))
    }

    /// Публикация по ключу сайта (для тех, у кого нет ssh): /_sites/<id>/plan|upload/<u>|commit/<u>, GET /_sites/<id>.
    async fn site_public(self: Arc<Self>, req: Request<Incoming>, path: String) -> Resp {
        let parts: Vec<String> = path.trim_start_matches("/_sites/").split('/').map(str::to_string).collect();
        let id = parts.first().cloned().unwrap_or_default();
        let header = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let key = header.strip_prefix("Bearer ").unwrap_or("").trim().to_string();
        let Some(by) = self.sup.sites.check_key(&id, &key) else {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            return web::error(&HostError { status: 401, message: "неверный ключ сайта".into() });
        };
        let sup = &self.sup;
        let rest: Vec<&str> = parts.iter().skip(1).map(String::as_str).collect();
        let result: HostResult<Resp> = match (req.method().clone(), rest.as_slice()) {
            (Method::GET, []) => sup.sites.status(&id).map(|mut s| {
                s.keys.clear();
                web::json(200, &s)
            }),
            (Method::POST, ["plan"]) => self.site_plan(req, &id, &by, true).await.map(|a| web::json(200, &a)),
            (Method::POST, ["upload", upload]) => self.site_upload(req, &id, upload).await,
            (Method::POST, ["commit", upload]) => sup.site_commit(&id, upload).await.map(|mut s| {
                s.keys.clear();
                web::json(200, &s)
            }),
            _ => Err(HostError::not_found("нет такого адреса")),
        };
        result.unwrap_or_else(|e| web::error(&e))
    }

    async fn upload(&self, req: Request<Incoming>, limit: u64) -> HostResult<std::path::PathBuf> {
        let path = self.sup.env.paths.incoming().join(format!("upload-{}.zip", rand_suffix()));
        web::save_body(req.into_body(), &path, limit).await?;
        Ok(path)
    }

    async fn json_body<T: serde::de::DeserializeOwned>(&self, req: Request<Incoming>) -> HostResult<T> {
        self.json_limited(req, MAX_JSON).await
    }

    async fn json_limited<T: serde::de::DeserializeOwned>(
        &self,
        req: Request<Incoming>,
        limit: usize,
    ) -> HostResult<T> {
        let bytes = web::read_body(req.into_body(), limit).await?;
        serde_json::from_slice(&bytes).map_err(|e| HostError::bad(format!("неверный JSON: {e}")))
    }
}
