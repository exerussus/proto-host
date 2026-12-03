use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "module.json";

/// `module.json` в корне выкладываемой папки модуля.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModuleManifest {
    /// Совпадает с id в `ph deploy`. Пусто — модуль универсальный: один и тот же можно выкатить под разными id.
    pub id: String,
    pub name: String,
    /// Исполняемый файл относительно папки модуля (собранный под linux-x64).
    pub cmd: String,
    pub args: Vec<String>,
    /// Лимит памяти, МБ.
    #[serde(default = "default_memory")]
    pub memory_mb: u32,
    /// Папка со статикой, раздаётся по `/m/<id>/www/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#static: Option<String>,
}

fn default_memory() -> u32 {
    256
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_manifest() {
        let m: ModuleManifest =
            serde_json::from_str(r#"{ "id": "echo", "name": "Эхо", "cmd": "Echo", "static": "www" }"#).unwrap();
        assert_eq!(m.id, "echo");
        assert_eq!(m.memory_mb, 256);
        assert_eq!(m.r#static.as_deref(), Some("www"));
    }
}
