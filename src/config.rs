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
    "App".to_string()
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
    // Name of the folder this destination belongs to. Empty means ungrouped.
    // A name that is not in AppConfig::folders is treated as ungrouped.
    #[serde(default)]
    pub folder: String,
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
    // Off unless the user enables it. Config files without this field
    // load as false, and new entries start with it off.
    #[serde(default)]
    pub start_on_launch: bool,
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
            name: "App".to_string(),
            host: "127.0.0.1".to_string(),
            port: 9001,
            enabled: true,
            folder: String::new(),
            exe_path: String::new(),
            args_template: String::new(),
            working_dir: None,
            // New destinations created in the GUI start as launcher-only.
            use_osc: false,
            on_hmd_connect: TriggerAction::None,
            on_hmd_disconnect: TriggerAction::None,
            on_steamvr_start: TriggerAction::None,
            on_steamvr_stop: TriggerAction::None,
            start_on_launch: false,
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
    // On by default by user decision. Config files without this field load
    // as true; an explicitly saved false stays false.
    #[serde(default = "default_true")]
    pub auto_oscquery_fallback: bool,
    // Off unless the user enables it. Config files without this field
    // load as false.
    #[serde(default)]
    pub auto_start_relay: bool,
    // All three default to off: closing the launcher leaves launched
    // apps running, nothing is written to the registry, and closing the
    // window exits. Config files without these fields load as false.
    #[serde(default)]
    pub stop_apps_on_exit: bool,
    #[serde(default)]
    pub start_on_login: bool,
    #[serde(default)]
    pub minimize_to_tray: bool,
    // Optional IPv4 address the OSCQuery fallback advertises instead of
    // the automatically detected one (multi-NIC / VPN setups). Empty
    // means automatic. Config files without this field load as empty.
    #[serde(default)]
    pub advertised_address_override: String,
    pub folders: Vec<String>,
    pub destinations: Vec<DestinationConfig>,
}

impl AppConfig {
    /// Adds a folder. Returns false when the trimmed name is empty or
    /// a folder with that name already exists.
    pub fn add_folder(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.folders.iter().any(|f| f == name) {
            return false;
        }
        self.folders.push(name.to_string());
        true
    }

    /// Renames a folder and updates every destination that uses it.
    /// Returns false when the folder does not exist, or the trimmed new
    /// name is empty or already used by another folder.
    pub fn rename_folder(&mut self, old: &str, new: &str) -> bool {
        let new = new.trim();
        if new.is_empty() || new == old {
            return false;
        }
        if self.folders.iter().any(|f| f == new) {
            return false;
        }
        let Some(slot) = self.folders.iter_mut().find(|f| *f == old) else {
            return false;
        };
        *slot = new.to_string();
        for destination in &mut self.destinations {
            if destination.folder == old {
                destination.folder = new.to_string();
            }
        }
        true
    }

    /// Removes a folder. Its destinations are kept and become ungrouped.
    /// Returns false when the folder does not exist.
    pub fn remove_folder(&mut self, name: &str) -> bool {
        let Some(pos) = self.folders.iter().position(|f| f == name) else {
            return false;
        };
        self.folders.remove(pos);
        for destination in &mut self.destinations {
            if destination.folder == name {
                destination.folder.clear();
            }
        }
        true
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
            watch_interval_ms: DEFAULT_WATCH_INTERVAL_MS,
            auto_oscquery_fallback: true,
            auto_start_relay: false,
            stop_apps_on_exit: false,
            start_on_login: false,
            minimize_to_tray: false,
            advertised_address_override: String::new(),
            folders: Vec::new(),
            destinations: Vec::new(),
        }
    }
}

pub struct LoadResult {
    pub config: AppConfig,
    pub path: PathBuf,
    pub warning: Option<String>,
}

/// A saved listen port of 9000 is ambiguous: the earliest build saved it
/// as its (wrong) default, but a user may also have set it deliberately.
/// The value is kept as saved; this hint only surfaces the fact that
/// VRChat sends OSC on 9001 and receives on 9000, so a leftover default
/// does not fail silently.
pub fn stale_listen_port_hint(listen_port: u16) -> Option<String> {
    if listen_port == 9000 {
        Some(
            "Listen port is 9000. VRChat sends OSC on 9001 and receives on 9000; \
             if 9000 is a leftover from an early version, set the listen port to 9001"
                .to_string(),
        )
    } else {
        None
    }
}

pub fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

pub fn load_config() -> LoadResult {
    load_config_at(config_file_path())
}

