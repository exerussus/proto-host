use serde::{Deserialize, Serialize};

/// Состояния модуля.
pub mod states {
    pub const OFF: &str = "off";
    pub const STARTING: &str = "starting";
    pub const RUNNING: &str = "running";
    pub const RESTARTING: &str = "restarting";
    pub const CRASHED: &str = "crashed";
    pub const NO_RELEASE: &str = "no-release";
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModuleStatus {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub state: String,
    pub release: i64,
    pub releases: Vec<i64>,
    pub pid: Option<i64>,
    pub memory_mb: i64,
    pub memory_limit_mb: i64,
    pub restarts: i64,
    pub last_error: Option<String>,
    pub started_at: Option<String>,
    pub url: String,
    /// Свои домены модуля и адреса по ним.
    pub domains: Vec<String>,
    pub domain_urls: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostStatus {
    pub version: String,
    pub url: String,
    pub uptime_seconds: i64,
    pub disk_free_mb: i64,
    pub modules: Vec<ModuleStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorResponse {
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dotnet_status() {
        let json = r#"{
          "version": "0.2.0", "url": "https://api.example.com:8443", "uptimeSeconds": 90061, "diskFreeMb": 20480,
          "modules": [{ "id": "echo", "name": "Эхо", "enabled": true, "state": "running", "release": 3,
            "releases": [1,2,3], "pid": 1234, "memoryMb": 40, "memoryLimitMb": 256, "restarts": 0,
            "lastError": null, "startedAt": "2026-12-01T10:00:00+00:00", "url": "https://api.example.com:8443/m/echo/",
            "domains": [], "domainUrls": [] }]
        }"#;
        let s: HostStatus = serde_json::from_str(json).unwrap();
        assert_eq!(s.uptime_seconds, 90061);
        assert_eq!(s.modules[0].memory_limit_mb, 256);
        assert_eq!(s.modules[0].state, states::RUNNING);
    }
}
