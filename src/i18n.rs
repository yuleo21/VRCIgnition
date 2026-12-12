//! File-based localization. The string tables live in `locales/`
//! next to the repository root as flat JSON objects (key -> text)
//! and are embedded at build time, so the app needs no locale file
//! at runtime. Two locales ship, English and Japanese (SPEC 2.12).
//!
//! `t(key)` returns the localized text from the active locale,
//! then from the other shipped locale, or the key itself when the
//! key is missing everywhere, so a gap shows up in the UI instead
//! of failing silently. `tf(key, args)` additionally replaces
//! `{name}` placeholders in the text. KEYS lists every key the
//! code may ask for; unit tests assert each shipped locale file
//! contains all of them (and nothing the list does not know), so
//! the tables and the code cannot drift apart unnoticed.
//!
//! Which locale is active is decided by resolve_language from
//! the stored setting, the installer's recorded choice and the
//! system language; init applies it at startup and set_language
//! switches it at runtime (the Settings selector).
//!
//! Convention the tests rely on: keys are string literals passed
//! directly to `t` / `tf` (as `i18n::t("...")` / `i18n::tf("...")`),
//! and `tf` arguments are written inline as `&[("name", ...)]`.
//! The source scan in the tests finds call sites by that shape; a
//! key passed through a variable, or a call through an aliased
//! import, would escape the scan, so do not write those.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

struct Locale {
    code: &'static str,
    json: &'static str,
    table: OnceLock<HashMap<&'static str, &'static str>>,
}

static LOCALES: [Locale; 2] = [
    Locale {
        code: "en",
        json: include_str!("../locales/en.json"),
        table: OnceLock::new(),
    },
    Locale {
        code: "ja",
        json: include_str!("../locales/ja.json"),
        table: OnceLock::new(),
    },
];

/// The fallback language: the locale lookups end here, and
/// language resolution returns it when nothing else decides.
pub const DEFAULT_LANGUAGE: &str = "en";

/// Index into LOCALES of the default language.
const DEFAULT_INDEX: usize = 0;

/// Index into LOCALES of the active language. A plain atomic,
/// so a lookup reads it without taking any lock.
static ACTIVE_LANGUAGE: AtomicUsize = AtomicUsize::new(DEFAULT_INDEX);

fn language_index(code: &str) -> Option<usize> {
    LOCALES.iter().position(|locale| locale.code == code)
}

/// One locale's parsed table, parsed on first use and kept for
/// the process's life (the parsed strings are leaked to give
/// them a 'static lifetime). Only the languages actually looked
/// up are ever parsed: a run that stays in one language never
/// pays the parse or the memory for the other.
fn table(code: &str) -> &'static HashMap<&'static str, &'static str> {
    static EMPTY: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let Some(locale) = LOCALES.iter().find(|locale| locale.code == code) else {
        return EMPTY.get_or_init(HashMap::new);
    };
    locale.table.get_or_init(|| {
        let parsed: HashMap<String, String> = serde_json::from_str(locale.json).unwrap_or_default();
        parsed
            .into_iter()
            .map(|(key, text)| {
                (
                    &*Box::leak(key.into_boxed_str()),
                    &*Box::leak(text.into_boxed_str()),
                )
            })
            .collect()
    })
}

/// Decides the active language (SPEC 2.12). An explicit "en" or
/// "ja" setting wins. With no stored setting at all (None or an
/// empty value — the first run), the installer's recorded choice
/// seeds the decision. Anything else — "auto", an unknown value,
/// or no installer record — follows the system: a Japanese
/// Windows UI gives Japanese, everything else English, which is
/// also the final fallback.
pub fn resolve_language(
    config: Option<&str>,
    installer: Option<&str>,
    os_japanese: bool,
) -> &'static str {
    match config {
        Some("en") => return "en",
        Some("ja") => return "ja",
        None | Some("") => match installer {
            Some("en") => return "en",
            Some("ja") => return "ja",
            _ => {}
        },
        Some(_) => {}
    }
    if os_japanese {
        "ja"
    } else {
        DEFAULT_LANGUAGE
    }
}