fn load_config_at(path: PathBuf) -> LoadResult {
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
                if warning.is_none() {
                    warning = stale_listen_port_hint(config.listen_port);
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
            Err(err) => {
                // Move the broken file aside before defaults take
                // over: the next debounced save writes a fresh
                // config.json, and without the rename it would
                // silently replace the user's file (registered apps
                // included) with the defaults.
                let backup = backup_broken_config(&path);
                let backup_note = match &backup {
                    Some(bak) => format!("; the broken file was kept as {}", bak.display()),
                    None => "; the broken file could not be moved aside".to_string(),
                };
                LoadResult {
                    config: AppConfig::default(),
                    path: path.clone(),
                    warning: Some(format!(
                        "Config file is corrupted; started with defaults ({}): {err}{backup_note}",
                        path.display()
                    )),
                }
            }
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
        assert!(config.auto_oscquery_fallback);
        assert_eq!(config.listen_port, 9001);
    }

    #[test]
    fn explicit_fallback_off_is_preserved() {
        let raw = r#"{"auto_oscquery_fallback": false, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(!config.auto_oscquery_fallback);
    }

    #[test]
    fn fresh_config_defaults_to_auto_fallback_on() {
        assert!(AppConfig::default().auto_oscquery_fallback);
    }

    #[test]
    fn old_config_without_auto_start_field_loads_as_off() {
        let raw = r#"{"listen_port": 9001, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(!config.auto_start_relay);
        assert!(!AppConfig::default().auto_start_relay);
    }

    #[test]
    fn explicit_auto_start_on_is_preserved() {
        let raw = r#"{"auto_start_relay": true, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(config.auto_start_relay);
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

    #[test]
    fn old_config_without_folders_still_loads() {
        let raw = r#"{"destinations": [{"name": "App", "exe_path": "C:\\app.exe"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(config.folders.is_empty());
        assert_eq!(config.destinations[0].folder, "");
    }

    #[test]
    fn add_folder_rejects_empty_and_duplicates() {
        let mut config = AppConfig::default();
        assert!(config.add_folder("Main"));
        assert!(!config.add_folder("Main"));
        assert!(!config.add_folder("  "));
        assert!(!config.add_folder(""));
        assert_eq!(config.folders, vec!["Main".to_string()]);
    }

    #[test]
    fn rename_folder_updates_destinations() {
        let mut config = AppConfig {
            folders: vec!["Old".to_string(), "Other".to_string()],
            destinations: vec![
                DestinationConfig {
                    name: "A".to_string(),
                    folder: "Old".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "B".to_string(),
                    folder: "Other".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "C".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(config.rename_folder("Old", "New"));
        assert_eq!(
            config.folders,
            vec!["New".to_string(), "Other".to_string()]
        );
        assert_eq!(config.destinations[0].folder, "New");
        assert_eq!(config.destinations[1].folder, "Other");
        assert_eq!(config.destinations[2].folder, "");
    }

    #[test]
    fn rename_folder_rejects_empty_duplicate_and_missing() {
        let mut config = AppConfig {
            folders: vec!["A".to_string(), "B".to_string()],
            destinations: vec![DestinationConfig {
                name: "App".to_string(),
                folder: "A".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!config.rename_folder("A", ""));
        assert!(!config.rename_folder("A", "  "));
        assert!(!config.rename_folder("A", "B"));
        assert!(!config.rename_folder("A", "A"));
        assert!(!config.rename_folder("Missing", "C"));
        assert_eq!(config.folders, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(config.destinations[0].folder, "A");
    }

    #[test]
    fn remove_folder_clears_assignments_and_keeps_destinations() {
        let mut config = AppConfig {
            folders: vec!["A".to_string(), "B".to_string()],
            destinations: vec![
                DestinationConfig {
                    name: "One".to_string(),
                    folder: "A".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "Two".to_string(),
                    folder: "B".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(config.remove_folder("A"));
        assert_eq!(config.folders, vec!["B".to_string()]);
        assert_eq!(config.destinations.len(), 2);
        assert_eq!(config.destinations[0].folder, "");
        assert_eq!(config.destinations[1].folder, "B");
        assert!(!config.remove_folder("A"));
    }

    #[test]
    fn save_config_roundtrips_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!(
            "vrc_tool_switcher_config_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("config.json");

        let mut config = AppConfig::default();
        config.destinations.push(DestinationConfig {
            name: "Saved App".to_string(),
            ..Default::default()
        });
        save_config(&path, &config).expect("first save");

        // Saving again replaces the existing file.
        config.listen_port = 9002;
        save_config(&path, &config).expect("second save");

        let raw = std::fs::read_to_string(&path).expect("read saved config");
        let loaded: AppConfig = serde_json::from_str(&raw).expect("parse saved config");
        assert_eq!(loaded.listen_port, 9002);
        assert_eq!(loaded.destinations.len(), 1);
        assert_eq!(loaded.destinations[0].name, "Saved App");
        assert!(!path.with_extension("json.tmp").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_config_is_moved_aside_and_defaults_load() {
        let dir = std::env::temp_dir().join(format!(
            "vrc_tool_switcher_corrupt_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("config.json");
        let broken = r#"{"listen_port": 9001, "destinations": [{"name": "App",}]}"#;
        std::fs::write(&path, broken).expect("write broken config");

        let result = load_config_at(path.clone());
        assert!(result.config.destinations.is_empty());
        let warning = result.warning.expect("corruption must be reported");
        assert!(warning.contains("config.json.bak"), "warning: {warning}");
        // The broken file survived under the backup name and the
        // original path is free for the next save.
        assert!(!path.exists());
        let backup = dir.join("config.json.bak");
        assert_eq!(std::fs::read_to_string(&backup).expect("read backup"), broken);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_listen_port_hint_only_for_9000() {
        assert!(stale_listen_port_hint(9000).is_some());
        assert!(stale_listen_port_hint(9001).is_none());
        assert!(stale_listen_port_hint(0).is_none());
        assert!(stale_listen_port_hint(9010).is_none());
    }

    #[test]
    fn earliest_build_config_loads_without_data_loss() {
        // Fixture in the earliest build's format: listen port saved as
        // 9000 (that build's default), destinations with only the fields
        // that existed then (no folders, no use_osc, no trigger actions,
        // no fallback or auto-start fields).
        let raw = r#"{
            "listen_port": 9000,
            "watch_interval_ms": 2000,
            "destinations": [{
                "name": "Destination",
                "host": "127.0.0.1",
                "port": 9002,
                "enabled": true,
                "exe_path": "C:\\tools\\osc-tool.exe",
                "args_template": "/ReceivePort:{RcvPort}"
            }]
        }"#;
        let mut config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        // The saved port is the user's value and is kept, not rewritten.
        assert_eq!(config.listen_port, 9000);
        assert!(stale_listen_port_hint(config.listen_port).is_some());
        assert!(config.auto_oscquery_fallback);
        assert!(!config.auto_start_relay);
        assert!(config.folders.is_empty());
        let dest = &mut config.destinations[0];
        dest.migrate_legacy_triggers();
        assert_eq!(dest.name, "Destination");
        assert_eq!(dest.port, 9002);
        assert!(dest.enabled);
        assert!(dest.use_osc);
        assert_eq!(dest.folder, "");
        assert_eq!(dest.on_hmd_connect, TriggerAction::None);
        assert_eq!(dest.exe_path, "C:\\tools\\osc-tool.exe");
    }

    #[test]
    fn new_feature_flags_default_to_off() {
        let raw = r#"{"listen_port": 9001, "destinations": [{"name": "App"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(!config.stop_apps_on_exit);
        assert!(!config.start_on_login);
        assert!(!config.minimize_to_tray);
        assert!(!config.destinations[0].start_on_launch);

        let defaults = AppConfig::default();
        assert!(!defaults.stop_apps_on_exit);
        assert!(!defaults.start_on_login);
        assert!(!defaults.minimize_to_tray);
        assert!(!DestinationConfig::default().start_on_launch);
    }

    #[test]
    fn new_feature_flags_roundtrip_when_on() {
        let raw = r#"{
            "stop_apps_on_exit": true,
            "start_on_login": true,
            "minimize_to_tray": true,
            "destinations": [{"name": "App", "start_on_launch": true}]
        }"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(config.stop_apps_on_exit);
        assert!(config.start_on_login);
        assert!(config.minimize_to_tray);
        assert!(config.destinations[0].start_on_launch);

        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert!(reloaded.stop_apps_on_exit);
        assert!(reloaded.start_on_login);
        assert!(reloaded.minimize_to_tray);
        assert!(reloaded.destinations[0].start_on_launch);
    }

    #[test]
    fn advertised_address_override_defaults_to_empty() {
        let raw = r#"{"listen_port": 9001, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert_eq!(config.advertised_address_override, "");
        assert_eq!(AppConfig::default().advertised_address_override, "");
    }

    #[test]
    fn advertised_address_override_roundtrips() {
        let raw = r#"{"advertised_address_override": "192.168.1.20"}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert_eq!(config.advertised_address_override, "192.168.1.20");
        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded.advertised_address_override, "192.168.1.20");
    }

    #[test]
    fn destination_with_unknown_folder_still_loads() {
        let raw = r#"{
            "folders": ["Known"],
            "destinations": [{"name": "App", "folder": "Ghost"}]
        }"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert_eq!(config.destinations[0].folder, "Ghost");
        assert!(!config.folders.iter().any(|f| f == "Ghost"));
    }
}

/// Renames a config file that failed to parse to "<name>.bak" next to
/// it, so a later save cannot overwrite it. Returns the backup path,
/// or None when the rename failed.
fn backup_broken_config(path: &Path) -> Option<PathBuf> {
    let file_name = path.file_name()?.to_str()?;
    let backup = path.with_file_name(format!("{file_name}.bak"));
    std::fs::rename(path, &backup).ok()?;
    Some(backup)
}

pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config)
        .map_err(|err| format!("Failed to serialize config: {err}"))?;
    // Write to a temp file in the same directory and rename it over the
    // target, so a crash mid-write cannot leave a truncated config.
    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, json).map_err(|err| {
        format!(
            "Failed to save config file ({}): {err}",
            tmp_path.display()
        )
    })?;
    std::fs::rename(&tmp_path, path).map_err(|err| {
        format!("Failed to save config file ({}): {err}", path.display())
    })
}
