use std::fmt;

/// Ошибка для клиента админ-API: текст и HTTP-статус.
#[derive(Debug)]
pub struct HostError {
    pub status: u16,
    pub message: String,
}

impl HostError {
    pub fn bad(message: impl Into<String>) -> Self {
        HostError { status: 400, message: message.into() }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        HostError { status: 404, message: message.into() }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        HostError { status: 500, message: message.into() }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<std::io::Error> for HostError {
    fn from(e: std::io::Error) -> Self {
        HostError::internal(e.to_string())
    }
}

pub type HostResult<T> = Result<T, HostError>;

/// `return Err(HostError::bad(format!(…)))`
#[macro_export]
macro_rules! bad {
    ($($arg:tt)*) => { return Err($crate::error::HostError::bad(format!($($arg)*))) };
}
