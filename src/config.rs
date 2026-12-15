use std::collections::HashSet;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::i18n;

pub const DEFAULT_LISTEN_PORT: u16 = 9001;
pub const DEFAULT_WATCH_INTERVAL_MS: u64 = 5000;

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
            Self::None => i18n::t("common.none"),
            Self::Start => i18n::t("common.start"),
            Self::Stop => i18n::t("common.stop"),
        }
    }
}

/// What one source must be doing for a condition rule to hold:
/// Any ignores the source, MustBeActive requires it connected or
/// running, MustBeInactive requires it disconnected or stopped.
/// The evaluation itself lives in src/triggers.rs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum Requirement {
    #[default]
    Any,
    MustBeActive,
    MustBeInactive,
}

/// One AND-style automation rule (SPEC 2.4): when every non-Any
/// requirement holds at the same time, the rule runs its action
/// once, on the moment the combination starts holding. Stored per
/// app in DestinationConfig::conditions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ConditionRule {
    // Stable identity within the app, assigned at creation like the
    // app ids ("rule-1", "rule-2", ...); the trigger scheduler keys
    // a rule's state and waiting action by it. Empty in a
    // hand-edited config; AppConfig::assign_missing_ids fills it in.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub hmd: Requirement,
    #[serde(default)]
    pub steamvr: Requirement,
    #[serde(default)]
    pub vrchat: Requirement,
    #[serde(default)]
    pub action: TriggerAction,
    // The same delay rules as the per-event actions: 0 (the
    // default) runs at once and stays out of the saved file.
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub delay_secs: u32,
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

fn default_minimize_to_tray() -> bool {
    cfg!(windows)
}
/// A trigger delay of 0 means "run at once" and is the default, so
/// the field stays out of the saved file while it is 0: config files
/// written before delays existed load and save back unchanged.
fn is_zero_delay(value: &u32) -> bool {
    *value == 0
}

