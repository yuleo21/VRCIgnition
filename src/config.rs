use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LISTEN_PORT: u16 = 9001;
pub const DEFAULT_WATCH_INTERVAL_MS: u64 = 2000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TriggerAction {
    #[default]
    None,
    Start,
    Stop,
}

impl TriggerAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Start => "Start",
            Self::Stop => "Stop",
        }
    }
}

fn default_use_osc() -> bool {
    true
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    9001
}

fn default_true() -> bool {
    true
}

fn default_name() -> String {
    "Destination".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DestinationConfig {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub exe_path: String,
    #[serde(default)]
    pub args_template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    // Missing in old config files means the app was an OSC destination.
    #[serde(default = "default_use_osc")]
    pub use_osc: bool,
    #[serde(default)]
    pub on_hmd_connect: TriggerAction,
    #[serde(default)]
    pub on_hmd_disconnect: TriggerAction,
    #[serde(default)]
    pub on_steamvr_start: TriggerAction,
    #[serde(default)]
    pub on_steamvr_stop: TriggerAction,
    // Legacy trigger flags. Read from old config files, never written back.
    #[serde(default, skip_serializing)]
    pub start_on_hmd_connect: bool,
    #[serde(default, skip_serializing)]
    pub stop_on_hmd_disconnect: bool,
    #[serde(default, skip_serializing)]
    pub start_on_steamvr_start: bool,
    #[serde(default, skip_serializing)]
    pub stop_on_steamvr_stop: bool,
}

impl DestinationConfig {
    /// Maps legacy trigger flags onto the per-event actions. A flag only
    /// applies when the matching action is still None, so a user-set None
    /// in a newer config is never overridden.
    pub fn migrate_legacy_triggers(&mut self) {
        if self.on_hmd_connect == TriggerAction::None && self.start_on_hmd_connect {
            self.on_hmd_connect = TriggerAction::Start;
        }
        if self.on_hmd_disconnect == TriggerAction::None && self.stop_on_hmd_disconnect {
            self.on_hmd_disconnect = TriggerAction::Stop;
        }
        if self.on_steamvr_start == TriggerAction::None && self.start_on_steamvr_start {
            self.on_steamvr_start = TriggerAction::Start;
        }
        if self.on_steamvr_stop == TriggerAction::None && self.stop_on_steamvr_stop {
            self.on_steamvr_stop = TriggerAction::Stop;
        }
    }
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
            // New destinations created in the GUI start as launcher-only.
            use_osc: false,
            on_hmd_connect: TriggerAction::None,
            on_hmd_disconnect: TriggerAction::None,
            on_steamvr_start: TriggerAction::None,
            on_steamvr_stop: TriggerAction::None,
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
                for destination in &mut config.destinations {
                    destination.migrate_legacy_triggers();
                }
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

    #[test]
    fn legacy_trigger_flags_migrate_to_actions() {
        let raw = r#"{
            "listen_port": 9001,
            "destinations": [{
                "name": "App",
                "start_on_hmd_connect": true,
                "stop_on_hmd_disconnect": true,
                "start_on_steamvr_start": true,
                "stop_on_steamvr_stop": true
            }]
        }"#;
        let mut config: AppConfig = serde_json::from_str(raw).expect("legacy config must load");
        let dest = &mut config.destinations[0];
        dest.migrate_legacy_triggers();
        assert_eq!(dest.on_hmd_connect, TriggerAction::Start);
        assert_eq!(dest.on_hmd_disconnect, TriggerAction::Stop);
        assert_eq!(dest.on_steamvr_start, TriggerAction::Start);
        assert_eq!(dest.on_steamvr_stop, TriggerAction::Stop);
    }

    #[test]
    fn legacy_flags_are_not_serialized_and_none_survives_resave() {
        let raw = r#"{
            "destinations": [{
                "name": "App",
                "start_on_hmd_connect": true,
                "stop_on_steamvr_stop": true
            }]
        }"#;
        let mut config: AppConfig = serde_json::from_str(raw).expect("legacy config must load");
        config.destinations[0].migrate_legacy_triggers();
        assert_eq!(config.destinations[0].on_hmd_connect, TriggerAction::Start);

        // The user turns the migrated action back off.
        config.destinations[0].on_hmd_connect = TriggerAction::None;

        let saved = serde_json::to_string(&config).expect("serialize");
        assert!(
            !saved.contains("start_on_hmd_connect"),
            "legacy flags must not be written back: {saved}"
        );
        assert!(
            !saved.contains("stop_on_steamvr_stop"),
            "legacy flags must not be written back: {saved}"
        );

        let mut reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        reloaded.destinations[0].migrate_legacy_triggers();
        assert_eq!(reloaded.destinations[0].on_hmd_connect, TriggerAction::None);
        assert_eq!(reloaded.destinations[0].on_steamvr_stop, TriggerAction::Stop);
    }

    #[test]
    fn use_osc_defaults_to_true_for_old_configs() {
        let raw = r#"{"destinations": [{"name": "App", "exe_path": "C:\\app.exe"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(config.destinations[0].use_osc);
    }

    #[test]
    fn use_osc_false_is_preserved() {
        let raw = r#"{"destinations": [{"name": "App", "use_osc": false}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(!config.destinations[0].use_osc);
    }

    #[test]
    fn new_destination_defaults_to_no_osc() {
        assert!(!DestinationConfig::default().use_osc);
    }
}

pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config)
        .map_err(|err| format!("Failed to serialize config: {err}"))?;
    std::fs::write(path, json)
        .map_err(|err| format!("Failed to save config file ({}): {err}", path.display()))
}