/// Applies the resolved language at startup. Later changes go
/// through set_language.
pub fn init(language: &str) {
    set_language(language);
}

/// Switches the active language; a language with no shipped
/// locale file falls back to the default. Called at startup by
/// init and at runtime by the Settings selector, whose change
/// takes effect immediately.
pub fn set_language(language: &str) {
    let index = language_index(language).unwrap_or(DEFAULT_INDEX);
    ACTIVE_LANGUAGE.store(index, Ordering::Relaxed);
}

/// The currently active language code.
pub fn active_language() -> &'static str {
    LOCALES
        .get(ACTIVE_LANGUAGE.load(Ordering::Relaxed))
        .map(|locale| locale.code)
        .unwrap_or(DEFAULT_LANGUAGE)
}

/// The localized text for `key`: the active locale first, then
/// the other shipped locale, then the key itself when missing.
pub fn t(key: &'static str) -> &'static str {
    let active = active_language();
    if let Some(text) = table(active).get(key) {
        return text;
    }
    for locale in &LOCALES {
        if locale.code == active {
            continue;
        }
        if let Some(text) = table(locale.code).get(key) {
            return text;
        }
    }
    key
}

/// `t` plus `{name}` placeholder replacement. The result is
/// built in one scan of the text; a placeholder with no matching
/// argument is left as it is.
pub fn tf(key: &'static str, args: &[(&str, &str)]) -> String {
    let template = t(key);
    if args.is_empty() {
        return template.to_string();
    }
    let extra: usize = args.iter().map(|(_, value)| value.len()).sum();
    let mut out = String::with_capacity(template.len() + extra);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            break;
        };
        let name = &after[..close];
        match args.iter().find(|(arg, _)| *arg == name) {
            Some((_, value)) => {
                out.push_str(&rest[..open]);
                out.push_str(value);
            }
            None => out.push_str(&rest[..open + 1 + close + 1]),
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Every key the code can look up, in one list. A unit test checks
/// that the shipped locale contains all of them (and no extras),
/// so a renamed or dropped key fails the test suite instead of
/// silently showing the raw key in the UI. Used by the tests.
#[cfg(test)]
pub const KEYS: &[&str] = &[
    "apps.add",
    "apps.clear_selection",
    "apps.create_folder",
    "apps.drop_hint",
    "apps.empty",
    "apps.folder_name_hint",
    "apps.guide_step1",
    "apps.guide_step2",
    "apps.guide_step3",
    "apps.no_selection_hover",
    "apps.select_all",
    "apps.selected_count",
    "apps.start_selected",
    "apps.stop_selected",
    "apps.title",
    "apps.ungrouped",
    "card.relay",
    "card.settings",
    "common.browse",
    "common.cancel",
    "common.connected",
    "common.folder",
    "common.not_connected",
    "common.not_running",
    "common.ok",
    "common.port_invalid",
    "common.running",
    "common.stopped",
    "common.stopping",
    "conflict.dismiss",
    "conflict.note_skipped",
    "conflict.owner_none",
    "conflict.text",
    "conflict.title",
    "conflict.use_fallback",
    "ctx.hmd_connect",
    "ctx.hmd_disconnect",
    "ctx.preset",
    "ctx.steamvr_start",
    "ctx.steamvr_stop",
    "ctx.vrchat_exit",
    "ctx.vrchat_launch",
    "ctx.vrchat_start",
    "folder.delete",
    "folder.rename",
    "folder.start_all",
    "folder.stop_all",
    "instance.already_running",
    "log.app.added_app",
    "log.app.auto_failed",
    "log.app.auto_fallback",
    "log.app.auto_skipped_confirm",
    "log.app.auto_skipped_self",
    "log.app.auto_started",
    "log.app.fallback_skip",
    "log.app.folder_not_added",
    "log.app.folder_rename_rejected",
    "log.app.invalid_override",
    "log.app.login_failed",
    "log.app.login_headless_changed",
    "log.app.login_registered",
    "log.app.login_removed",
    "log.app.no_apps",
    "log.app.no_default_preset",
    "log.app.no_packets",
    "log.app.no_targets",
    "log.app.port_held_by_other",
    "log.app.preset_deleted",
    "log.app.preset_launching",
    "log.app.preset_missing",
    "log.app.preset_removed_before_start",
    "log.app.preset_rename_empty",
    "log.app.relay_failed",
    "log.app.start_skipped",
    "log.app.started_selected",
    "log.app.stop_skipped",
    "log.app.stopped_selected",
    "log.app.tray_create_failed",
    "log.app.tray_hidden",
    "log.app.tray_icon_failed",
    "log.app.tray_lost",
    "log.app.background_deferred",
    "log.app.background_started",
    "log.app.memory",
    "log.app.memory_when_tray_hide",
    "log.app.memory_when_background",
    "log.app.memory_when_background_settled",
    "log.app.tray_notice",
    "log.app.tray_notice_skipped",
    "log.app.trigger_delayed",
    "log.app.vrchat_launch_failed",
    "log.app.vrchat_steam_launch",
    "log.clear",
    "log.config.backup_failed",
    "log.config.backup_note",
    "log.config.corrupt",
    "log.config.invalid_port",
    "log.config.read_failed",
    "log.config.save_failed",
    "log.config.serialize_failed",
    "log.config.stale_port",
    "log.copy",
    "log.copied",
    "log.copy_hover",
    "log.font.candidate_skipped",
    "log.font.loaded",
    "log.font.none",
    "log.launcher.already_exited",
    "log.launcher.already_running",
    "log.launcher.close_requested",
    "log.launcher.empty_path",
    "log.launcher.exited",
    "log.launcher.exit_status",
    "log.launcher.shell_failed",
    "log.launcher.shell_no_handle",
    "log.launcher.shell_no_pid",
    "log.launcher.start_failed",
    "log.launcher.started",
    "log.launcher.started_admin",
    "log.launcher.status_check_failed",
    "log.launcher.status_check_failed_plain",
    "log.launcher.stop_failed",
    "log.launcher.stop_failed_admin",
    "log.launcher.stop_wait_timeout",
    "log.launcher.stopped",
    "log.launcher.vrchat_adopted",
    "log.launcher.vrchat_adopted_window",
    "log.launcher.vrchat_launch_deferred",
    "log.launcher.vrchat_launch_dropped",
    "log.launcher.window_shown",
    "log.oscquery.http_accept",
    "log.oscquery.http_port_failed",
    "log.oscquery.http_spawn_failed",
    "log.oscquery.http_start_failed",
    "log.oscquery.mdns_build_failed",
    "log.oscquery.mdns_daemon_failed",
    "log.oscquery.mdns_register_failed",
    "log.platform.login_update_failed",
    "log.platform.login_updated",
    "log.relay.already_running",
    "log.relay.bind_failed",
    "log.relay.fallback_bind_failed",
    "log.relay.fallback_port_read_failed",
    "log.relay.fallback_started",
    "log.relay.invalid_port",
    "log.relay.port_in_use",
    "log.relay.port_in_use_unknown",
    "log.relay.resolve_failed",
    "log.relay.resolve_none",
    "log.relay.resolver_spawn_failed",
    "log.relay.runtime_failed",
    "log.relay.send_failed",
    "log.relay.send_socket_failed",
    "log.relay.skip_blocked",
    "log.relay.sockets_failed",
    "log.relay.started",
    "log.relay.stopped",
    "log.relay.stopped_fallback",
    "log.relay.test_failed",
    "log.relay.test_not_sent",
    "log.relay.test_sent",
    "log.relay.test_socket_failed",
    "log.relay.thread_slow_stop",
    "log.relay.thread_spawn_failed",
    "log.relay.udp_recv_error",
    "log.tray.add_failed",
    "log.tray.setversion_failed",
    "log.tray.window_failed",
    "log.tray.hook_failed",
    "log.tray.exit_fallback",
    "log.tray.context_startup",
    "log.tray.context_taskbar",
    "log.title",
    "log.update.bad_installer",
    "log.update.check_failed",
    "log.update.download_failed",
    "log.update.found",
    "log.update.launch_failed",
    "log.update.thread_spawn_failed",
    "log.update.up_to_date",
    "log.watcher.hmd_connected",
    "log.watcher.hmd_disconnected",
    "log.watcher.unknown",
    "log.watcher.vrchat_busy_cleared_bootstrapper",
    "log.watcher.vrchat_busy_cleared_process",
    "log.watcher.vrchat_busy_cleared_window",
    "log.watcher.vrchat_exited",
    "log.watcher.vrchat_started",
    "log.watcher.vrchat_window_size_first",
    "platform.login_windows_only",
    "platform.no_parent",
    "platform.open_folder_failed",
    "platform.open_windows_only",
    "platform.reg_create_failed",
    "platform.reg_delete_failed",
    "platform.reg_set_failed",
    "platform.task_user_failed",
    "preset.apps_label",
    "preset.clear_default",
    "preset.default_suffix",
    "preset.delete",
    "preset.duplicate",
    "preset.empty",
    "preset.launch",
    "preset.new",
    "preset.new_hover",
    "preset.no_apps",
    "preset.note",
    "preset.rename",
    "preset.select_hover",
    "preset.set_default",
    "preset.title",
    "row.args_hover",
    "row.browse_hover",
    "row.file_hint",
    "row.grip_hover",
    "row.port_hover",
    "row.relay",
    "row.relay_hover",
    "row.remove",
    "row.running_unstoppable",
    "row.select_hover",
    "row.stop_elevated_hover",
    "row.use_osc",
    "row.use_osc_hover",
    "row.working_dir",
    "settings.advanced",
    "settings.advertised_override",
    "settings.advertised_override_hint",
    "settings.advertised_override_hover",
    "settings.auto_fallback",
    "settings.auto_fallback_hover",
    "settings.auto_start_relay",
    "settings.config_path",
    "settings.group_operation",
    "settings.group_setup",
    "settings.language",
    "settings.language_auto",
    "settings.minimize_to_tray",
    "settings.minimize_to_tray_hover",
    "settings.open_folder",
    "settings.open_folder_hover",
    "settings.quit",
    "settings.start_headless_on_login",
    "settings.start_headless_on_login_disabled_hover",
    "settings.start_headless_on_login_hover",
    "settings.start_on_login",
    "settings.start_on_login_hover",
    "settings.stop_on_exit",
    "settings.stop_on_exit_hover",
    "settings.version",
    "stage.fetched",
    "stage.receiving",
    "stage.waiting",
    "sum.entry",
    "sum.hmd_connect",
    "sum.hmd_disconnect",
    "sum.joiner",
    "sum.steamvr_start",
    "sum.steamvr_stop",
    "sum.vrchat_exit",
    "sum.vrchat_start",
    "top.connected_method",
    "top.flow",
    "top.flow_duplicate",
    "top.flow_fallback",
    "top.no_packets_hint",
    "top.no_targets_hint",
    "top.stale_port_hint",
    "top.hmd",
    "top.listen_port",
    "top.listen_port_disabled_hover",
    "top.listen_port_hover",
    "top.retry_fixed_port",
    "top.running_fallback",
    "top.rx",
    "top.start_relay",
    "top.stop_relay",
    "top.tx",
    "tray.exit",
    "tray.notice_text",
    "tray.notice_title",
    "tray.show",
    "update.auto_check",
    "update.available",
    "update.balloon_text",
    "update.balloon_title",
    "update.check_button",
    "update.check_hover",
    "update.check_disabled_hover",
    "update.dismiss_version",
    "update.downloading",
    "update.downloading_unknown",
    "update.launching_installer",
    "update.now",
    "update.remind_next",
    "update.status_checking",
    "update.status_failed",
    "update.status_download_failed",
    "update.status_bad_installer",
    "update.status_launch_failed",
    "update.status_latest",
    "vrchat.avoid_osc_in_conflict",
    "vrchat.avoid_osc_in_conflict_hover",
    "vrchat.avoid_osc_out_conflict",
    "vrchat.avoid_osc_out_conflict_hover",
    "vrchat.custom_options",
    "vrchat.instance_custom",
    "vrchat.instance_pid",
    "vrchat.instance_ports",
    "vrchat.instance_preset",
    "vrchat.instance_queued",
    "vrchat.instance_queued_wait",
    "vrchat.instance_starting",
    "vrchat.launch",
    "vrchat.launch_default",
    "vrchat.launch_default_hover",
    "vrchat.launch_hover",
    "vrchat.launcher_hint",
    "vrchat.launcher_hover",
    "vrchat.launcher_label",
    "vrchat.not_tracked",
    "vrchat.show_window",
    "vrchat.show_window_disabled_hover",
    "vrchat.steam_open_failed",
    "vrchat.steam_windows_only",
    "vrchat.stop",
    "vrchat.stop_cancel_queued",
    "vrchat.stop_cancel_queued_hover",
    "vrchat.stop_hover",
    "vrchat.stop_disabled_hover",
    "vrchat.stop_multiple_disabled_hover",
    "vrchat.target_detected",
    "vrchat.target_missing_suffix",
    "vrchat.target_steam",
    "vrchat.target_steam_missing_suffix",
    "vrchat.using_custom",
    "vrchat.using_settings",
    "args.desktop_mode",
    "args.desktop_mode_hover",
    "args.fps_cap",
    "args.hint_default",
    "args.fps_hover",
    "args.profile",
    "args.profile_hint",
    "args.profile_hover",
    "args.osc_custom",
    "args.osc_custom_hover",
    "args.osc_disabled_hover",
    "args.osc_recv_label",
    "args.osc_send_label",
    "args.osc_send_port_field",
    "args.port_word",
    "args.priority",
    "args.main_thread_priority",
    "args.priority_hover",
    "args.priority_lowest",
    "args.priority_below",
    "args.priority_normal",
    "args.priority_above",
    "args.priority_highest",
    "args.debug_gui",
    "args.debug_gui_hover",
    "args.debug_group",
    "args.sdk_log",
    "args.sdk_log_hover",
    "args.udon_log",
    "args.udon_log_hover",
    "args.midi_label",
    "args.hint_optional",
    "args.midi_hover",
    "args.watch_worlds",
    "args.watch_worlds_hover",
    "args.watch_avatars",
    "args.watch_avatars_hover",
    "args.screen_width",
    "args.screen_height",
    "args.fullscreen_label",
    "args.fullscreen_value",
    "args.windowed_value",
    "args.world_label",
    "args.world_hint",
    "args.world_hover",
    "args.extra_label",
    "args.extra_hint",
    "args.extra_hover",
    "args.invalid_numbers",
    "args.osc_mismatch",
    "row.name",
    "row.host",
    "row.port",
    "row.test_packet",
    "row.test_packet_hover",
    "row.file",
    "row.args",
    "row.auto_header_empty",
    "row.auto_header",
    "row.auto_note",
    "row.order",
    "row.up_disabled_hover",
    "row.down_disabled_hover",
    "row.up_hover",
    "row.down_hover",
    "row.details",
    "row.start_on_launch",
    "row.start_on_launch_hover",
    "row.hmd",
    "row.on_hmd_connect",
    "row.on_hmd_disconnect",
    "row.on_steamvr_start",
    "row.on_steamvr_stop",
    "row.on_vrchat_start",
    "row.on_vrchat_stop",
    "row.delay",
    "row.delay_hover",
    "row.action",
    "row.add_condition",
    "row.condition_delay_hover",
    "row.conditions",
    "row.conditions_note",
    "row.req_any",
    "row.req_disconnected",
    "row.apply",
    "row.apply_disabled_hover",
    "row.apply_hover",
    "row.apply_note",
    "row.discard",
    "row.discard_disabled_hover",
    "row.discard_hover",
    "row.auto_unapplied",
    "common.none",
    "common.start",
    "common.stop",
    "preset.copy_suffix",
    "preset.default_name",
    "app_state.deleted_app",
    "common.unknown",
    "log.instance.exit_event_failed",
    "log.instance.mutex_failed",
    "common.delete",
    "confirm.delete_app",
    "confirm.delete_preset",
    "confirm.delete_folder",
    "apps.undo",
    "apps.redo",
    "apps.undo_hover",
    "apps.redo_hover",
    "apps.undo_none",
    "apps.redo_none",
    "log.history.undo",
    "log.history.redo",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_file_parses_and_covers_every_key() {
        for locale in &LOCALES {
            let table: HashMap<String, String> = serde_json::from_str(locale.json)
                .unwrap_or_else(|err| panic!("locale {} must parse: {err}", locale.code));
            for key in KEYS {
                assert!(
                    table.contains_key(*key),
                    "locale {} is missing key {key}",
                    locale.code
                );
            }
            for key in table.keys() {
                assert!(
                    KEYS.contains(&key.as_str()),
                    "locale {} has key {key} that KEYS does not list",
                    locale.code
                );
            }
        }
    }

    #[test]
    fn lookup_returns_text_and_missing_key_returns_itself() {
        assert_eq!(t("common.ok"), "OK");
        assert_eq!(t("no.such.key"), "no.such.key");
    }

    #[test]
    fn resolve_language_prefers_an_explicit_setting() {
        assert_eq!(resolve_language(Some("en"), Some("ja"), true), "en");
        assert_eq!(resolve_language(Some("ja"), Some("en"), false), "ja");
        assert_eq!(resolve_language(Some("en"), None, false), "en");
        assert_eq!(resolve_language(Some("ja"), None, true), "ja");
    }

    #[test]
    fn resolve_language_seeds_from_the_installer_only_without_a_setting() {
        assert_eq!(resolve_language(None, Some("ja"), false), "ja");
        assert_eq!(resolve_language(None, Some("en"), true), "en");
        assert_eq!(resolve_language(Some(""), Some("ja"), false), "ja");
        // An explicit "auto" follows the system; the installer
        // record no longer applies once a setting is stored.
        assert_eq!(resolve_language(Some("auto"), Some("ja"), false), "en");
        assert_eq!(resolve_language(Some("auto"), Some("en"), true), "ja");
    }

    #[test]
    fn resolve_language_falls_back_to_the_system_then_english() {
        assert_eq!(resolve_language(None, None, true), "ja");
        assert_eq!(resolve_language(None, None, false), "en");
        assert_eq!(resolve_language(Some("auto"), None, true), "ja");
        assert_eq!(resolve_language(Some("auto"), None, false), "en");
        // Unknown values decide nothing.
        assert_eq!(resolve_language(Some("fr"), None, true), "ja");
        assert_eq!(resolve_language(Some("fr"), None, false), "en");
        assert_eq!(resolve_language(None, Some("fr"), true), "ja");
        assert_eq!(resolve_language(None, Some("fr"), false), "en");
    }

    /// The `{name}` placeholders a locale string uses.
    fn json_placeholders(text: &str) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find('}') else { break };
            let name = &rest[..close];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                out.insert(name.to_string());
            }
            rest = &rest[close + 1..];
        }
        out
    }

    /// Every key must use the same placeholder set in English and
    /// in Japanese: tf() passes one argument list per call site,
    /// so a placeholder present in only one locale would stay
    /// unreplaced there.
    #[test]
    fn placeholder_sets_match_between_locales() {
        let table = |code: &str| -> HashMap<String, String> {
            let json = LOCALES
                .iter()
                .find(|locale| locale.code == code)
                .unwrap_or_else(|| panic!("locale {code} ships"))
                .json;
            serde_json::from_str(json).unwrap_or_else(|err| panic!("locale {code} parses: {err}"))
        };
        let en = table("en");
        let ja = table("ja");
        for key in KEYS {
            assert_eq!(
                json_placeholders(&en[*key]),
                json_placeholders(&ja[*key]),
                "placeholder sets differ between en and ja for {key}"
            );
        }
    }

    #[test]
    fn placeholders_are_replaced() {
        let text = tf("update.available", &[("version", "1.2.3")]);
        assert!(text.contains("1.2.3"), "text: {text}");
        assert!(!text.contains("{version}"), "text: {text}");
    }

    /// Every key passed to t()/tf() anywhere in src/ must exist
    /// in the Japanese locale, and every tf() call site must pass
    /// exactly the placeholder names its locale string uses. The
    /// scan reads the crate sources from disk (recursively, so a
    /// module in a subdirectory is covered), so it only runs in
    /// the repo checkout (cargo test), which is where key drift
    /// would be introduced. It finds call sites by their shape —
    /// see the convention in the module docs.
    #[test]
    fn keys_used_in_code_exist_in_locale() {
        use std::collections::BTreeSet;

        fn key_shape(key: &str) -> bool {
            !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_')
        }

        /// The placeholder names a tf() call site passes: the
        /// first element of each `("name", ...)` tuple inside the
        /// `&[ ... ]` argument list that follows the key. Returns
        /// None when no readable list follows (a shape the module
        /// convention rules out).
        fn tf_placeholder_names(after_key: &str) -> Option<BTreeSet<String>> {
            let start = after_key.find("&[")?;
            if start > 200 {
                return None;
            }
            let text = &after_key[start + 2..];
            // Find the ']' that closes the list, skipping string
            // literals and counting nested brackets.
            let mut depth = 1usize;
            let mut in_string = false;
            let mut escaped = false;
            let mut end = None;
            for (i, c) in text.char_indices() {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        in_string = false;
                    }
                    continue;
                }
                match c {
                    '"' => in_string = true,
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let span = &text[..end?];
            let mut names = BTreeSet::new();
            let mut rest = span;
            while let Some(open) = rest.find('(') {
                rest = &rest[open + 1..];
                let after = rest.trim_start();
                let Some(stripped) = after.strip_prefix('"') else {
                    continue;
                };
                let Some(close) = stripped.find('"') else {
                    continue;
                };
                let name = &stripped[..close];
                // A tuple's first element is followed by a comma;
                // anything else is a nested call's argument, not
                // a placeholder name.
                if stripped[close + 1..].trim_start().starts_with(',')
                    && !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                {
                    names.insert(name.to_string());
                }
            }
            Some(names)
        }

        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        let mut stack = vec![src_dir];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src dir") {
                let path = entry.expect("src entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    // This file itself is skipped: it contains the
                    // needle literals, which would read as fake keys.
                    && path.file_name().is_some_and(|n| n != "i18n.rs")
                {
                    files.push(path);
                }
            }
        }
        assert!(
            !files.is_empty(),
            "scan found no sources; the scan is broken"
        );

        let mut used: Vec<String> = Vec::new();
        let mut tf_sites: Vec<(String, BTreeSet<String>, std::path::PathBuf)> = Vec::new();
        for path in &files {
            let text = std::fs::read_to_string(path).expect("read source");
            // Calls are often wrapped as `i18n::tf(\n "key", ...)`,
            // so allow whitespace between the paren and the quote.
            for needle in ["::tf(", "::t("] {
                let mut rest = text.as_str();
                while let Some(pos) = rest.find(needle) {
                    rest = &rest[pos + needle.len()..];
                    let after = rest.trim_start();
                    if let Some(stripped) = after.strip_prefix('"') {
                        if let Some(end) = stripped.find('"') {
                            let key = &stripped[..end];
                            if key_shape(key) {
                                used.push(key.to_string());
                                if needle == "::tf(" {
                                    let names = tf_placeholder_names(&stripped[end + 1..])
                                        .unwrap_or_else(|| {
                                            panic!(
                                                "tf call for {key} in {} has no readable \
                                                 &[ ... ] argument list",
                                                path.display()
                                            )
                                        });
                                    tf_sites.push((key.to_string(), names, path.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(!used.is_empty(), "scan found no keys; the scan is broken");
        assert!(
            !tf_sites.is_empty(),
            "scan found no tf calls; the scan is broken"
        );
        let ja_json = LOCALES
            .iter()
            .find(|locale| locale.code == "ja")
            .expect("the Japanese locale ships")
            .json;
        let map: HashMap<String, String> = serde_json::from_str(ja_json).expect("locale parses");
        for key in &used {
            assert!(
                map.contains_key(key.as_str()),
                "key used in code is missing from ja.json: {key}"
            );
        }
        for (key, names, path) in &tf_sites {
            let expected = json_placeholders(&map[key.as_str()]);
            assert_eq!(
                *names,
                expected,
                "tf placeholders for {key} in {} differ from ja.json",
                path.display()
            );
        }
    }
}
