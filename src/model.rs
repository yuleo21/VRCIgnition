//! Shared entry model for the app list: one registered app's
//! runtime entry and its unapplied automation edits. Kept apart
//! from both the UI (app) and the list-state helpers (app_state)
//! so neither has to depend on the other for these types.

use crate::config::{ConditionRule, DestinationConfig, TriggerAction};
use crate::relay::RelayTarget;

pub(crate) struct DestinationEntry {
    pub(crate) id: u64,
    pub(crate) config: DestinationConfig,
    pub(crate) port_text: String,
    pub(crate) working_dir_text: String,
    // The Automation subsection's unapplied edits. The subsection
    // edits this draft only; the config — and with it everything
    // that fires, the header summary, and the saved file — keeps
    // the last applied values until the draft is applied (SPEC
    // 2.4). Memory only: quitting with unapplied edits drops them.
    pub(crate) automation_draft: AutomationDraft,
    // Runtime state for bulk start/stop. Never saved to config.json.
    pub(crate) selected: bool,
}

/// One app's automation settings as edited in the Automation
/// subsection: the six per-event actions with their delays, and
/// the condition rules. A mirror of the matching DestinationConfig
/// fields, kept apart so the subsection can edit a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutomationDraft {
    pub(crate) on_hmd_connect: TriggerAction,
    pub(crate) on_hmd_disconnect: TriggerAction,
    pub(crate) on_steamvr_start: TriggerAction,
    pub(crate) on_steamvr_stop: TriggerAction,
    pub(crate) on_vrchat_start: TriggerAction,
    pub(crate) on_vrchat_stop: TriggerAction,
    pub(crate) on_hmd_connect_delay_secs: u32,
    pub(crate) on_hmd_disconnect_delay_secs: u32,
    pub(crate) on_steamvr_start_delay_secs: u32,
    pub(crate) on_steamvr_stop_delay_secs: u32,
    pub(crate) on_vrchat_start_delay_secs: u32,
    pub(crate) on_vrchat_stop_delay_secs: u32,
    pub(crate) conditions: Vec<ConditionRule>,
}

impl AutomationDraft {
    pub(crate) fn from_config(config: &DestinationConfig) -> Self {
        Self {
            on_hmd_connect: config.on_hmd_connect,
            on_hmd_disconnect: config.on_hmd_disconnect,
            on_steamvr_start: config.on_steamvr_start,
            on_steamvr_stop: config.on_steamvr_stop,
            on_vrchat_start: config.on_vrchat_start,
            on_vrchat_stop: config.on_vrchat_stop,
            on_hmd_connect_delay_secs: config.on_hmd_connect_delay_secs,
            on_hmd_disconnect_delay_secs: config.on_hmd_disconnect_delay_secs,
            on_steamvr_start_delay_secs: config.on_steamvr_start_delay_secs,
            on_steamvr_stop_delay_secs: config.on_steamvr_stop_delay_secs,
            on_vrchat_start_delay_secs: config.on_vrchat_start_delay_secs,
            on_vrchat_stop_delay_secs: config.on_vrchat_stop_delay_secs,
            conditions: config.conditions.clone(),
        }
    }

    /// Writes the draft into the config, replacing the applied
    /// automation settings.
    pub(crate) fn apply_to(&self, config: &mut DestinationConfig) {
        config.on_hmd_connect = self.on_hmd_connect;
        config.on_hmd_disconnect = self.on_hmd_disconnect;
        config.on_steamvr_start = self.on_steamvr_start;
        config.on_steamvr_stop = self.on_steamvr_stop;
        config.on_vrchat_start = self.on_vrchat_start;
        config.on_vrchat_stop = self.on_vrchat_stop;
        config.on_hmd_connect_delay_secs = self.on_hmd_connect_delay_secs;
        config.on_hmd_disconnect_delay_secs = self.on_hmd_disconnect_delay_secs;
        config.on_steamvr_start_delay_secs = self.on_steamvr_start_delay_secs;
        config.on_steamvr_stop_delay_secs = self.on_steamvr_stop_delay_secs;
        config.on_vrchat_start_delay_secs = self.on_vrchat_start_delay_secs;
        config.on_vrchat_stop_delay_secs = self.on_vrchat_stop_delay_secs;
        config.conditions = self.conditions.clone();
    }

    /// Whether the draft holds anything the config does not:
    /// the subsection's Apply/Discard buttons and its header
    /// marker key off this.
    pub(crate) fn differs_from(&self, config: &DestinationConfig) -> bool {
        self.on_hmd_connect != config.on_hmd_connect
            || self.on_hmd_disconnect != config.on_hmd_disconnect
            || self.on_steamvr_start != config.on_steamvr_start
            || self.on_steamvr_stop != config.on_steamvr_stop
            || self.on_vrchat_start != config.on_vrchat_start
            || self.on_vrchat_stop != config.on_vrchat_stop
            || self.on_hmd_connect_delay_secs != config.on_hmd_connect_delay_secs
            || self.on_hmd_disconnect_delay_secs != config.on_hmd_disconnect_delay_secs
            || self.on_steamvr_start_delay_secs != config.on_steamvr_start_delay_secs
            || self.on_steamvr_stop_delay_secs != config.on_steamvr_stop_delay_secs
            || self.on_vrchat_start_delay_secs != config.on_vrchat_start_delay_secs
            || self.on_vrchat_stop_delay_secs != config.on_vrchat_stop_delay_secs
            || self.conditions != config.conditions
    }
}

impl DestinationEntry {
    pub(crate) fn from_config(id: u64, config: DestinationConfig) -> Self {
        let port_text = config.port.to_string();
        let working_dir_text = config.working_dir.clone().unwrap_or_default();
        let automation_draft = AutomationDraft::from_config(&config);
        Self {
            id,
            config,
            port_text,
            working_dir_text,
            automation_draft,
            selected: false,
        }
    }

    pub(crate) fn to_relay_target(&self) -> RelayTarget {
        RelayTarget::new(
            self.config.name.clone(),
            self.config.host.clone(),
            self.config.port,
            self.config.enabled,
        )
    }
}

