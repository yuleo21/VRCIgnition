//! Shared entry model for the app list: one registered app's
//! runtime entry and its unapplied automation edits. Kept apart
//! from both the UI (app) and the list-state helpers (app_state)
//! so neither has to depend on the other for these types.

use crate::config::{event_slot, ConditionRule, DestinationConfig, EventSetting, EVENT_SLOTS};
use crate::relay::RelayTarget;

pub struct DestinationEntry {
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
/// subsection: the six per-event settings in EVENT_SLOTS order,
/// and the condition rules. A mirror of the matching
/// DestinationConfig fields, kept apart so the subsection can
/// edit a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationDraft {
    pub(crate) events: [EventSetting; 6],
    pub(crate) conditions: Vec<ConditionRule>,
}

impl AutomationDraft {
    pub(crate) fn from_config(config: &DestinationConfig) -> Self {
        Self {
            events: EVENT_SLOTS.map(|(source, rising)| config.event(source, rising)),
            conditions: config.conditions.clone(),
        }
    }

    /// One event's setting, for the subsection's editors.
    pub(crate) fn event_mut(
        &mut self,
        source: crate::triggers::TriggerSource,
        rising: bool,
    ) -> &mut EventSetting {
        &mut self.events[event_slot(source, rising)]
    }

    /// Writes the draft into the config, replacing the applied
    /// automation settings.
    pub(crate) fn apply_to(&self, config: &mut DestinationConfig) {
        for (index, (source, rising)) in EVENT_SLOTS.iter().enumerate() {
            config.set_event(*source, *rising, self.events[index]);
        }
        config.conditions = self.conditions.clone();
    }

    /// Whether the draft holds anything the config does not:
    /// the subsection's Apply/Discard buttons and its header
    /// marker key off this.
    pub(crate) fn differs_from(&self, config: &DestinationConfig) -> bool {
        EVENT_SLOTS
            .iter()
            .enumerate()
            .any(|(index, (source, rising))| self.events[index] != config.event(*source, *rising))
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