fn default_name() -> String {
    "App".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DestinationConfig {
    // Stable identity used by VRChat launch profiles to reference this
    // app. Empty in config files written before profiles existed; the
    // app assigns one at load (see AppConfig::assign_missing_ids).
    #[serde(default)]
    pub id: String,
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
    // Legacy: the row once had separate Use OSC and Relay
    // switches. They are one switch now (enabled); a false
    // here folds into enabled at load and the field is
    // written back true. Missing means the app was an OSC
    // destination.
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
    #[serde(default)]
    pub on_vrchat_start: TriggerAction,
    #[serde(default)]
    pub on_vrchat_stop: TriggerAction,
    // Per-event delay in seconds, beside its action above. 0 (the
    // default, and the value old config files load with) runs the
    // action at once; a positive value schedules it instead (see
    // src/triggers.rs for the scheduling rules).
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_hmd_connect_delay_secs: u32,
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_hmd_disconnect_delay_secs: u32,
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_steamvr_start_delay_secs: u32,
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_steamvr_stop_delay_secs: u32,
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_vrchat_start_delay_secs: u32,
    #[serde(default, skip_serializing_if = "is_zero_delay")]
    pub on_vrchat_stop_delay_secs: u32,
    // AND-style condition rules (SPEC 2.4), evaluated against the
    // combined source states instead of single events. Empty for
    // apps without rules, and the field stays out of the saved file
    // while it is empty, so older config files save back unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<ConditionRule>,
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

/// One event's automation setting: the action to run and the
/// delay before it runs. The six per-event settings live as flat
/// fields on DestinationConfig (that is the saved file's shape);
/// this struct is how the rest of the code handles one setting
/// as a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventSetting {
    pub action: TriggerAction,
    pub delay_secs: u32,
}

/// The six automation events in their fixed slot order: for each
/// source, the rise (connect/start) slot then the fall
/// (disconnect/stop) slot. AutomationDraft stores its settings
/// in this order.
pub const EVENT_SLOTS: [(crate::triggers::TriggerSource, bool); 6] = [
    (crate::triggers::TriggerSource::Hmd, true),
    (crate::triggers::TriggerSource::Hmd, false),
    (crate::triggers::TriggerSource::SteamVr, true),
    (crate::triggers::TriggerSource::SteamVr, false),
    (crate::triggers::TriggerSource::VrChat, true),
    (crate::triggers::TriggerSource::VrChat, false),
];

/// The EVENT_SLOTS index of one source's rise or fall event.
pub fn event_slot(source: crate::triggers::TriggerSource, rising: bool) -> usize {
    EVENT_SLOTS
        .iter()
        .position(|(s, r)| *s == source && *r == rising)
        .expect("every source and direction has a slot")
}

impl DestinationConfig {
    /// One event's automation setting, read from the flat fields.
    pub fn event(&self, source: crate::triggers::TriggerSource, rising: bool) -> EventSetting {
        let (action, delay_secs) = match (source, rising) {
            (crate::triggers::TriggerSource::Hmd, true) => {
                (self.on_hmd_connect, self.on_hmd_connect_delay_secs)
            }
            (crate::triggers::TriggerSource::Hmd, false) => {
                (self.on_hmd_disconnect, self.on_hmd_disconnect_delay_secs)
            }
            (crate::triggers::TriggerSource::SteamVr, true) => {
                (self.on_steamvr_start, self.on_steamvr_start_delay_secs)
            }
            (crate::triggers::TriggerSource::SteamVr, false) => {
                (self.on_steamvr_stop, self.on_steamvr_stop_delay_secs)
            }
            (crate::triggers::TriggerSource::VrChat, true) => {
                (self.on_vrchat_start, self.on_vrchat_start_delay_secs)
            }
            (crate::triggers::TriggerSource::VrChat, false) => {
                (self.on_vrchat_stop, self.on_vrchat_stop_delay_secs)
            }
        };
        EventSetting { action, delay_secs }
    }

    /// Writes one event's automation setting into the flat fields.
    pub fn set_event(
        &mut self,
        source: crate::triggers::TriggerSource,
        rising: bool,
        setting: EventSetting,
    ) {
        match (source, rising) {
            (crate::triggers::TriggerSource::Hmd, true) => {
                self.on_hmd_connect = setting.action;
                self.on_hmd_connect_delay_secs = setting.delay_secs;
            }
            (crate::triggers::TriggerSource::Hmd, false) => {
                self.on_hmd_disconnect = setting.action;
                self.on_hmd_disconnect_delay_secs = setting.delay_secs;
            }
            (crate::triggers::TriggerSource::SteamVr, true) => {
                self.on_steamvr_start = setting.action;
                self.on_steamvr_start_delay_secs = setting.delay_secs;
            }
            (crate::triggers::TriggerSource::SteamVr, false) => {
                self.on_steamvr_stop = setting.action;
                self.on_steamvr_stop_delay_secs = setting.delay_secs;
            }
            (crate::triggers::TriggerSource::VrChat, true) => {
                self.on_vrchat_start = setting.action;
                self.on_vrchat_start_delay_secs = setting.delay_secs;
            }
            (crate::triggers::TriggerSource::VrChat, false) => {
                self.on_vrchat_stop = setting.action;
                self.on_vrchat_stop_delay_secs = setting.delay_secs;
            }
        }
    }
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
            id: String::new(),
            name: default_name(),
            host: default_host(),
            port: default_port(),
            // New destinations start with relay off (the old
            // launcher-only state); the row's one relay switch
            // turns forwarding and the OSC fields on together.
            enabled: false,
            folder: String::new(),
            exe_path: String::new(),
            args_template: String::new(),
            working_dir: None,
            use_osc: true,
            on_hmd_connect: TriggerAction::None,
            on_hmd_disconnect: TriggerAction::None,
            on_steamvr_start: TriggerAction::None,
            on_steamvr_stop: TriggerAction::None,
            on_vrchat_start: TriggerAction::None,
            on_vrchat_stop: TriggerAction::None,
            on_hmd_connect_delay_secs: 0,
            on_hmd_disconnect_delay_secs: 0,
            on_steamvr_start_delay_secs: 0,
            on_steamvr_stop_delay_secs: 0,
            on_vrchat_start_delay_secs: 0,
            on_vrchat_stop_delay_secs: 0,
            conditions: Vec::new(),
            start_on_launch: false,
            start_on_hmd_connect: false,
            stop_on_hmd_disconnect: false,
            start_on_steamvr_start: false,
            stop_on_steamvr_stop: false,
        }
    }
}

/// One VRChat launch setup: the documented launch options from SPEC
/// section 2.8 as individual selections. Every field defaults to
/// "not set", which builds no argument, so config files written
/// before VRChat launching existed load as an empty setup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct VrchatArgs {
    // --no-vr
    pub desktop_mode: bool,
    // --fps=X (0 removes the cap in desktop mode)
    pub fps: Option<u32>,
    // --profile=X (0 is the default profile)
    pub profile: Option<u32>,
    // --osc=inPort:outIP:outPort
    pub osc_override: bool,
    pub osc_in_port: u16,
    pub osc_out_ip: String,
    pub osc_out_port: u16,
    // --process-priority=X and --main-thread-priority=X (-2..=2)
    pub process_priority: Option<i32>,
    pub main_thread_priority: Option<i32>,
    // Debug toggles
    pub debug_gui: bool,
    pub sdk_log_levels: bool,
    pub udon_debug_logging: bool,
    // --midi=deviceName (empty means not set)
    pub midi_device: String,
    // Creator toggles
    pub watch_worlds: bool,
    pub watch_avatars: bool,
    // Unity player options: -screen-width N, -screen-height N,
    // -screen-fullscreen 0/1
    pub screen_width: Option<u32>,
    pub screen_height: Option<u32>,
    pub fullscreen: Option<bool>,
    // A vrchat://launch link or a bare world ID (wrld_...), joined
    // as a vrchat://launch?id= argument. Empty means not set.
    pub world_link: String,
    // Free-text extra launch options, split like app arguments.
    pub extra_args: String,
}

