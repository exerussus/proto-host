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
/// Одна публикация целиком.
const MAX_SITE: u64 = 8 * 1024 * 1024 * 1024;
const UPLOAD_TTL: Duration = Duration::from_secs(3600);
/// Незаконченных публикаций одного сайта: план большого сайта — мегабайты памяти.
const MAX_UPLOADS: usize = 4;
/// proto-site.json целиком попадает в конфиг Caddy.
const MAX_SETTINGS: u64 = 256 * 1024;
/// Больше не сжимается заранее: сжатие идёт в памяти.
const MAX_PRECOMPRESS: u64 = 32 * 1024 * 1024;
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
    plan: Arc<PublishPlan>,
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
    /// Публикации, откаты и удаление сайтов — по очереди.
    pub gate: tokio::sync::Mutex<()>,
    /// Чтение, правка и запись site.json — одним действием, кто бы ни менял: ключи, домены, релиз. Держится
    /// коротко, внутри — только работа с самим файлом.
    state_lock: Mutex<()>,
    uploads: Mutex<HashMap<String, Upload>>,
    /// Место на диске, обещанное идущим сейчас распаковкам.
    reserved: Mutex<u64>,
}

/// Обещанное место; освобождается вместе с распаковкой.
struct Reserve<'a>(&'a Mutex<u64>, u64);

