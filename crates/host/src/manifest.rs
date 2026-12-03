use crate::bad;
use crate::error::HostResult;
use crate::files::read_json;
use crate::paths::resolve_inside;
use protohost_contracts::{is_valid_id, ModuleManifest, ID_RULE, MANIFEST_FILE};
use std::path::Path;

/// Прочитать и проверить module.json. Пустой id — модуль универсальный, id берётся из выкатки; заданный — обязан совпасть.
pub fn read(dir: &Path, module_id: &str) -> HostResult<ModuleManifest> {
    let file = dir.join(MANIFEST_FILE);
    if !file.is_file() {
        bad!("в папке модуля нет module.json");
    }
    let mut m: ModuleManifest = match read_json(&file) {
        Ok(Some(m)) => m,
        Ok(None) => bad!("в папке модуля нет module.json"),
        Err(e) => bad!("module.json: {e}"),
    };
    if m.id.is_empty() {
        m.id = module_id.to_string();
    } else if !is_valid_id(&m.id) {
        bad!("module.json: {ID_RULE}");
    } else if m.id != module_id {
        bad!("в module.json id «{}», а выкатывается «{module_id}»", m.id);
    }
    if m.cmd.trim().is_empty() {
        bad!("module.json: не задан cmd");
    }
    let Some(exe) = resolve_inside(dir, &m.cmd) else {
        bad!("module.json: cmd указывает за пределы папки модуля")
    };
    if !exe.is_file() {
        bad!("module.json: нет файла {}", m.cmd);
    }
    if let Some(s) = m.r#static.as_deref().filter(|s| !s.is_empty()) {
        if resolve_inside(dir, s).is_none() {
            bad!("module.json: static указывает за пределы папки модуля");
        }
    }
    Ok(m)
}
