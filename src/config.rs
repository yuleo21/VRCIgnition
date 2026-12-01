use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LISTEN_PORT: u16 = 9001;
pub const DEFAULT_WATCH_INTERVAL_MS: u64 = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DestinationConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub enabled: bool,
    pub exe_path: String,
    pub args_template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub start_on_hmd_connect: bool,
    pub stop_on_hmd_disconnect: bool,
    pub start_on_steamvr_start: bool,
    pub stop_on_steamvr_stop: bool,
}

impl Default for DestinationConfig {
    fn default() -> Self {
        Self {
            name: "Destination".to_string(),
            host: "127.0.0.1".to_string(),
            port: 9001,
            enabled: true,
            exe_path: String::new(),
            args_template: String::new(),
            working_dir: None,
            start_on_hmd_connect: false,
            stop_on_hmd_disconnect: false,
            start_on_steamvr_start: false,
            stop_on_steamvr_stop: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub listen_port: u16,
    pub watch_interval_ms: u64,
    pub auto_oscquery_fallback: bool,
    pub destinations: Vec<DestinationConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
            watch_interval_ms: DEFAULT_WATCH_INTERVAL_MS,
            auto_oscquery_fallback: false,
            destinations: Vec::new(),
        }
    }
}

pub struct LoadResult {
    pub config: AppConfig,
    pub path: PathBuf,
    pub warning: Option<String>,
}

pub fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

pub fn load_config() -> LoadResult {
    let path = config_file_path();
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
            Ok(mut config) => {
                let mut warning = None;
                if config.listen_port == 0 {
                    config.listen_port = DEFAULT_LISTEN_PORT;
                    warning = Some(format!(
                        "Invalid listen port in config; using default ({DEFAULT_LISTEN_PORT})"
                    ));
                }
                if config.watch_interval_ms == 0 {
                    config.watch_interval_ms = DEFAULT_WATCH_INTERVAL_MS;
                }
                LoadResult {
                    config,
                    path,
                    warning,
                }
            }
            Err(err) => LoadResult {
                config: AppConfig::default(),
                path: path.clone(),
                warning: Some(format!(
                    "Config file is corrupted; started with defaults ({}): {err}",
                    path.display()
                )),
            },
        },
        Err(err) if err.kind() == ErrorKind::NotFound => LoadResult {
            config: AppConfig::default(),
            path,
            warning: None,
        },
        Err(err) => LoadResult {
            config: AppConfig::default(),
            path: path.clone(),
            warning: Some(format!(
                "Failed to read config file; started with defaults ({}): {err}",
                path.display()
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_fallback_field_still_loads() {
        let raw = r#"{"listen_port": 9001, "watch_interval_ms": 2000, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(!config.auto_oscquery_fallback);
        assert_eq!(config.listen_port, 9001);
    }
}

pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config)
        .map_err(|err| format!("Failed to serialize config: {err}"))?;
    std::fs::write(path, json)
        .map_err(|err| format!("Failed to save config file ({}): {err}", path.display()))
}
