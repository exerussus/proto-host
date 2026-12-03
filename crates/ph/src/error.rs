use std::fmt;

/// Ошибка для человека: печатается как есть после «ошибка: ».
#[derive(Debug)]
pub struct PhError {
    pub message: String,
    /// Код выхода: 1 — ошибка, 2 — неверные аргументы.
    pub code: i32,
}

impl PhError {
    pub fn new(message: impl Into<String>) -> Self {
        PhError { message: message.into(), code: 1 }
    }

    pub fn usage(usage: impl AsRef<str>) -> Self {
        PhError { message: format!("использование: {}", usage.as_ref()), code: 2 }
    }
}

impl fmt::Display for PhError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<std::io::Error> for PhError {
    fn from(e: std::io::Error) -> Self {
        PhError::new(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, PhError>;

/// `Err(PhError::new(format!(…)))`
#[macro_export]
macro_rules! fail {
    ($($arg:tt)*) => { return Err($crate::error::PhError::new(format!($($arg)*))) };
}