impl Drop for Reserve<'_> {
    fn drop(&mut self) {
        *lock(self.0) -= self.1;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

impl Sites {
    pub fn new(paths: HostPaths, config: Arc<HostConfig>) -> Sites {
        Sites {
            paths,
            config,
            gate: tokio::sync::Mutex::new(()),
            state_lock: Mutex::new(()),
            uploads: Mutex::new(HashMap::new()),
            reserved: Mutex::new(0),
        }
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
        let _one = lock(&self.state_lock);
        let mut s = self.state(id)?;
        f(&mut s)?;
        self.save_state(id, &s)?;
        Ok(s)
    }

    pub fn release_meta(&self, id: &str, n: i64) -> Option<ReleaseMeta> {
        files::read_json(&self.release_meta_path(id, n)).ok().flatten()
    }

    /// Файл на месте и той длины, что в плане (после пропажи питания мог остаться пустым).
    fn has_blob(&self, id: &str, f: &protohost_contracts::PublishFile) -> bool {
        std::fs::metadata(self.blobs(id).join(&f.sha256)).is_ok_and(|m| m.is_file() && m.len() == f.size)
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
            url: s.domains.first().map(|d| self.config.domain_url(d)).unwrap_or_default(),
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
        let mut total = 0u64;
        for f in &plan.files {
            total = total.saturating_add(f.size);
            if total > MAX_SITE {
                bad!("сайт больше {} ГБ", MAX_SITE >> 30);
            }
            if !is_valid_site_path(&f.path) {
                bad!("недопустимый путь «{}»", f.path);
            }
            if !is_sha256_hex(&f.sha256) {
                bad!("{}: неверный SHA-256", f.path);
            }
            if f.path == SITE_SETTINGS_FILE && f.size > MAX_SETTINGS {
                bad!("{SITE_SETTINGS_FILE}: больше {} КБ", MAX_SETTINGS / 1024);
            }
            if f.size > MAX_FILE {
                bad!("{}: больше {} МБ", f.path, MAX_FILE / 1024 / 1024);
            }
            if !seen.insert(f.path.as_str()) {
                bad!("путь дважды: {}", f.path);
            }
        }
        let new = lock(&self.state_lock);
        if !self.exists(id) {
            std::fs::create_dir_all(self.dir(id).join("releases"))?;
            std::fs::create_dir_all(self.blobs(id))?;
            files::chmod(&self.dir(id), 0o711)?;
            files::chmod(&self.dir(id).join("releases"), 0o755)?;
            files::chmod(&self.blobs(id), 0o700)?;
            self.save_state(id, &SiteState::default())?;
        }
        drop(new);

        let upload = random_token(16);
        let mut ups = lock(&self.uploads);
        ups.retain(|_, u| u.created.elapsed() < UPLOAD_TTL);
        let mut mine: Vec<(Instant, String)> =
            ups.iter().filter(|(_, u)| u.site == id).map(|(k, u)| (u.created, k.clone())).collect();
        mine.sort();
        for (_, k) in mine.iter().rev().skip(MAX_UPLOADS - 1) {
            ups.remove(k);
        }
        let plan = Arc::new(plan);
        let u = Upload { site: id.to_string(), plan: plan.clone(), created: Instant::now(), by: by.to_string() };
        ups.insert(upload.clone(), u);
        drop(ups);
        // после записи плана: уборка уже видит, что эти файлы нужны, и не удалит их
        let missing: BTreeSet<String> =
            plan.files.iter().filter(|f| !self.has_blob(id, f)).map(|f| f.sha256.clone()).collect();
        Ok(PlanAnswer { upload, missing: missing.into_iter().collect() })
    }

    pub fn check_upload(&self, id: &str, upload: &str) -> HostResult<()> {
        self.upload_of(id, upload).map(|_| ())
    }

    fn upload_of(&self, id: &str, upload: &str) -> HostResult<(Arc<PublishPlan>, String)> {
        let ups = lock(&self.uploads);
        match ups.get(upload) {
            Some(u) if u.site == id && u.created.elapsed() < UPLOAD_TTL => Ok((u.plan.clone(), u.by.clone())),
            _ => Err(HostError::not_found("публикация не найдена или устарела — начните заново")),
        }
    }

    /// Шаг 2: zip недостающих файлов (имя в архиве = SHA-256). Каждый проверяется по содержимому.
    pub fn pack(&self, id: &str, upload: &str, zip: &Path) -> HostResult<usize> {
        let (plan, _) = self.upload_of(id, upload)?;
        let wanted: HashMap<&str, _> = plan.files.iter().map(|f| (f.sha256.as_str(), f)).collect();
        let blobs = self.blobs(id);
        let file = std::fs::File::open(zip)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|_| HostError::bad("это не zip-архив"))?;
        if archive.len() > MAX_FILES {
            bad!("в архиве слишком много файлов: больше {MAX_FILES}");
        }
        // место проверяется до распаковки: сжатый архив раскрывается в тысячу раз
        let mut need: HashMap<&str, u64> = HashMap::new();
        for f in plan.files.iter().filter(|f| !self.has_blob(id, f)) {
            need.insert(&f.sha256, f.size);
        }
        let need: u64 = need.values().sum();
        let _reserve = {
            let mut reserved = lock(&self.reserved);
            let (free, total) = files::disk_space(&blobs);
            // двадцатая часть диска остаётся модулям: публикации не должны занять всё
            if need > 0 && reserved.saturating_add(need).saturating_add(total / 20) > free {
                return Err(HostError {
                    status: 507, message: "на сервере не хватает места для публикации".into()
                });
            }
            *reserved += need;
            Reserve(&self.reserved, need)
        };
        let mut stored = 0;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| HostError::bad(format!("архив: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let sha = entry.name().to_string();
            let Some(f) = wanted.get(sha.as_str()).copied() else {
                bad!("в архиве лишний файл «{sha}»")
            };
            let path = &f.path;
            if self.has_blob(id, f) {
                continue;
            }
            let tmp = blobs.join(format!(".{sha}.{}", random_token(4)));
            let result = (|| -> HostResult<()> {
                let mut out = std::fs::File::create(&tmp)?;
                let mut hasher = Sha256::new();
                let mut size = 0u64;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = entry.read(&mut buf).map_err(|e| HostError::bad(format!("архив: {e}")))?;
                    if n == 0 {
                        break;
                    }
                    // настоящий размер, а не из заголовка архива: его пишет отправитель
                    size += n as u64;
                    if size > f.size {
                        bad!("{path}: больше, чем указано в плане");
                    }
                    hasher.update(&buf[..n]);
                    out.write_all(&buf[..n])?;
                }
                let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
                if got != sha || size != f.size {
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
        if stored > 0 {
            // релиз ссылается на эти файлы: они должны быть на диске раньше записи о нём
            files::sync_dir_fs(&blobs)?;
        }
        Ok(stored)
    }

    /// Шаг 3: собрать релиз из файлов плана и переключить сайт на него.
    pub fn commit(&self, id: &str, upload: &str) -> HostResult<i64> {
        let (plan, by) = self.upload_of(id, upload)?;
        let blobs = self.blobs(id);
        for f in &plan.files {
            if !self.has_blob(id, f) {
                bad!("на сервере нет файла {} — отправьте недостающие", f.path);
            }
        }
        let state = self.state(id)?;
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        let mut settings = SiteSettings::default();
        let mut settings_sha = None;
        if plan.mode == "add" && state.current > 0 {
            // без описания прежнего релиза «добавить» превратилось бы в «заменить всё»
            let Some(prev) = self.release_meta(id, state.current) else {
                bad!("описание релиза {} не читается — опубликуйте сайт целиком, без --add", state.current);
            };
            map = prev.files;
            settings = prev.settings;
            settings_sha = prev.settings_sha;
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

        // номер больше и записанных, и лежащих на диске: остаток прерванной публикации не мешает следующей
        let on_disk = files::numbered(&self.dir(id).join("releases")).into_iter().max().unwrap_or(0);
        let n = state.releases.iter().max().copied().unwrap_or(0).max(on_disk) + 1;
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
                if gz.is_file() && !is_whole_gz(&gz, &blob) {
                    files::remove_file_quiet(&gz);
                    precompress(&blob);
                }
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

        let state = self.update_state(id, |s| {
            let previous = s.current;
            s.releases.push(n);
            s.current = n;
            s.releases = files::keep_newest(&s.releases, n, previous, KEEP_RELEASES);
            Ok(())
        })?;
        for old in files::numbered(&self.dir(id).join("releases")) {
            if !state.releases.contains(&old) {
                files::remove_dir_quiet(&self.release_dir(id, old));
                files::remove_file_quiet(&self.release_meta_path(id, old));
            }
        }
        lock(&self.uploads).remove(upload);
        self.collect_garbage(id);
        Ok(n)
    }

    /// Уборка всех сайтов: публикации, которые начали и бросили, места не занимают.
    pub fn clean(&self) {
        for id in self.ids() {
            self.collect_garbage(&id);
        }
    }

    /// Удалить файлы, на которые не ссылается ни хранимый релиз, ни начатая публикация.
    fn collect_garbage(&self, id: &str) {
        let Ok(state) = self.state(id) else { return };
        let mut used: BTreeSet<String> = BTreeSet::new();
        for n in &state.releases {
            // описание не читается — неизвестно, что ему нужно: ничего не удалять
            let Some(m) = self.release_meta(id, *n) else { return };
            used.extend(m.files.into_values());
            used.extend(m.settings_sha);
        }
        // держится до конца: новая публикация объявит свои файлы либо раньше уборки, либо после неё
        let ups = lock(&self.uploads);
        for u in ups.values().filter(|u| u.site == id && u.created.elapsed() < UPLOAD_TTL) {
            used.extend(u.plan.files.iter().map(|f| f.sha256.clone()));
        }
        let Ok(rd) = std::fs::read_dir(self.blobs(id)) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let sha = name.strip_suffix(".gz").unwrap_or(&name);
            let abandoned = (name.starts_with('.') || name.contains(".tmp"))
                && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d > UPLOAD_TTL));
            if abandoned || (is_sha256_hex(sha) && !used.contains(sha)) {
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
        let _one = lock(&self.state_lock);
        self.state(id)?;
        let target = self.paths.trash_entry(&format!("site-{id}"))?;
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
    if std::fs::metadata(blob).map(|m| m.len() > MAX_PRECOMPRESS).unwrap_or(true) {
        return;
    }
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
        // целиком или никак: обрезанную копию Caddy отдавал бы вместо файла
        let tmp = files::temp_name(&target);
        let done = std::fs::write(&tmp, gz)
            .and_then(|()| files::chmod(&tmp, 0o644))
            .and_then(|()| std::fs::rename(&tmp, &target));
        if done.is_err() {
            files::remove_file_quiet(&tmp);
        }
    }
}

/// Сжатая копия дописана: последние 4 байта gzip — длина исходного файла.
fn is_whole_gz(gz: &Path, blob: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    let read = || -> std::io::Result<bool> {
        let mut f = std::fs::File::open(gz)?;
        f.seek(SeekFrom::End(-4))?;
        let mut len = [0u8; 4];
        f.read_exact(&mut len)?;
        Ok(u64::from(u32::from_le_bytes(len)) == std::fs::metadata(blob)?.len())
    };
    read().unwrap_or(false)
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

    fn site(name: &str) -> (Sites, PathBuf) {
        let root = std::env::temp_dir().join(format!("ph-sites-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = HostPaths::new(&root);
        paths.ensure_base().unwrap();
        (Sites::new(paths, Arc::new(HostConfig::default())), root)
    }

    fn plan_of(files: &[(&str, &str)]) -> PublishPlan {
        let files = files
            .iter()
            .map(|(p, t)| protohost_contracts::PublishFile {
                path: p.to_string(),
                sha256: sha256_hex(t.as_bytes()),
                size: t.len() as u64,
            })
            .collect();
        PublishPlan { mode: "replace".into(), files }
    }

    fn zip_of(root: &Path, texts: &[&str]) -> PathBuf {
        let path = root.join("incoming/x.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for t in texts {
            z.start_file(sha256_hex(t.as_bytes()), zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(t.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        path
    }

    fn publish(s: &Sites, root: &Path, text: &str) -> HostResult<i64> {
        let a = s.plan("x", plan_of(&[("index.html", text)]), "t")?;
        s.pack("x", &a.upload, &zip_of(root, &[text]))?;
        s.commit("x", &a.upload)
    }

    #[test]
    fn rolled_back_release_survives_publish() {
        let (s, root) = site("keep");
        for i in 1..=5 {
            assert_eq!(publish(&s, &root, &format!("v{i}")).unwrap(), i);
        }
        s.rollback("x", Some(1)).unwrap();
        publish(&s, &root, "v6").unwrap();
        assert_eq!(s.state("x").unwrap().releases, [1, 3, 4, 5, 6]);
        assert!(root.join("sites/x/releases/1/index.html").is_file());
        assert!(!root.join("sites/x/releases/2").exists());
        // остаток прерванной публикации не мешает
        std::fs::create_dir_all(root.join("sites/x/releases/7/junk")).unwrap();
        assert_eq!(publish(&s, &root, "v7").unwrap(), 8);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn upload_is_checked_by_real_size() {
        let (s, root) = site("size");
        let mut plan = plan_of(&[("a.txt", "длинное содержимое")]);
        plan.files[0].size = 3;
        let a = s.plan("x", plan, "t").unwrap();
        assert!(s.pack("x", &a.upload, &zip_of(&root, &["длинное содержимое"])).is_err());
        let blobs: Vec<_> = std::fs::read_dir(root.join("sites/x/blobs")).unwrap().collect();
        assert!(blobs.is_empty(), "после отказа ничего не осталось");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parallel_publish_and_limits() {
        let (s, root) = site("par");
        let a = s.plan("x", plan_of(&[("a.txt", "A")]), "t").unwrap();
        s.pack("x", &a.upload, &zip_of(&root, &["A"])).unwrap();
        publish(&s, &root, "B").unwrap();
        s.commit("x", &a.upload).expect("уборка не тронула файлы начатой публикации");
        let first = s.plan("x", plan_of(&[("a.txt", "A")]), "t").unwrap();
        for _ in 0..MAX_UPLOADS {
            s.plan("x", plan_of(&[("a.txt", "A")]), "t").unwrap();
        }
        assert!(s.check_upload("x", &first.upload).is_err());
        assert!(lock(&s.uploads).len() <= MAX_UPLOADS);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn abandoned_publish_is_cleaned() {
        let (s, root) = site("gone");
        let blobs = || std::fs::read_dir(root.join("sites/x/blobs")).unwrap().count();
        let a = s.plan("x", plan_of(&[("a.txt", "A")]), "t").unwrap();
        s.pack("x", &a.upload, &zip_of(&root, &["A"])).unwrap();
        s.clean();
        assert_eq!(blobs(), 1, "публикация ещё идёт");
        lock(&s.uploads).clear();
        s.clean();
        assert_eq!(blobs(), 0);
        let mut huge = plan_of(&[("a", "1"), ("b", "2")]);
        huge.files = (0..17)
            .map(|i| protohost_contracts::PublishFile {
                path: format!("f{i}"),
                sha256: format!("{i:064x}"),
                size: MAX_FILE,
            })
            .collect();
        assert!(s.plan("x", huge, "t").is_err(), "сумма размеров ограничена");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn revoked_key_stays_revoked() {
        let (s, root) = site("keys");
        publish(&s, &root, "0").unwrap();
        let s = Arc::new(s);
        for i in 0..30 {
            s.new_key("x", "ci").unwrap();
            let t = {
                let s = s.clone();
                std::thread::spawn(move || {
                    s.update_state("x", |st| {
                        st.domains = vec![format!("d{i}.example.com")];
                        Ok(())
                    })
                })
            };
            s.revoke_key("x", "ci").unwrap();
            t.join().unwrap().unwrap();
            let st = s.state("x").unwrap();
            assert!(st.keys.is_empty());
            assert_eq!(st.domains, [format!("d{i}.example.com")]);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn truncated_gz_is_rebuilt() {
        let (s, root) = site("gz");
        let text = "body { color: red }\n".repeat(200);
        let go = |s: &Sites| {
            let a = s.plan("x", plan_of(&[("a.css", &text)]), "t").unwrap();
            s.pack("x", &a.upload, &zip_of(&root, &[&text])).unwrap();
            s.commit("x", &a.upload).unwrap()
        };
        go(&s);
        let gz = root.join(format!("sites/x/blobs/{}.gz", sha256_hex(text.as_bytes())));
        let whole = std::fs::read(&gz).unwrap();
        std::fs::remove_file(&gz).unwrap();
        std::fs::write(&gz, &whole[..whole.len() / 2]).unwrap();
        let n = go(&s);
        assert_eq!(std::fs::read(root.join(format!("sites/x/releases/{n}/a.css.gz"))).unwrap(), whole);
        let _ = std::fs::remove_dir_all(root);
    }
}
