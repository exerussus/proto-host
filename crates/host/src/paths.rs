use std::path::{Path, PathBuf};

/// Раскладка данных хоста. Корень — PROTOHOST_ROOT (по умолчанию /var/lib/proto-host). Совпадает с прежним хостом.
#[derive(Debug, Clone)]
pub struct HostPaths {
    pub root: PathBuf,
}

pub const DEFAULT_ROOT: &str = "/var/lib/proto-host";

impl HostPaths {
    pub fn from_env() -> HostPaths {
        let root =
            std::env::var("PROTOHOST_ROOT").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_ROOT.into());
        HostPaths::new(root)
    }

    pub fn new(root: impl AsRef<Path>) -> HostPaths {
        let root = root.as_ref();
        let root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(root)
        };
        HostPaths { root }
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("host.json")
    }
    pub fn admin_socket(&self) -> PathBuf {
        self.root.join("admin.sock")
    }
    pub fn caddy_config(&self) -> PathBuf {
        self.root.join("caddy.json")
    }
    pub fn modules(&self) -> PathBuf {
        self.root.join("modules")
    }
    pub fn incoming(&self) -> PathBuf {
        self.root.join("incoming")
    }
    pub fn trash(&self) -> PathBuf {
        self.root.join("trash")
    }
    pub fn module(&self, id: &str) -> PathBuf {
        self.modules().join(id)
    }
    pub fn releases(&self, id: &str) -> PathBuf {
        self.module(id).join("releases")
    }
    pub fn release(&self, id: &str, n: i64) -> PathBuf {
        self.releases(id).join(n.to_string())
    }
    pub fn data(&self, id: &str) -> PathBuf {
        self.module(id).join("data")
    }
    pub fn logs(&self, id: &str) -> PathBuf {
        self.module(id).join("logs")
    }
    pub fn state(&self, id: &str) -> PathBuf {
        self.module(id).join("state.json")
    }
    pub fn secrets(&self, id: &str) -> PathBuf {
        self.module(id).join("secrets.json")
    }
    pub fn backups_root(&self) -> PathBuf {
        self.root.join("backups")
    }
    pub fn backups(&self, id: &str) -> PathBuf {
        self.backups_root().join(id)
    }

    /// Новое имя в корзине. Саму корзину могли удалить ради места — она создаётся.
    pub fn trash_entry(&self, name: &str) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(self.trash())?;
        let (stamp, suffix) = (crate::clock::file_stamp(), crate::supervisor::rand_suffix());
        Ok(self.trash().join(format!("{name}-{stamp}-{}", &suffix[..6])))
    }

    pub fn ensure_base(&self) -> std::io::Result<()> {
        for dir in [self.root.clone(), self.modules(), self.incoming(), self.trash(), self.backups_root()] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Права папок хоста при изоляции: через корень и modules можно только пройти (модули — к своим папкам,
    /// Caddy — к статике), служебное закрыто.
    pub fn secure_base(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let set = |p: PathBuf, mode: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
        set(self.root.clone(), 0o711)?;
        set(self.modules(), 0o711)?;
        for dir in [self.incoming(), self.trash(), self.backups_root()] {
            set(dir, 0o700)?;
        }
        if self.config().exists() {
            set(self.config(), 0o600)?;
        }
        Ok(())
    }
}

/// Путь внутри папки или `None`, если он выходит за неё (`..`, абсолютный путь).
pub fn resolve_inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let rel = Path::new(relative);
    let mut out = dir.to_path_buf();
    for c in rel.components() {
        match c {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside() {
        let d = Path::new("/r");
        assert_eq!(resolve_inside(d, "a/b").unwrap(), Path::new("/r/a/b"));
        assert_eq!(resolve_inside(d, "./a").unwrap(), Path::new("/r/a"));
        assert!(resolve_inside(d, "../x").is_none());
        assert!(resolve_inside(d, "/etc/passwd").is_none());
        assert!(resolve_inside(d, "a/../../x").is_none());
    }
}
