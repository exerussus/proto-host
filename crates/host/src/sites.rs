//! Сайты: статика без своего процесса. Файлы хранятся по SHA-256 (`blobs/`), релиз — папка из жёстких ссылок на них:
//! релиз почти не занимает места, откат мгновенный, раздаёт Caddy. Сжатые копии (`.gz`) готовятся при публикации.

use crate::config::HostConfig;
use crate::error::{HostError, HostResult};
use crate::paths::HostPaths;
use crate::{bad, clock, files};
use base64::Engine;
use protohost_contracts::{
    is_sha256_hex, is_valid_id, is_valid_site_path, PlanAnswer, PublishPlan, SiteReleaseInfo, SiteRoute, SiteSettings,
    SiteStatus, ID_RULE, SITE_SETTINGS_FILE,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEEP_RELEASES: usize = 5;
const MAX_FILE: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 50_000;
const UPLOAD_TTL: Duration = Duration::from_secs(3600);
/// Что стоит сжимать заранее.
const COMPRESSIBLE: [&str; 16] = [
    "html",
    "htm",
    "css",
    "js",
    "mjs",
    "json",
    "svg",
    "txt",
    "xml",
    "wasm",
    "map",
    "csv",
    "md",
    "ico",
    "ttf",
    "webmanifest",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteState {
    pub current: i64,
    pub releases: Vec<i64>,
    pub domains: Vec<String>,
    pub aliases: Vec<String>,
    pub routes: Vec<SiteRoute>,
    pub keys: Vec<SiteKey>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteKey {
    pub name: String,
    /// SHA-256 ключа (hex).
    pub hash: String,
    pub created: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReleaseMeta {
    pub release: i64,
    /// путь → SHA-256
    pub files: BTreeMap<String, String>,
    pub bytes: u64,
    pub published_at: String,
    pub by: String,
    pub settings: SiteSettings,
    /// SHA-256 файла proto-site.json этого релиза (чтобы не удалять и не пересылать его снова).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_sha: Option<String>,
}

struct Upload {
    site: String,
    plan: PublishPlan,
    created: Instant,
    by: String,
}

/// Что нужно Caddy о сайте.
#[derive(Debug, Clone)]
pub struct SiteRouteInfo {
    pub id: String,
    pub root: PathBuf,
    pub settings: SiteSettings,
    pub has_404: bool,
    pub domains: Vec<String>,
    pub aliases: Vec<String>,
    /// (путь, модуль)
    pub routes: Vec<(String, String)>,
}

pub struct Sites {
    paths: HostPaths,
    config: Arc<HostConfig>,
    pub gate: tokio::sync::Mutex<()>,
    uploads: Mutex<HashMap<String, Upload>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

impl Sites {
    pub fn new(paths: HostPaths, config: Arc<HostConfig>) -> Sites {
        Sites { paths, config, gate: tokio::sync::Mutex::new(()), uploads: Mutex::new(HashMap::new()) }
    }

    fn root(&self) -> PathBuf {
        self.paths.root.join("sites")
    }
    fn dir(&self, id: &str) -> PathBuf {
        self.root().join(id)
    }
    fn state_path(&self, id: &str) -> PathBuf {
        self.dir(id).join("site.json")
    }
    fn blobs(&self, id: &str) -> PathBuf {
        self.dir(id).join("blobs")
    }
    fn release_dir(&self, id: &str, n: i64) -> PathBuf {
        self.dir(id).join("releases").join(n.to_string())
    }
    fn release_meta_path(&self, id: &str, n: i64) -> PathBuf {
        self.dir(id).join("releases").join(format!("{n}.json"))
    }

    pub fn ensure_base(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.root())?;
        files::chmod(&self.root(), 0o711)
    }

    pub fn ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(self.root()) {
            for e in rd.flatten() {
                let id = e.file_name().to_string_lossy().to_string();
                if is_valid_id(&id) && self.state_path(&id).is_file() {
                    out.push(id);
                }
            }
        }
        out.sort();
        out
    }

    pub fn exists(&self, id: &str) -> bool {
        is_valid_id(id) && self.state_path(id).is_file()
    }

    pub fn state(&self, id: &str) -> HostResult<SiteState> {
        if !is_valid_id(id) {
            bad!("{ID_RULE}");
        }
        files::read_json(&self.state_path(id))?.ok_or_else(|| HostError::not_found(format!("сайта {id} нет")))
    }

    fn save_state(&self, id: &str, s: &SiteState) -> HostResult<()> {
        files::write_json(&self.state_path(id), s, 0o600)?;
        Ok(())
    }

    pub fn update_state(&self, id: &str, f: impl FnOnce(&mut SiteState) -> HostResult<()>) -> HostResult<SiteState> {
        let mut s = self.state(id)?;
        f(&mut s)?;
        self.save_state(id, &s)?;
        Ok(s)
    }

    pub fn release_meta(&self, id: &str, n: i64) -> Option<ReleaseMeta> {
        files::read_json(&self.release_meta_path(id, n)).ok().flatten()
    }

    pub fn status(&self, id: &str) -> HostResult<SiteStatus> {
        let s = self.state(id)?;
        let mut releases: Vec<SiteReleaseInfo> = s
            .releases
            .iter()
            .filter_map(|n| self.release_meta(id, *n))
            .map(|m| SiteReleaseInfo {
                release: m.release,
                files: m.files.len(),
                bytes: m.bytes,
                published_at: m.published_at,
                by: m.by,
            })
            .collect();
        releases.sort_by_key(|r| std::cmp::Reverse(r.release));
        Ok(SiteStatus {
            id: id.to_string(),
            release: s.current,
            releases,
            url: format!("{}/s/{id}/", self.config.public_url()),
            domain_urls: s.domains.iter().map(|d| self.config.domain_url(d)).collect(),
            domains: s.domains,
            aliases: s.aliases,
            routes: s.routes,
            keys: s.keys.iter().map(|k| k.name.clone()).collect(),
        })
    }

    // -- публикация -----------------------------------------------------------

    /// Шаг 1: план. Новый сайт создаётся. Ответ — каких файлов (по SHA-256) нет на сервере.
    pub fn plan(&self, id: &str, plan: PublishPlan, by: &str) -> HostResult<PlanAnswer> {
        if !is_valid_id(id) {
            bad!("{ID_RULE}");
        }
        if plan.mode != "replace" && plan.mode != "add" {
            bad!("mode: replace или add");
        }
        if plan.files.is_empty() {
            bad!("нечего публиковать: нет файлов");
        }
        if plan.files.len() > MAX_FILES {
            bad!("слишком много файлов: больше {MAX_FILES}");
        }
        let mut seen = BTreeSet::new();
        for f in &plan.files {
            if !is_valid_site_path(&f.path) {
                bad!("недопустимый путь «{}»", f.path);
            }
            if !is_sha256_hex(&f.sha256) {
                bad!("{}: неверный SHA-256", f.path);
            }
            if f.size > MAX_FILE {
                bad!("{}: больше {} МБ", f.path, MAX_FILE / 1024 / 1024);
            }
            if !seen.insert(f.path.as_str()) {
                bad!("путь дважды: {}", f.path);
            }
        }
        if !self.exists(id) {
            std::fs::create_dir_all(self.dir(id).join("releases"))?;
            std::fs::create_dir_all(self.blobs(id))?;
            files::chmod(&self.dir(id), 0o711)?;
            files::chmod(&self.dir(id).join("releases"), 0o755)?;
            files::chmod(&self.blobs(id), 0o700)?;
            self.save_state(id, &SiteState::default())?;
        }
        let blobs = self.blobs(id);
        let missing: BTreeSet<String> =
            plan.files.iter().filter(|f| !blobs.join(&f.sha256).is_file()).map(|f| f.sha256.clone()).collect();

        let upload = random_token(16);
        let mut ups = lock(&self.uploads);
        ups.retain(|_, u| u.created.elapsed() < UPLOAD_TTL);
        ups.insert(upload.clone(), Upload { site: id.to_string(), plan, created: Instant::now(), by: by.to_string() });
        Ok(PlanAnswer { upload, missing: missing.into_iter().collect() })
    }

    fn upload_of(&self, id: &str, upload: &str) -> HostResult<(PublishPlan, String)> {
        let ups = lock(&self.uploads);
        match ups.get(upload) {
            Some(u) if u.site == id && u.created.elapsed() < UPLOAD_TTL => Ok((u.plan.clone(), u.by.clone())),
            _ => Err(HostError::not_found("публикация не найдена или устарела — начните заново")),
        }
    }

    /// Шаг 2: zip недостающих файлов (имя в архиве = SHA-256). Каждый проверяется по содержимому.
    pub fn pack(&self, id: &str, upload: &str, zip: &Path) -> HostResult<usize> {
        let (plan, _) = self.upload_of(id, upload)?;
        let wanted: HashMap<&str, &str> = plan.files.iter().map(|f| (f.sha256.as_str(), f.path.as_str())).collect();
        let blobs = self.blobs(id);
        let file = std::fs::File::open(zip)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|_| HostError::bad("это не zip-архив"))?;
        let mut stored = 0;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| HostError::bad(format!("архив: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let sha = entry.name().to_string();
            let Some(path) = wanted.get(sha.as_str()) else { bad!("в архиве лишний файл «{sha}»") };
            if blobs.join(&sha).is_file() {
                continue;
            }
            if entry.size() > MAX_FILE {
                bad!("{path}: больше {} МБ", MAX_FILE / 1024 / 1024);
            }
            let tmp = blobs.join(format!(".{sha}.{}", random_token(4)));
            let result = (|| -> HostResult<()> {
                let mut out = std::fs::File::create(&tmp)?;
                let mut hasher = Sha256::new();
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = entry.read(&mut buf).map_err(|e| HostError::bad(format!("архив: {e}")))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    out.write_all(&buf[..n])?;
                }
                let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
                if got != sha {
                    bad!("{path}: содержимое не совпадает с SHA-256 из плана");
                }
                files::chmod(&tmp, 0o644)?;
                std::fs::rename(&tmp, blobs.join(&sha))?;
                if is_compressible(path) {
                    precompress(&blobs.join(&sha));
                }
                Ok(())
            })();
            if result.is_err() {
                files::remove_file_quiet(&tmp);
            }
            result?;
            stored += 1;
        }
        Ok(stored)
    }

    /// Шаг 3: собрать релиз из файлов плана и переключить сайт на него.
    pub fn commit(&self, id: &str, upload: &str) -> HostResult<i64> {
        let (plan, by) = self.upload_of(id, upload)?;
        let blobs = self.blobs(id);
        for f in &plan.files {
            if !blobs.join(&f.sha256).is_file() {
                bad!("на сервере нет файла {} — отправьте недостающие", f.path);
            }
        }
        let state = self.state(id)?;
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        let mut settings = SiteSettings::default();
        let mut settings_sha = None;
        if plan.mode == "add" && state.current > 0 {
            if let Some(prev) = self.release_meta(id, state.current) {
                map = prev.files;
                settings = prev.settings;
                settings_sha = prev.settings_sha;
            }
        }
        for f in &plan.files {
            if f.path == SITE_SETTINGS_FILE {
                let bytes = std::fs::read(blobs.join(&f.sha256))?;
                settings = serde_json::from_slice(strip_bom(&bytes))
                    .map_err(|e| HostError::bad(format!("{SITE_SETTINGS_FILE}: {e}")))?;
                settings.validate().map_err(|e| HostError::bad(format!("{SITE_SETTINGS_FILE}: {e}")))?;
                settings_sha = Some(f.sha256.clone());
            } else {
                map.insert(f.path.clone(), f.sha256.clone());
            }
        }

        let n = state.releases.iter().max().copied().unwrap_or(0) + 1;
        let dir = self.release_dir(id, n);
        let tmp = self.dir(id).join("releases").join(format!(".building-{n}"));
        files::remove_dir_quiet(&tmp);
        let mut bytes = 0u64;
        let built = (|| -> HostResult<()> {
            std::fs::create_dir_all(&tmp)?;
            for (path, sha) in &map {
                let target = tmp.join(path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let blob = blobs.join(sha);
                std::fs::hard_link(&blob, &target)?;
                bytes += std::fs::metadata(&blob).map(|m| m.len()).unwrap_or(0);
                let gz = blobs.join(format!("{sha}.gz"));
                if gz.is_file() && !map.contains_key(&format!("{path}.gz")) {
                    std::fs::hard_link(&gz, tmp.join(format!("{path}.gz")))?;
                }
            }
            files::walk(&tmp, &mut |p, is_dir| if is_dir { files::chmod(p, 0o755) } else { Ok(()) })?;
            std::fs::rename(&tmp, &dir)?;
            Ok(())
        })();
        if let Err(e) = built {
            files::remove_dir_quiet(&tmp);
            return Err(e);
        }
        let meta = ReleaseMeta {
            release: n,
            files: map,
            bytes,
            published_at: clock::iso(clock::now_secs()),
            by,
            settings,
            settings_sha,
        };
        files::write_json(&self.release_meta_path(id, n), &meta, 0o644)?;

        self.update_state(id, |s| {
            s.releases.push(n);
            s.current = n;
            let mut old: Vec<i64> = s.releases.iter().copied().filter(|r| *r != n).collect();
            old.sort_unstable_by(|a, b| b.cmp(a));
            for r in old.into_iter().skip(KEEP_RELEASES - 1) {
                files::remove_dir_quiet(&self.release_dir(id, r));
                files::remove_file_quiet(&self.release_meta_path(id, r));
                s.releases.retain(|x| *x != r);
            }
            Ok(())
        })?;
        lock(&self.uploads).remove(upload);
        self.collect_garbage(id);
        Ok(n)
    }

    /// Удалить файлы, на которые не ссылается ни один хранимый релиз.
    fn collect_garbage(&self, id: &str) {
        let Ok(state) = self.state(id) else { return };
        let mut used: BTreeSet<String> = BTreeSet::new();
        for n in &state.releases {
            if let Some(m) = self.release_meta(id, *n) {
                used.extend(m.files.into_values());
                used.extend(m.settings_sha);
            }
        }
        let Ok(rd) = std::fs::read_dir(self.blobs(id)) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let sha = name.strip_suffix(".gz").unwrap_or(&name);
            if is_sha256_hex(sha) && !used.contains(sha) {
                files::remove_file_quiet(&e.path());
            }
        }
    }

    pub fn rollback(&self, id: &str, to: Option<i64>) -> HostResult<i64> {
        let s = self.state(id)?;
        let target = match to {
            Some(t) if s.releases.contains(&t) => t,
            Some(t) => bad!("у сайта {id} нет релиза {t} (хранятся: {:?})", s.releases),
            None => match s.releases.iter().copied().filter(|r| *r < s.current).max() {
                Some(r) => r,
                None => bad!("откатываться некуда: старших релизов нет"),
            },
        };
        self.update_state(id, |s| {
            s.current = target;
            Ok(())
        })?;
        Ok(target)
    }

    // -- ключи публикации ------------------------------------------------------

    pub fn new_key(&self, id: &str, name: &str) -> HostResult<String> {
        if !is_valid_id(name) {
            bad!("имя ключа: латиница в нижнем регистре, цифры и дефис");
        }
        let key = format!("PHS-{}", random_token(24));
        let hash = sha256_hex(key.as_bytes());
        self.update_state(id, |s| {
            if s.keys.iter().any(|k| k.name == name) {
                bad!("ключ {name} уже есть — сначала отзовите его");
            }
            s.keys.push(SiteKey { name: name.to_string(), hash, created: clock::iso(clock::now_secs()) });
            Ok(())
        })?;
        Ok(key)
    }

    pub fn revoke_key(&self, id: &str, name: &str) -> HostResult<()> {
        self.update_state(id, |s| {
            let before = s.keys.len();
            s.keys.retain(|k| k.name != name);
            if s.keys.len() == before {
                bad!("у сайта {id} нет ключа {name}");
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Имя ключа, если он подходит к сайту.
    pub fn check_key(&self, id: &str, key: &str) -> Option<String> {
        let s = self.state(id).ok()?;
        let hash = sha256_hex(key.as_bytes());
        s.keys.iter().find(|k| constant_eq(k.hash.as_bytes(), hash.as_bytes())).map(|k| k.name.clone())
    }

    // -- прочее ---------------------------------------------------------------

    pub fn remove(&self, id: &str) -> HostResult<()> {
        self.state(id)?;
        let target = self.paths.trash().join(format!("site-{id}-{}", clock::file_stamp()));
        std::fs::rename(self.dir(id), target)?;
        Ok(())
    }

    /// Текущий релиз одним zip (без сжатых копий), вместе с proto-site.json.
    pub fn download(&self, id: &str) -> HostResult<PathBuf> {
        let s = self.state(id)?;
        if s.current == 0 {
            bad!("у сайта {id} ещё нет релизов");
        }
        let meta = self.release_meta(id, s.current).ok_or_else(|| HostError::internal("нет описания релиза"))?;
        let out = self.paths.incoming().join(format!("site-{id}-{}.zip", random_token(6)));
        let blobs = self.blobs(id);
        let write = || -> std::io::Result<()> {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&out)?);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .compression_level(Some(6))
                .large_file(true);
            for (path, sha) in &meta.files {
                zip.start_file(path.as_str(), opts).map_err(std::io::Error::other)?;
                std::io::copy(&mut std::fs::File::open(blobs.join(sha))?, &mut zip)?;
            }
            if meta.settings != SiteSettings::default() {
                zip.start_file(SITE_SETTINGS_FILE, opts).map_err(std::io::Error::other)?;
                zip.write_all(&serde_json::to_vec_pretty(&meta.settings).unwrap_or_default())?;
            }
            zip.finish().map_err(std::io::Error::other)?;
            Ok(())
        };
        if let Err(e) = write() {
            files::remove_file_quiet(&out);
            return Err(e.into());
        }
        Ok(out)
    }

    /// Сайты с релизом — для маршрутов Caddy.
    pub fn route_infos(&self) -> Vec<SiteRouteInfo> {
        let mut out = Vec::new();
        for id in self.ids() {
            let Ok(s) = self.state(&id) else { continue };
            if s.current == 0 {
                continue;
            }
            let Some(meta) = self.release_meta(&id, s.current) else { continue };
            out.push(SiteRouteInfo {
                root: self.release_dir(&id, s.current),
                has_404: meta.files.contains_key("404.html"),
                settings: meta.settings,
                domains: s.domains,
                aliases: s.aliases,
                routes: s.routes.into_iter().map(|r| (r.path, r.module)).collect(),
                id,
            });
        }
        out
    }

    pub fn all_domains(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for id in self.ids() {
            if let Ok(s) = self.state(&id) {
                for d in s.domains.into_iter().chain(s.aliases) {
                    out.push((d, id.clone()));
                }
            }
        }
        out
    }
}

fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)
}

fn is_compressible(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    path.contains('.') && COMPRESSIBLE.contains(&ext.as_str())
}

/// `<blob>.gz`, если сжатие заметно уменьшает файл.
fn precompress(blob: &Path) {
    let Ok(data) = std::fs::read(blob) else { return };
    if data.len() < 256 {
        return;
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    if enc.write_all(&data).is_err() {
        return;
    }
    let Ok(gz) = enc.finish() else { return };
    if gz.len() * 100 < data.len() * 95 {
        let target = PathBuf::from(format!("{}.gz", blob.display()));
        if std::fs::write(&target, gz).is_ok() {
            let _ = files::chmod(&target, 0o644);
        }
    }
}

fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressible() {
        assert!(is_compressible("a/b.js"));
        assert!(is_compressible("index.HTML"));
        assert!(!is_compressible("img.png"));
        assert!(!is_compressible("js"));
    }
}
