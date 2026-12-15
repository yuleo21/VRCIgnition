//! Shared entry model for the app list: one registered app's
//! runtime entry and its unapplied automation edits. Kept apart
//! from both the UI (app) and the list-state helpers (app_state)
//! so neither has to depend on the other for these types.

use crate::config::{
    event_slot, ConditionRule, DestinationConfig, EventSetting, Requirement, TriggerAction,
    EVENT_SLOTS,
};
use crate::i18n;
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
    // The Automation header summary for the applied config, built
    // when the entry is created and when a draft is applied
    // instead of on every frame. The language it was built in is
    // kept alongside; the accessor rebuilds it when the active
    // language has changed since.
    pub(crate) automation_summary_cache: String,
    pub(crate) automation_summary_language: &'static str,
    // Runtime state for bulk start/stop. Never saved to config.json.
    pub(crate) selected: bool,
    // The row's natural width, measured by the row itself on
    // every frame it is drawn (see show_destination): the width
    // its fixed controls and minimum-size fields add up to. The
    // row is laid out in a strip at least this wide, so inside a
    // narrower scroll column the row keeps its layout and is
    // reached by scrolling sideways. Runtime only, never saved.
    pub(crate) natural_width: f32,
    // When the test packet was last sent from this row, for
    // the transient "Sent" label next to the button. Runtime
    // only, never saved.
    pub(crate) test_sent_at: Option<std::time::Instant>,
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

/// Compact summary of the non-None trigger actions, shown in the
/// Automation header while the subsection is collapsed.
fn compute_automation_summary(cfg: &DestinationConfig) -> String {
    // One event-name set (sum.*) serves the summary, the log
    // context and the automation editor, so the same event is
    // named the same way everywhere it appears.
    let mut parts = Vec::new();
    for (label, action) in [
        (i18n::t("sum.hmd_connect"), cfg.on_hmd_connect),
        (i18n::t("sum.hmd_disconnect"), cfg.on_hmd_disconnect),
        (i18n::t("sum.steamvr_start"), cfg.on_steamvr_start),
        (i18n::t("sum.steamvr_stop"), cfg.on_steamvr_stop),
        (i18n::t("sum.vrchat_start"), cfg.on_vrchat_start),
        (i18n::t("sum.vrchat_stop"), cfg.on_vrchat_stop),
    ] {
        if action != TriggerAction::None {
            parts.push(i18n::tf(
                "sum.entry",
                &[("event", label), ("action", action.label())],
            ));
        }
    }
    for rule in &cfg.conditions {
        let armed = rule.action != TriggerAction::None
            && (rule.hmd != Requirement::Any
                || rule.steamvr != Requirement::Any
                || rule.vrchat != Requirement::Any);
        if armed {
            parts.push(i18n::tf(
                "sum.entry",
                &[
                    ("event", i18n::t("row.conditions")),
                    ("action", rule.action.label()),
                ],
            ));
        }
    }
    parts.join(i18n::t("sum.joiner"))
}

impl DestinationEntry {
    pub(crate) fn from_config(id: u64, config: DestinationConfig) -> Self {
        let port_text = config.port.to_string();
        let working_dir_text = config.working_dir.clone().unwrap_or_default();
        let automation_draft = AutomationDraft::from_config(&config);
        let automation_summary_cache = compute_automation_summary(&config);
        let automation_summary_language = i18n::active_language();
        Self {
            id,
            config,
            port_text,
            working_dir_text,
            automation_draft,
            automation_summary_cache,
            automation_summary_language,
            selected: false,
            natural_width: 0.0,
            test_sent_at: None,
        }
    }

    /// The cached Automation header summary for the applied
    /// config. Rebuilt here only when the UI language changed
    /// since it was last built; applied-settings changes go
    /// through refresh_automation_summary.
    pub(crate) fn automation_summary(&mut self) -> &str {
        if self.automation_summary_language != i18n::active_language() {
            self.refresh_automation_summary();
        }
        &self.automation_summary_cache
    }

    /// Rebuilds the cached Automation header summary from the
    /// applied config. Called when a draft is applied; entry
    /// creation builds the cache in from_config.
    pub(crate) fn refresh_automation_summary(&mut self) {
        self.automation_summary_cache = compute_automation_summary(&self.config);
        self.automation_summary_language = i18n::active_language();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triggers::TriggerSource;

    #[test]
    fn automation_summary_lists_only_set_actions() {
        // The expected text is in the default locale (English):
        // the tests never init a language, so i18n resolves to
        // the fallback. The composition — which entries appear,
        // in which order, joined how — is what is tested here;
        // the wording itself is covered by the i18n tests.
        let mut cfg = DestinationConfig::default();
        assert_eq!(compute_automation_summary(&cfg), "");
        cfg.on_hmd_connect = TriggerAction::Start;
        cfg.on_steamvr_stop = TriggerAction::Start;
        assert_eq!(
            compute_automation_summary(&cfg),
            "HMD connect: Start, SteamVR stop: Start"
        );
        // Start on launch is not automation (it moved out of the
        // subsection in revision 41) and stays out of the summary.
        cfg.start_on_launch = true;
        assert_eq!(
            compute_automation_summary(&cfg),
            "HMD connect: Start, SteamVR stop: Start"
        );
        cfg.on_vrchat_start = TriggerAction::Start;
        cfg.on_vrchat_stop = TriggerAction::Stop;
        assert_eq!(
            compute_automation_summary(&cfg),
            "HMD connect: Start, SteamVR stop: Start, \
                 VRChat start: Start, VRChat stop: Stop"
        );
    }

    #[test]
    fn cached_summary_updates_only_when_the_draft_is_applied() {
        let mut cfg = DestinationConfig::default();
        cfg.on_hmd_connect = TriggerAction::Start;
        let mut entry = DestinationEntry::from_config(1, cfg);
        assert_eq!(entry.automation_summary(), "HMD connect: Start");

        // Editing the draft alone leaves the cached summary at
        // the applied settings.
        entry
            .automation_draft
            .event_mut(TriggerSource::SteamVr, false)
            .action = TriggerAction::Stop;
        assert_eq!(entry.automation_summary(), "HMD connect: Start");

        // Applying the draft and refreshing — the row's Apply
        // path — updates the cached summary.
        let draft = entry.automation_draft.clone();
        draft.apply_to(&mut entry.config);
        entry.refresh_automation_summary();
        assert_eq!(
            entry.automation_summary(),
            "HMD connect: Start, SteamVR stop: Stop"
        );
    }
}