impl Default for VrchatArgs {
    fn default() -> Self {
        Self {
            desktop_mode: false,
            fps: None,
            profile: None,
            osc_override: false,
            osc_in_port: 9000,
            osc_out_ip: "127.0.0.1".to_string(),
            osc_out_port: 9001,
            process_priority: None,
            main_thread_priority: None,
            debug_gui: false,
            sdk_log_levels: false,
            udon_debug_logging: false,
            midi_device: String::new(),
            watch_worlds: false,
            watch_avatars: false,
            screen_width: None,
            screen_height: None,
            fullscreen: None,
            world_link: String::new(),
            extra_args: String::new(),
        }
    }
}

/// The manual ("custom") VRChat setup edited in the VRChat panel,
/// plus the VRChat.exe path override. An empty override means the
/// exe is auto-detected through Steam.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct VrchatSettings {
    pub exe_path_override: String,
    pub args: VrchatArgs,
    // Per-instance OSC port deconfliction (SPEC 2.8). These are
    // panel-wide, not part of a launch setup: they apply to every
    // launch, the manual one and presets alike, so they live here
    // and not in VrchatArgs (which presets each carry a copy of).
    // Missing in old config files means off.
    pub osc_avoid_in_conflict: bool,
    pub osc_avoid_out_conflict: bool,
}

/// A named VRChat launch profile: one argument setup plus the set of
/// registered apps (by DestinationConfig::id) to start with it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct VrchatProfile {
    pub name: String,
    pub args: VrchatArgs,
    pub app_ids: Vec<String>,
    pub is_default: bool,
}

