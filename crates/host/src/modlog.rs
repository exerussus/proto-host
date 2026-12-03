use crate::clock;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Лог модуля: строки stdout/stderr с временем, файл по кругу (2 МБ, одна старая копия). Формат прежнего хоста.
pub struct ModuleLog {
    file: PathBuf,
    old: PathBuf,
    lock: Mutex<()>,
}

impl ModuleLog {
    pub fn new(dir: PathBuf) -> ModuleLog {
        let _ = std::fs::create_dir_all(&dir);
        ModuleLog { file: dir.join("module.log"), old: dir.join("module.1.log"), lock: Mutex::new(()) }
    }

    pub fn write(&self, source: &str, line: &str) {
        let text = format!("{} {source} {line}\n", clock::log_stamp());
        let _guard = self.lock.lock();
        // лог не должен ронять модуль
        if std::fs::metadata(&self.file).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
            let _ = std::fs::rename(&self.file, &self.old);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.file) {
            let _ = f.write_all(text.as_bytes());
        }
    }

    pub fn tail(&self, lines: usize) -> String {
        let lines = lines.clamp(1, 5000);
        let _guard = self.lock.lock();
        let mut result: Vec<String> = Vec::new();
        for file in [&self.file, &self.old] {
            if result.len() >= lines {
                break;
            }
            let Ok(bytes) = std::fs::read(file) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let all: Vec<&str> = text.lines().collect();
            let take = (lines - result.len()).min(all.len());
            let mut chunk: Vec<String> = all[all.len() - take..].iter().map(|s| s.to_string()).collect();
            chunk.append(&mut result);
            result = chunk;
        }
        result.join("\n")
    }
}