impl Default for VrchatProfile {
    fn default() -> Self {
        Self {
            name: "Profile".to_string(),
            args: VrchatArgs::default(),
            app_ids: Vec::new(),
            is_default: false,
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
    // Stop-on-exit and start-on-login stay off by default. On Windows,
    // closing to the tray is the default; old configs get a one-time
    // migration so closing the window keeps monitoring in the background.
    #[serde(default)]
    pub stop_apps_on_exit: bool,
    #[serde(default)]
    pub start_on_login: bool,
    // Only meaningful while start_on_login is on: the logon task
    // then carries --headless, so the login start runs without a window.
    // The stored value is kept while start_on_login is off; it just
    // has no effect and cannot be changed in the UI until then.
    // Config files without this field load as false.
    #[serde(default)]
    pub start_headless_on_login: bool,
    #[serde(default = "default_minimize_to_tray")]
    pub minimize_to_tray: bool,
    // Missing in configs from before close-to-tray became the default.
    // Once migrated, a saved false is an intentional opt-out.
    #[serde(default)]
    pub tray_close_default_migrated: bool,
    // Whether the first-run tray notice (the balloon shown the first
    // time the window hides to the tray) has been dealt with: shown
    // for a genuinely fresh config, or recorded at startup for an
    // existing one so the notice never fires there. Config files
    // without this field load as false.
    #[serde(default)]
    pub tray_notice_shown: bool,
    // Whether diagnostic log lines (memory readings, font
    // loading, tray notice bookkeeping) are shown. Off by
    // default; config files without this field load as false.
    #[serde(default)]
    pub show_debug_log: bool,
    // Optional IPv4 address the OSCQuery fallback advertises instead of
    // the automatically detected one (multi-NIC / VPN setups). Empty
    // means automatic. Config files without this field load as empty.
    #[serde(default)]
    pub advertised_address_override: String,
    // Self-update bookkeeping (SPEC 2.11). The last successful
    // update check as a Unix timestamp (0 = never), the release
    // version whose update banner the user dismissed with "Skip this version",
    // and the UI language setting (SPEC 2.12): "auto", "en" or
    // "ja" (empty = not set yet; resolution reads the install
    // record and the system language, in i18n::resolve_language).
    // Config files without these fields load as 0 / empty / empty.
    // On by default. Config files without this field load as true;
    // an explicitly saved false stays false and turns off only the
    // automatic check. The manual check still runs.
    #[serde(default = "default_true")]
    pub auto_update_check: bool,
    #[serde(default)]
    pub last_update_check_unix: u64,
    // The last failed check attempt: the automatic check waits
    // out a shorter retry interval from it, so a failing check
    // (a private repository, a rate-limited shared address)
    // does not run on every window open.
    #[serde(default)]
    pub last_update_check_failed_unix: u64,
    #[serde(default)]
    pub dismissed_update_version: String,
    // Set by the update banner's "Remind me next launch": the
    // next startup runs an update check even inside the 24-hour
    // interval and with the automatic check off, then clears
    // this. Config files without this field load as false.
    #[serde(default)]
    pub remind_update_next_launch: bool,
    #[serde(default)]
    pub ui_language: String,
    pub folders: Vec<String>,
    pub destinations: Vec<DestinationConfig>,
    // VRChat launching (SPEC 2.8) and its profiles (SPEC 2.9).
    // Config files without these fields load with the manual setup
    // empty and no profiles.
    pub vrchat: VrchatSettings,
    pub vrchat_profiles: Vec<VrchatProfile>,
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

    /// Gives every destination that lacks one a stable id
    /// ("app-1", "app-2", ...), skipping ids already in use. Ids are
    /// how VRChat launch profiles reference apps; config files
    /// written before profiles existed have none. A duplicated id
    /// (only possible in a hand-edited config, for example an entry
    /// copied and pasted) counts as missing from its second
    /// occurrence on: two apps sharing one id would link their
    /// profile checkboxes together. Returns how many ids were
    /// assigned.
    /// Folds the legacy use_osc switch into enabled: an app
    /// that did not use OSC was not a relay target, whatever
    /// its relay switch said. Returns whether anything changed.
    pub fn fold_use_osc_into_enabled(&mut self) -> bool {
        let mut changed = false;
        for dest in &mut self.destinations {
            if !dest.use_osc {
                dest.use_osc = true;
                if dest.enabled {
                    dest.enabled = false;
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn assign_missing_ids(&mut self) -> usize {
        let mut assigned = 0;
        let mut seen: HashSet<String> = HashSet::new();
        // Every id the list holds, plus each fresh id as it is
        // assigned: fresh_destination_id's answer is the smallest
        // "app-N" outside this set, and assigned ids only ever join
        // the set, so one forward scan with a rising counter gives
        // exactly its answers without rescanning the list per id.
        let mut used: HashSet<String> = self.destinations.iter().map(|d| d.id.clone()).collect();
        let mut next_free = 1_u32;
        for idx in 0..self.destinations.len() {
            let id = self.destinations[idx].id.trim().to_string();
            if !id.is_empty() && !seen.contains(&id) {
                seen.insert(id);
            } else {
                let fresh = loop {
                    let candidate = format!("app-{next_free}");
                    next_free += 1;
                    if !used.contains(&candidate) {
                        break candidate;
                    }
                };
                used.insert(fresh.clone());
                self.destinations[idx].id = fresh;
                assigned += 1;
            }
            // Condition rules carry ids of their own, unique within
            // their app, under the same rules (an id counts as
            // missing from its second occurrence on).
            let mut seen_rules: HashSet<String> = HashSet::new();
            let mut used_rules: HashSet<String> = self.destinations[idx]
                .conditions
                .iter()
                .map(|r| r.id.clone())
                .collect();
            let mut next_rule_free = 1_u32;
            for rule_idx in 0..self.destinations[idx].conditions.len() {
                let rule_id = self.destinations[idx].conditions[rule_idx]
                    .id
                    .trim()
                    .to_string();
                if !rule_id.is_empty() && !seen_rules.contains(&rule_id) {
                    seen_rules.insert(rule_id);
                    continue;
                }
                let fresh = loop {
                    let candidate = format!("rule-{next_rule_free}");
                    next_rule_free += 1;
                    if !used_rules.contains(&candidate) {
                        break candidate;
                    }
                };
                used_rules.insert(fresh.clone());
                self.destinations[idx].conditions[rule_idx].id = fresh;
                assigned += 1;
            }
        }
        assigned
    }

    /// Keeps only the first default VRChat launch profile. The UI
    /// sets the flag exclusively, but a hand-edited config can mark
    /// several; the panel would silently launch the first. Returns
    /// true when any flag was cleared.
    pub fn normalize_profile_defaults(&mut self) -> bool {
        let mut seen_default = false;
        let mut changed = false;
        for profile in &mut self.vrchat_profiles {
            if profile.is_default {
                if seen_default {
                    profile.is_default = false;
                    changed = true;
                } else {
                    seen_default = true;
                }
            }
        }
        changed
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
            start_headless_on_login: false,
            minimize_to_tray: cfg!(windows),
            tray_close_default_migrated: true,
            tray_notice_shown: false,
            show_debug_log: false,
            advertised_address_override: String::new(),
            auto_update_check: true,
            last_update_check_unix: 0,
            last_update_check_failed_unix: 0,
            dismissed_update_version: String::new(),
            remind_update_next_launch: false,
            ui_language: String::new(),
            folders: Vec::new(),
            destinations: Vec::new(),
            vrchat: VrchatSettings::default(),
            vrchat_profiles: Vec::new(),
        }
    }
}

/// The next free "app-N" id outside the given existing ids.
pub fn fresh_destination_id(existing_ids: &[&str]) -> String {
    let mut n = 1_u32;
    loop {
        let candidate = format!("app-{n}");
        if existing_ids.iter().all(|id| *id != candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The next free "rule-N" id among one app's condition rules.
pub fn fresh_rule_id(rules: &[ConditionRule]) -> String {
    let mut n = 1_u32;
    loop {
        let candidate = format!("rule-{n}");
        if rules.iter().all(|r| r.id != candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub struct LoadResult {
    pub config: AppConfig,
    pub path: PathBuf,
    pub warning: Option<String>,
    pub needs_save: bool,
}

/// A saved listen port of 9000 is ambiguous: the earliest build saved it
/// as its (wrong) default, but a user may also have set it deliberately.
/// The value is kept as saved; this hint only surfaces the fact that
/// VRChat sends OSC on 9001 and receives on 9000, so a leftover default
/// does not fail silently.
pub fn stale_listen_port_hint(listen_port: u16) -> Option<String> {
    if listen_port == 9000 {
        Some(i18n::t("log.config.stale_port").to_string())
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

fn migrate_tray_close_default(config: &mut AppConfig, tray_supported: bool) -> bool {
    if !tray_supported || config.tray_close_default_migrated {
        return false;
    }
    config.minimize_to_tray = true;
    config.tray_close_default_migrated = true;
    true
}

fn load_config_at(path: PathBuf) -> LoadResult {
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
            Ok(mut config) => {
                let needs_save = migrate_tray_close_default(&mut config, cfg!(windows));
                for destination in &mut config.destinations {
                    destination.migrate_legacy_triggers();
                }
                let mut warning = None;
                if config.listen_port == 0 {
                    config.listen_port = DEFAULT_LISTEN_PORT;
                    warning = Some(i18n::tf(
                        "log.config.invalid_port",
                        &[("port", &DEFAULT_LISTEN_PORT.to_string())],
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
                    needs_save,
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
                    Some(bak) => i18n::tf(
                        "log.config.backup_note",
                        &[("path", &bak.display().to_string())],
                    ),
                    None => i18n::t("log.config.backup_failed").to_string(),
                };
                LoadResult {
                    config: AppConfig::default(),
                    path: path.clone(),
                    warning: Some(i18n::tf(
                        "log.config.corrupt",
                        &[
                            ("path", &path.display().to_string()),
                            ("error", &err.to_string()),
                            ("note", &backup_note),
                        ],
                    )),
                    needs_save: false,
                }
            }
        },
        Err(err) if err.kind() == ErrorKind::NotFound => LoadResult {
            config: AppConfig::default(),
            path,
            warning: None,
            needs_save: false,
        },
        Err(err) => LoadResult {
            config: AppConfig::default(),
            path: path.clone(),
            warning: Some(i18n::tf(
                "log.config.read_failed",
                &[
                    ("path", &path.display().to_string()),
                    ("error", &err.to_string()),
                ],
            )),
            needs_save: false,
        },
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
    // Write to a temp file in the same directory and rename it over the
    // target, so a crash mid-write cannot leave a truncated config.
    // The JSON streams into the file instead of being built as one
    // string first; the bytes written are the same pretty-printed
    // form, and the error keys split the same way (a write failure is
    // a save failure, anything else a serialize failure).
    let tmp_path = path.with_extension("json.tmp");
    let save_failed = |path: &Path, err: &dyn std::fmt::Display| {
        i18n::tf(
            "log.config.save_failed",
            &[
                ("path", &path.display().to_string()),
                ("error", &err.to_string()),
            ],
        )
    };
    let file = std::fs::File::create(&tmp_path).map_err(|err| save_failed(&tmp_path, &err))?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, config).map_err(|err| {
        if err.is_io() {
            save_failed(&tmp_path, &err)
        } else {
            i18n::tf(
                "log.config.serialize_failed",
                &[("error", &err.to_string())],
            )
        }
    })?;
    writer.flush().map_err(|err| save_failed(&tmp_path, &err))?;
    std::fs::rename(&tmp_path, path).map_err(|err| save_failed(path, &err))
}

#[cfg(test)]
mod tests {
    #[test]
    fn event_settings_round_trip_through_the_flat_fields() {
        use crate::triggers::TriggerSource;
        let mut config = AppConfig::default();
        config.destinations.push(DestinationConfig::default());
        let dest = &mut config.destinations[0];
        for (index, (source, rising)) in EVENT_SLOTS.iter().enumerate() {
            dest.set_event(
                *source,
                *rising,
                EventSetting {
                    action: TriggerAction::Start,
                    delay_secs: (index as u32 + 1) * 10,
                },
            );
        }
        let saved = serde_json::to_string(&config).unwrap();
        // The saved shape stays the flat per-event keys.
        assert!(saved.contains("\"on_hmd_connect_delay_secs\":10"));
        assert!(saved.contains("\"on_vrchat_stop_delay_secs\":60"));
        let reloaded: AppConfig = serde_json::from_str(&saved).unwrap();
        let dest = &reloaded.destinations[0];
        for (index, (source, rising)) in EVENT_SLOTS.iter().enumerate() {
            assert_eq!(
                dest.event(*source, *rising),
                EventSetting {
                    action: TriggerAction::Start,
                    delay_secs: (index as u32 + 1) * 10,
                },
                "slot for {source:?} rising={rising}"
            );
        }
        let _ = TriggerSource::Hmd;
    }

    use super::*;

    #[test]
    fn old_config_without_fallback_field_still_loads() {
        let raw = r#"{"listen_port": 9001, "watch_interval_ms": 2000, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(config.auto_oscquery_fallback);
        assert_eq!(config.listen_port, 9001);
        assert_eq!(config.watch_interval_ms, 2000);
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
    fn fresh_config_uses_five_second_watch_interval() {
        assert_eq!(DEFAULT_WATCH_INTERVAL_MS, 5000);
        assert_eq!(AppConfig::default().watch_interval_ms, 5000);
    }

    #[test]
    fn config_without_watch_interval_uses_five_second_default() {
        let config: AppConfig = serde_json::from_str(r#"{"destinations": []}"#)
            .expect("config without watch interval must load");
        assert_eq!(config.watch_interval_ms, 5000);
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
        assert_eq!(
            reloaded.destinations[0].on_steamvr_stop,
            TriggerAction::Stop
        );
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
    fn new_destination_defaults_to_relay_off() {
        assert!(!DestinationConfig::default().enabled);
    }

    #[test]
    fn use_osc_false_folds_into_enabled_at_load() {
        let raw = r#"{"destinations": [
            {"name": "Off", "use_osc": false, "enabled": true},
            {"name": "On", "use_osc": true, "enabled": true},
            {"name": "Paused", "use_osc": true, "enabled": false}
        ]}"#;
        let mut config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(config.fold_use_osc_into_enabled());
        assert!(!config.destinations[0].enabled);
        assert!(config.destinations[1].enabled);
        assert!(!config.destinations[2].enabled);
        assert!(config.destinations.iter().all(|d| d.use_osc));
        assert!(!config.fold_use_osc_into_enabled());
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
        assert_eq!(config.folders, vec!["New".to_string(), "Other".to_string()]);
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
        let dir =
            std::env::temp_dir().join(format!("vrc_ignition_config_test_{}", std::process::id()));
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
        let dir =
            std::env::temp_dir().join(format!("vrc_ignition_corrupt_test_{}", std::process::id()));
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
        assert_eq!(
            std::fs::read_to_string(&backup).expect("read backup"),
            broken
        );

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
    fn feature_flags_keep_their_platform_defaults() {
        let raw = r#"{"listen_port": 9001, "destinations": [{"name": "App"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(!config.stop_apps_on_exit);
        assert!(!config.start_on_login);
        assert!(!config.start_headless_on_login);
        assert_eq!(config.minimize_to_tray, cfg!(windows));
        assert!(!config.tray_close_default_migrated);
        assert!(!config.destinations[0].start_on_launch);

        let defaults = AppConfig::default();
        assert!(!defaults.stop_apps_on_exit);
        assert!(!defaults.start_on_login);
        assert!(!defaults.start_headless_on_login);
        assert_eq!(defaults.minimize_to_tray, cfg!(windows));
        assert!(defaults.tray_close_default_migrated);
        assert!(!DestinationConfig::default().start_on_launch);
    }

    #[test]
    fn tray_close_default_migrates_once_and_preserves_later_opt_out() {
        let mut config = AppConfig {
            minimize_to_tray: false,
            tray_close_default_migrated: false,
            ..Default::default()
        };
        assert!(migrate_tray_close_default(&mut config, true));
        assert!(config.minimize_to_tray);
        assert!(config.tray_close_default_migrated);

        config.minimize_to_tray = false;
        assert!(!migrate_tray_close_default(&mut config, true));
        assert!(!config.minimize_to_tray);

        let mut non_windows_config = AppConfig {
            minimize_to_tray: false,
            tray_close_default_migrated: false,
            ..Default::default()
        };
        assert!(!migrate_tray_close_default(&mut non_windows_config, false));
        assert!(!non_windows_config.tray_close_default_migrated);
    }

    #[test]
    fn new_feature_flags_roundtrip_when_on() {
        let raw = r#"{
            "stop_apps_on_exit": true,
            "start_on_login": true,
            "start_headless_on_login": true,
            "minimize_to_tray": true,
            "tray_close_default_migrated": true,
            "destinations": [{"name": "App", "start_on_launch": true}]
        }"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(config.stop_apps_on_exit);
        assert!(config.start_on_login);
        assert!(config.start_headless_on_login);
        assert!(config.minimize_to_tray);
        assert!(config.tray_close_default_migrated);
        assert!(config.destinations[0].start_on_launch);

        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert!(reloaded.stop_apps_on_exit);
        assert!(reloaded.start_on_login);
        assert!(reloaded.start_headless_on_login);
        assert!(reloaded.minimize_to_tray);
        assert!(reloaded.tray_close_default_migrated);
        assert!(reloaded.destinations[0].start_on_launch);
    }

    #[test]
    fn start_headless_on_login_is_kept_while_login_is_off() {
        // The option takes effect only while start_on_login is on,
        // but the stored choice survives turning login off, so it is
        // still there when login is turned back on.
        let raw =
            r#"{"start_on_login": false, "start_headless_on_login": true, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(!config.start_on_login);
        assert!(config.start_headless_on_login);
        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert!(reloaded.start_headless_on_login);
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
    fn old_config_without_vrchat_fields_loads_empty() {
        let raw = r#"{"listen_port": 9001, "destinations": [{"name": "App"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert_eq!(config.vrchat, VrchatSettings::default());
        assert!(config.vrchat_profiles.is_empty());
        assert_eq!(config.destinations[0].on_vrchat_start, TriggerAction::None);
        assert_eq!(config.destinations[0].on_vrchat_stop, TriggerAction::None);
        assert_eq!(config.destinations[0].id, "");
    }

    #[test]
    fn condition_rules_default_to_empty_and_stay_out_of_the_saved_file() {
        // A config written before condition rules existed loads with
        // none, and saving it back writes no conditions field.
        let raw = r#"{"destinations": [{"name": "App"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(config.destinations[0].conditions.is_empty());
        let saved = serde_json::to_string(&config).expect("serialize");
        assert!(
            !saved.contains("conditions"),
            "empty rule lists must not be written: {saved}"
        );
    }

    #[test]
    fn condition_rules_roundtrip() {
        let raw = r#"{"destinations": [{"name": "App", "conditions": [
            {"id": "rule-1", "hmd": "MustBeInactive",
             "steamvr": "MustBeInactive", "action": "Stop",
             "delay_secs": 30},
            {"id": "rule-2", "vrchat": "MustBeActive",
             "action": "Start"}]}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        let rules = &config.destinations[0].conditions;
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].hmd, Requirement::MustBeInactive);
        assert_eq!(rules[0].steamvr, Requirement::MustBeInactive);
        assert_eq!(rules[0].vrchat, Requirement::Any);
        assert_eq!(rules[0].action, TriggerAction::Stop);
        assert_eq!(rules[0].delay_secs, 30);
        assert_eq!(rules[1].vrchat, Requirement::MustBeActive);
        assert_eq!(rules[1].hmd, Requirement::Any);
        assert_eq!(rules[1].delay_secs, 0);
        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded.destinations[0].conditions, rules.clone());
        // A zero delay stays out of the file even inside a rule.
        assert_eq!(saved.matches("delay_secs").count(), 1);
    }

    #[test]
    fn assign_missing_ids_covers_condition_rules() {
        let raw = r#"{"destinations": [{"id": "app-1", "conditions": [
            {"action": "Start"},
            {"id": "rule-1", "action": "Stop"},
            {"id": "rule-1", "action": "Start"}]}]}"#;
        let mut config: AppConfig = serde_json::from_str(raw).expect("config must load");
        // The app id is kept; the missing rule id and the duplicated
        // one are assigned.
        assert_eq!(config.assign_missing_ids(), 2);
        let rules = &config.destinations[0].conditions;
        assert_eq!(rules[0].id, "rule-2");
        assert_eq!(rules[1].id, "rule-1");
        assert_eq!(rules[2].id, "rule-3");
        assert_eq!(config.assign_missing_ids(), 0);
    }

    #[test]
    fn trigger_delays_default_to_zero_and_stay_out_of_the_saved_file() {
        // A config written before delays existed loads with every
        // delay at 0, and saving it back writes no delay fields, so
        // the file is unchanged by the round trip.
        let raw = r#"{"destinations": [{"name": "App", "on_hmd_connect": "Start"}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        let dest = &config.destinations[0];
        assert_eq!(dest.on_hmd_connect_delay_secs, 0);
        assert_eq!(dest.on_hmd_disconnect_delay_secs, 0);
        assert_eq!(dest.on_steamvr_start_delay_secs, 0);
        assert_eq!(dest.on_steamvr_stop_delay_secs, 0);
        assert_eq!(dest.on_vrchat_start_delay_secs, 0);
        assert_eq!(dest.on_vrchat_stop_delay_secs, 0);
        let saved = serde_json::to_string(&config).expect("serialize");
        assert!(
            !saved.contains("delay_secs"),
            "zero delays must not be written: {saved}"
        );
    }

    #[test]
    fn trigger_delays_roundtrip() {
        let raw = r#"{"destinations": [{"name": "App",
            "on_steamvr_stop": "Stop", "on_steamvr_stop_delay_secs": 45,
            "on_vrchat_start_delay_secs": 3600}]}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        let dest = &config.destinations[0];
        assert_eq!(dest.on_steamvr_stop_delay_secs, 45);
        assert_eq!(dest.on_vrchat_start_delay_secs, 3600);
        let saved = serde_json::to_string(&config).expect("serialize");
        assert!(saved.contains("\"on_steamvr_stop_delay_secs\":45"));
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded, config);
    }

    #[test]
    fn vrchat_settings_and_profiles_roundtrip() {
        let raw = r#"{
            "vrchat": {
                "exe_path_override": "D:\\Games\\VRChat.exe",
                "args": { "desktop_mode": true, "fps": 60, "osc_override": true, "extra_args": "--verbose" }
            },
            "vrchat_profiles": [{
                "name": "Desktop",
                "args": { "desktop_mode": true, "process_priority": 2 },
                "app_ids": ["app-1"],
                "is_default": true
            }],
            "destinations": [{"name": "App", "id": "app-1", "on_vrchat_start": "Start"}]
        }"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert_eq!(config.vrchat.exe_path_override, "D:\\Games\\VRChat.exe");
        assert!(config.vrchat.args.desktop_mode);
        assert_eq!(config.vrchat.args.fps, Some(60));
        assert!(config.vrchat.args.osc_override);
        // Untouched OSC fields keep their documented defaults.
        assert_eq!(config.vrchat.args.osc_in_port, 9000);
        assert_eq!(config.vrchat.args.osc_out_ip, "127.0.0.1");
        assert_eq!(config.vrchat.args.osc_out_port, 9001);
        assert_eq!(config.vrchat_profiles.len(), 1);
        let profile = &config.vrchat_profiles[0];
        assert_eq!(profile.name, "Desktop");
        assert_eq!(profile.args.process_priority, Some(2));
        assert_eq!(profile.app_ids, vec!["app-1".to_string()]);
        assert!(profile.is_default);
        assert_eq!(config.destinations[0].on_vrchat_start, TriggerAction::Start);

        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded, config);
    }

    #[test]
    fn assign_missing_ids_fills_only_empty_ids() {
        let mut config = AppConfig {
            destinations: vec![
                DestinationConfig {
                    name: "A".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "B".to_string(),
                    id: "app-2".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "C".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(config.assign_missing_ids(), 2);
        let ids: Vec<&str> = config.destinations.iter().map(|d| d.id.as_str()).collect();
        // app-2 was taken, so the fresh ids skip it and stay unique.
        assert_eq!(ids, vec!["app-1", "app-2", "app-3"]);
        // A second pass assigns nothing.
        assert_eq!(config.assign_missing_ids(), 0);
    }

    #[test]
    fn assign_missing_ids_reassigns_duplicates() {
        // A hand-edited config with an entry copied and pasted: the
        // second "app-1" must not survive, or both apps would share
        // one profile reference.
        let mut config = AppConfig {
            destinations: vec![
                DestinationConfig {
                    name: "A".to_string(),
                    id: "app-1".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "B".to_string(),
                    id: "app-1".to_string(),
                    ..Default::default()
                },
                DestinationConfig {
                    name: "C".to_string(),
                    id: "custom".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(config.assign_missing_ids(), 1);
        let ids: Vec<&str> = config.destinations.iter().map(|d| d.id.as_str()).collect();
        // The first occurrence keeps the id; the duplicate is
        // reassigned the next free one; unrelated ids are untouched.
        assert_eq!(ids, vec!["app-1", "app-2", "custom"]);
        assert_eq!(config.assign_missing_ids(), 0);
    }

    #[test]
    fn normalize_profile_defaults_keeps_only_the_first() {
        let mut config = AppConfig {
            vrchat_profiles: vec![
                VrchatProfile {
                    name: "One".to_string(),
                    is_default: true,
                    ..Default::default()
                },
                VrchatProfile {
                    name: "Two".to_string(),
                    is_default: true,
                    ..Default::default()
                },
                VrchatProfile {
                    name: "Three".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(config.normalize_profile_defaults());
        let flags: Vec<bool> = config
            .vrchat_profiles
            .iter()
            .map(|p| p.is_default)
            .collect();
        assert_eq!(flags, vec![true, false, false]);
        // Already normalized: nothing changes.
        assert!(!config.normalize_profile_defaults());
    }

    #[test]
    fn fresh_destination_id_skips_used_numbers() {
        let existing = vec!["app-1", "custom"];
        assert_eq!(fresh_destination_id(&existing), "app-2");
        assert_eq!(fresh_destination_id(&[]), "app-1");
    }

    #[test]
    fn update_fields_default_and_roundtrip() {
        let raw = r#"{"listen_port": 9001, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert_eq!(config.last_update_check_unix, 0);
        assert_eq!(config.dismissed_update_version, "");
        assert_eq!(config.ui_language, "");

        let raw = r#"{
            "last_update_check_unix": 1765000000,
            "dismissed_update_version": "1.2.0",
            "ui_language": "en"
        }"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert_eq!(config.last_update_check_unix, 1765000000);
        assert_eq!(config.dismissed_update_version, "1.2.0");
        assert_eq!(config.ui_language, "en");
        let saved = serde_json::to_string(&config).expect("serialize");
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded, config);
    }

    #[test]
    fn old_config_without_auto_update_check_loads_as_on() {
        let raw = r#"{"listen_port": 9001, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(config.auto_update_check);
        assert!(AppConfig::default().auto_update_check);
    }

    #[test]
    fn explicit_auto_update_check_off_is_preserved() {
        let raw = r#"{"auto_update_check": false, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(!config.auto_update_check);
    }

    #[test]
    fn old_config_without_tray_notice_flag_loads_as_not_shown() {
        let raw = r#"{"listen_port": 9001, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("old config must load");
        assert!(!config.tray_notice_shown);
        assert!(!AppConfig::default().tray_notice_shown);
    }

    #[test]
    fn tray_notice_shown_true_round_trips() {
        let raw = r#"{"tray_notice_shown": true, "destinations": []}"#;
        let config: AppConfig = serde_json::from_str(raw).expect("config must load");
        assert!(config.tray_notice_shown);
        let saved = serde_json::to_string(&config).expect("serialize");
        assert!(saved.contains("\"tray_notice_shown\":true"));
        let reloaded: AppConfig = serde_json::from_str(&saved).expect("reload");
        assert_eq!(reloaded, config);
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
