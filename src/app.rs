use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app_state::{
    display_advertised_ip, effective_folder, format_missing_preset_ids, format_preset_app_id,
    index_after_removal, missing_preset_app_ids, move_destination, move_destination_next_to,
    move_destination_to_folder, prune_profile_app_id, restore_deleted, selected_entry_ids,
    start_on_launch_ids, toggle_profile_app_id,
};
use crate::config::{
    self, AppConfig, ConditionRule, DestinationConfig, Requirement, TriggerAction, VrchatArgs,
    VrchatProfile, VrchatSettings,
};
use crate::handoff::{self, HandoffEntryId, RuntimeHandoff};
use crate::i18n;
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::platform;
use crate::relay::{PortConflict, RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::tray::{TrayChannel, TrayIcon};
use crate::triggers::{SourceStates, TriggerScheduler, TriggerSource};
use crate::update::ReleaseInfo;
use crate::vrchat;
use crate::watcher::{HmdStatus, HmdWatcher};

/// Launcher tracking id for VRChat itself. Registered apps use small
/// sequential ids, so u64::MAX can never collide with one.
const VRCHAT_ENTRY_ID: u64 = u64::MAX;

/// Runtime text buffers for the numeric fields of one VrchatArgs.
/// String fields and toggles edit the args directly; numbers go
/// through buffers so a half-typed value does not fight the user.
/// The editor is the live copy of the args while it exists; it is
/// written back to the config structs when the config is assembled.
struct VrchatArgsEditor {
    args: VrchatArgs,
    fps_text: String,
    profile_text: String,
    osc_in_text: String,
    osc_out_text: String,
    width_text: String,
    height_text: String,
}

impl VrchatArgsEditor {
    fn from_args(args: VrchatArgs) -> Self {
        Self {
            fps_text: args.fps.map(|v| v.to_string()).unwrap_or_default(),
            profile_text: args.profile.map(|v| v.to_string()).unwrap_or_default(),
            osc_in_text: args.osc_in_port.to_string(),
            osc_out_text: args.osc_out_port.to_string(),
            width_text: args.screen_width.map(|v| v.to_string()).unwrap_or_default(),
            height_text: args
                .screen_height
                .map(|v| v.to_string())
                .unwrap_or_default(),
            args,
        }
    }

    /// Parses the numeric buffers back into the args. A port buffer
    /// that does not parse as a nonzero port keeps the last value.
    fn sync_numbers(&mut self) {
        self.args.fps = parse_opt_u32(&self.fps_text);
        self.args.profile = parse_opt_u32(&self.profile_text);
        if let Ok(p) = self.osc_in_text.trim().parse::<u16>() {
            if p > 0 {
                self.args.osc_in_port = p;
            }
        }
        if let Ok(p) = self.osc_out_text.trim().parse::<u16>() {
            if p > 0 {
                self.args.osc_out_port = p;
            }
        }
        self.args.screen_width = parse_opt_u32(&self.width_text);
        self.args.screen_height = parse_opt_u32(&self.height_text);
    }

    /// Labels of the numeric fields whose buffer does not parse.
    /// Such a field is ignored when the arguments are built (an
    /// optional field falls back to unset; a port keeps its last
    /// value), so the editor marks it instead of letting the text
    /// and the effective value diverge silently.
    fn invalid_number_fields(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !opt_u32_text_valid(&self.fps_text) {
            out.push(i18n::t("args.fps_cap").to_string());
        }
        if !opt_u32_text_valid(&self.profile_text) {
            out.push(i18n::t("args.profile").to_string());
        }
        // The port fields only take part when custom OSC ports are
        // on; while off they are disabled and unused, so an old
        // invalid buffer there is not worth a note.
        if self.args.osc_override && !port_text_valid(&self.osc_in_text) {
            out.push(i18n::t("args.osc_recv_label").to_string());
        }
        if self.args.osc_override && !port_text_valid(&self.osc_out_text) {
            out.push(i18n::t("args.osc_send_port_field").to_string());
        }
        if !opt_u32_text_valid(&self.width_text) {
            out.push(i18n::t("args.screen_width").to_string());
        }
        if !opt_u32_text_valid(&self.height_text) {
            out.push(i18n::t("args.screen_height").to_string());
        }
        out
    }
}

fn parse_opt_u32(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok()
}

/// The relay values the VRChat OSC options are checked against
/// while editing: a custom send port that differs from the listen
/// port, or a send address that is not this computer, means the
/// relay receives nothing, which otherwise fails silently.
/// `local_ip` is resolved only when an editor on screen has custom
/// OSC ports on; it is None otherwise and the check cannot fire.
struct OscCheckContext {
    listen_port: u16,
    local_ip: Option<std::net::Ipv4Addr>,
}

/// An optional number field is valid blank (unset) or a plain
/// unsigned number. Anything else — full-width digits, units, a
/// sign — does not parse and the field is ignored.
fn opt_u32_text_valid(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed.parse::<u32>().is_ok()
}

/// A port field must hold a nonzero port number; anything else
/// keeps the last value instead of the typed one.
fn port_text_valid(text: &str) -> bool {
    text.trim().parse::<u16>().is_ok_and(|p| p > 0)
}

pub(crate) struct DestinationEntry {
    pub(crate) id: u64,
    pub(crate) config: DestinationConfig,
    port_text: String,
    working_dir_text: String,
    // The Automation subsection's unapplied edits. The subsection
    // edits this draft only; the config — and with it everything
    // that fires, the header summary, and the saved file — keeps
    // the last applied values until the draft is applied (SPEC
    // 2.4). Memory only: quitting with unapplied edits drops them.
    automation_draft: AutomationDraft,
    // Runtime state for bulk start/stop. Never saved to config.json.
    pub(crate) selected: bool,
}

/// One app's automation settings as edited in the Automation
/// subsection: the six per-event actions with their delays, and
/// the condition rules. A mirror of the matching DestinationConfig
/// fields, kept apart so the subsection can edit a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutomationDraft {
    on_hmd_connect: TriggerAction,
    on_hmd_disconnect: TriggerAction,
    on_steamvr_start: TriggerAction,
    on_steamvr_stop: TriggerAction,
    on_vrchat_start: TriggerAction,
    on_vrchat_stop: TriggerAction,
    on_hmd_connect_delay_secs: u32,
    on_hmd_disconnect_delay_secs: u32,
    on_steamvr_start_delay_secs: u32,
    on_steamvr_stop_delay_secs: u32,
    on_vrchat_start_delay_secs: u32,
    on_vrchat_stop_delay_secs: u32,
    conditions: Vec<ConditionRule>,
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

    fn to_relay_target(&self) -> RelayTarget {
        RelayTarget::new(
            self.config.name.clone(),
            self.config.host.clone(),
            self.config.port,
            self.config.enabled,
        )
    }
}

pub struct OscRelayApp {
    config_path: PathBuf,
    listen_port: u16,
    listen_port_text: String,
    watch_interval_ms: u64,
    destinations: Vec<DestinationEntry>,
    next_id: u64,
    relay: RelayController,
    launcher: Launcher,
    watcher: HmdWatcher,
    // The watcher snapshot logic() took on its latest pass. ui()
    // renders from this copy rather than polling the watcher
    // again, so a painted frame shows exactly the state its
    // trigger evaluation acted on.
    frame_hmd_status: HmdStatus,
    last_hmd_connected: bool,
    last_steamvr_running: bool,
    logger: Logger,
    auto_oscquery_fallback: bool,
    advertised_address_override: String,
    // The advertised address resolved from the override, cached.
    // Resolving the automatic address probes the routing table
    // through a UDP socket, and the panel renders every frame, so
    // the value is resolved at startup, when the override field
    // loses focus, and at relay start — never per frame. Only the
    // GUI warnings read it; the fallback start resolves fresh for
    // its own run.
    cached_advertised_ip: std::net::Ipv4Addr,
    auto_start_relay: bool,
    stop_apps_on_exit: bool,
    start_on_login: bool,
    minimize_to_tray: bool,
    tray_close_default_migrated: bool,
    // Tray icon thread, present only while minimize_to_tray is on and
    // the icon was created. Runtime state only.
    tray: Option<TrayIcon>,
    // The one channel to the tray thread (Show/Exit request flags,
    // and the main window handle the app publishes for the tray's
    // Win32 wake). Created once here and shared with every tray
    // spawn, so a settings toggle that restarts the tray can never
    // split it. update() polls the flags at the top of every frame.
    tray_channel: Arc<TrayChannel>,
    // Latched by update() when it acts on the channel's exit flag,
    // and by the self-update hand-off, so the close handler knows
    // the close now reaching it is a real exit, not a hide.
    allow_exit: AtomicBool,
    // True while the main window is hidden into the tray: set by the
    // close handler when it hides the window, cleared when the
    // window is shown again (the tray Show poll, or the tray-lost
    // recovery in update()). If the tray thread dies while this is
    // set, update() shows the window again, so the app is never left
    // running with no way to reach it.
    window_hidden: AtomicBool,
    pending_conflict: Option<PortConflict>,
    fallback_ephemeral_port: Option<u16>,
    folders: Vec<String>,
    new_folder_text: String,
    // Runtime state for folder rename edit mode. Never saved to config.json.
    renaming_folder: Option<String>,
    rename_buffer: String,
    // When set, the config is written once this time is reached. Every
    // change pushes the deadline out, so typing does not save per key.
    save_deadline: Option<Instant>,
    // The most recently deleted app and its index, for "Undo delete".
    // Runtime state only. Never saved to config.json.
    deleted_snapshot: Option<(DestinationConfig, usize)>,
    launch_actions_pending: bool,
    // Start-on-launch apps still waiting to be started. Drained one per
    // frame so a slow launch cannot stall the UI for the rest of them.
    pending_launch_ids: std::collections::VecDeque<u64>,
    // State passed by a headless process returning to the GUI. When
    // present, launch actions are resumed from the inherited PIDs rather
    // than re-running the normal start-on-launch queue.
    runtime_handoff: Option<RuntimeHandoff>,
    handoff_trigger_seed_pending: bool,
    // A close-to-background transition intentionally leaves managed apps
    // alive; ordinary Exit still honors stop_apps_on_exit.
    handing_off_to_headless: bool,
    // Apps of a launched profile still waiting to be started, with
    // the profile's log context. Drained one per frame through the
    // same staggering as the start-on-launch queue, so a profile
    // with several shell-association apps cannot stall the UI.
    pending_profile_start_ids: std::collections::VecDeque<(String, String)>,
    // (host, port) of the destinations the relay target list was last
    // built from. Edits that cannot change forwarding (names, files,
    // arguments, folders, order) leave the list alone, so a hostname
    // destination keeps its resolved address instead of dropping
    // packets until a rebuild re-resolves it.
    synced_target_keys: Vec<(String, u16)>,
    // The "minimized to tray" log notice is shown once per run.
    tray_hide_notice_logged: bool,
    // When the current relay run started and how many packets had
    // been received by then; drives the one-time no-packets hint.
    relay_start_mark: Option<(Instant, u64)>,
    relay_rx_hint_done: bool,
    // VRChat launching (SPEC 2.8): the manual setup's exe override
    // and argument editor. The editor holds the live manual args.
    vrchat_exe_override: String,
    vrchat_editor: VrchatArgsEditor,
    // The exe the next launch will use, from the last detection
    // (startup, override edit, or launch). None means the steam://
    // protocol fallback.
    detected_vrchat_exe: Option<PathBuf>,
    // Whether the override path names no existing file, from the
    // same detection. Cached with it: the panel renders every frame
    // and must not stat the path per frame (an override on a network
    // share or a spun-down disk would stall the UI on every mouse
    // move).
    vrchat_override_missing: bool,
    last_vrchat_running: bool,
    // Delayed trigger actions (SPEC 2.4) waiting for their
    // deadline, and the clock they are scheduled against: the
    // scheduler takes plain Durations, and this instant is the
    // fixed point they count from. Runtime state only.
    trigger_scheduler: TriggerScheduler,
    started_at: Instant,
    // VRChat launch profiles (SPEC 2.9) and their runtime UI state.
    vrchat_profiles: Vec<VrchatProfile>,
    selected_profile: Option<usize>,
    profile_editor: Option<VrchatArgsEditor>,
    renaming_profile: Option<usize>,
    profile_rename_buffer: String,
    // Self-update (SPEC 2.11): runtime state plus the two values
    // persisted in the config. ui_language is the language
    // setting ("auto" / "en" / "ja", empty = unset; SPEC 2.12);
    // it is kept as stored so the config snapshot writes it back,
    // while the resolved active language lives in i18n.
    update_state: UpdateState,
    update_rx: Option<std::sync::mpsc::Receiver<UpdateEvent>>,
    update_status: Option<String>,
    last_update_check_unix: u64,
    dismissed_update_version: String,
    ui_language: String,
    balloon_shown_for: Option<String>,
}

/// Self-update state (SPEC 2.11). All network work runs on
/// worker threads; their results arrive as UpdateEvents through
/// a channel and are applied in update(), like the watcher's
/// status changes.
enum UpdateState {
    Idle,
    Checking,
    Available(ReleaseInfo),
    Downloading {
        // Kept with the state: the version being downloaded, for
        // the banner text and any later step that needs it.
        #[allow(dead_code)]
        info: ReleaseInfo,
        done: u64,
        total: Option<u64>,
    },
    Launching,
}

enum UpdateEvent {
    CheckDone {
        manual: bool,
        result: Result<Option<ReleaseInfo>, String>,
    },
    Progress {
        done: u64,
        total: Option<u64>,
    },
    DownloadDone(PathBuf),
    DownloadFailed(String),
    DownloadBadInstaller,
}

/// The state after a failed installer download (SPEC 2.11): back
/// to the offer when the release info is still in hand — it is,
/// in the Downloading state — so Update now retries the download
/// directly instead of forcing a fresh check first. Any other
/// state is left as it is.
fn after_download_failure(state: UpdateState) -> UpdateState {
    match state {
        UpdateState::Downloading { info, .. } => UpdateState::Available(info),
        other => other,
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How often the automatic update check runs (SPEC 2.11).
const UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

enum PendingFolderAction {
    Rename { old: String, new: String },
    Delete(String),
    StartAll(String),
    StopAll(String),
}

enum PendingProfileAction {
    New,
    Select(usize),
    Launch(usize),
    Duplicate(usize),
    Delete(usize),
    SetDefault(usize),
    RenameStart(usize),
    RenameOk(usize),
}

impl OscRelayApp {
    pub fn new(cc: &eframe::CreationContext<'_>, runtime_handoff: Option<RuntimeHandoff>) -> Self {
        let logger = Logger::new();
        logger.set_egui_ctx(cc.egui_ctx.clone());

        let mut loaded = config::load_config();
        if let Some(warning) = &loaded.warning {
            logger.push(warning.clone());
        }

        // Profiles reference apps by id; configs written before
        // profiles existed have none, so assign them now and save
        // once at startup (the debounced save below).
        let config_needs_save = loaded.needs_save;
        let ids_assigned = loaded.config.assign_missing_ids();
        // A hand-edited config can mark several profiles default;
        // only the first may stay default (the panel launches the
        // first, so keeping the rest would mislead).
        let defaults_normalized = loaded.config.normalize_profile_defaults();
        let vrchat_settings = std::mem::take(&mut loaded.config.vrchat);
        let vrchat_profiles = std::mem::take(&mut loaded.config.vrchat_profiles);
        let detected_vrchat_exe = vrchat::detect_vrchat_exe(&vrchat_settings.exe_path_override);
        let vrchat_override_missing = {
            let trimmed = vrchat_settings.exe_path_override.trim();
            !trimmed.is_empty() && !Path::new(trimmed).is_file()
        };

        // The UI language (SPEC 2.12): an explicit "en" / "ja"
        // setting wins; with no setting stored at all, the
        // installer's recorded choice seeds the first run;
        // otherwise the choice is Auto and follows the system.
        // The stored value is kept as the setting and written
        // back unchanged — only the Settings selector changes
        // it — so the installer record is read only while no
        // setting exists.
        let ui_language = loaded.config.ui_language.clone();
        let config_value = if ui_language.is_empty() {
            None
        } else {
            Some(ui_language.as_str())
        };
        let installer_value = if config_value.is_none() {
            platform::installer_language()
        } else {
            None
        };
        i18n::init(i18n::resolve_language(
            config_value,
            installer_value.as_deref(),
            platform::os_is_japanese(),
        ));
        // Fonts go in after the logger and the locale exist, so
        // a skipped (unparsable) candidate can be logged in the
        // user's language; nothing has painted yet at this point
        // in new(), so the later set_fonts is not a visible one.
        setup_fonts(&cc.egui_ctx, &logger);
        let last_update_check_unix = loaded.config.last_update_check_unix;
        let dismissed_update_version = loaded.config.dismissed_update_version.clone();

        let auto_oscquery_fallback = loaded.config.auto_oscquery_fallback;
        let advertised_address_override = loaded.config.advertised_address_override.clone();
        let cached_advertised_ip =
            crate::oscquery::resolve_advertised(&advertised_address_override).ip;
        let auto_start_relay = loaded.config.auto_start_relay;
        let stop_apps_on_exit = loaded.config.stop_apps_on_exit;
        let start_on_login = loaded.config.start_on_login;
        let minimize_to_tray = loaded.config.minimize_to_tray;
        let folders = loaded.config.folders.clone();

        // Keep the Run registry value pointing at this exe. Done before
        // the first frame; it is a single registry read (and a write
        // only when the exe moved), and failures only log.
        platform::reconcile_start_on_login(start_on_login, &logger);

        let mut next_id = 1_u64;
        let destinations: Vec<DestinationEntry> = loaded
            .config
            .destinations
            .into_iter()
            .map(|cfg| {
                let id = next_id;
                next_id += 1;
                DestinationEntry::from_config(id, cfg)
            })
            .collect();

        let relay = RelayController::new(logger.clone(), Some(cc.egui_ctx.clone()));
        let targets: Vec<RelayTarget> = destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(DestinationEntry::to_relay_target)
            .collect();
        let synced_target_keys: Vec<(String, u16)> =
            targets.iter().map(|t| (t.host.clone(), t.port)).collect();
        relay.update_targets(targets);

        let watcher = HmdWatcher::start(
            loaded.config.watch_interval_ms,
            logger.clone(),
            Some(cc.egui_ctx.clone()),
        );
        let (
            last_hmd_connected,
            last_steamvr_running,
            last_vrchat_running,
            handoff_trigger_seed_pending,
        ) = if runtime_handoff.is_some() {
            let initial_poll_ready = watcher.wait_for_initial_poll(Duration::from_secs(2));
            let initial = watcher.status();
            (
                initial.hmd_connected,
                initial.steamvr_running,
                initial.vrchat_running,
                !initial_poll_ready,
            )
        } else {
            (false, false, false, false)
        };

        let mut app = Self {
            config_path: loaded.path,
            listen_port: loaded.config.listen_port,
            listen_port_text: loaded.config.listen_port.to_string(),
            watch_interval_ms: loaded.config.watch_interval_ms,
            destinations,
            next_id,
            relay,
            launcher: Launcher::default(),
            watcher,
            frame_hmd_status: HmdStatus::default(),
            last_hmd_connected,
            last_steamvr_running,
            logger,
            auto_oscquery_fallback,
            advertised_address_override,
            cached_advertised_ip,
            auto_start_relay,
            stop_apps_on_exit,
            start_on_login,
            minimize_to_tray,
            tray_close_default_migrated: loaded.config.tray_close_default_migrated,
            tray: None,
            tray_channel: Arc::new(TrayChannel::new()),
            allow_exit: AtomicBool::new(false),
            window_hidden: AtomicBool::new(false),
            pending_conflict: None,
            fallback_ephemeral_port: None,
            folders,
            new_folder_text: String::new(),
            renaming_folder: None,
            rename_buffer: String::new(),
            save_deadline: None,
            deleted_snapshot: None,
            launch_actions_pending: true,
            pending_launch_ids: std::collections::VecDeque::new(),
            runtime_handoff,
            handoff_trigger_seed_pending,
            handing_off_to_headless: false,
            pending_profile_start_ids: std::collections::VecDeque::new(),
            synced_target_keys,
            tray_hide_notice_logged: false,
            relay_start_mark: None,
            relay_rx_hint_done: false,
            vrchat_exe_override: vrchat_settings.exe_path_override.clone(),
            vrchat_editor: VrchatArgsEditor::from_args(vrchat_settings.args.clone()),
            detected_vrchat_exe,
            vrchat_override_missing,
            last_vrchat_running,
            trigger_scheduler: TriggerScheduler::new(),
            started_at: Instant::now(),
            vrchat_profiles,
            selected_profile: None,
            profile_editor: None,
            renaming_profile: None,
            profile_rename_buffer: String::new(),
            update_state: UpdateState::Idle,
            update_rx: None,
            update_status: None,
            last_update_check_unix,
            dismissed_update_version,
            ui_language,
            balloon_shown_for: None,
        };

        if let Some(handoff) = app.runtime_handoff.clone() {
            app.adopt_handoff_processes(&handoff);
        }

        if ids_assigned > 0 || defaults_normalized || config_needs_save {
            app.mark_config_dirty();
        }

        if app.destinations.is_empty() {
            app.logger.push(i18n::t("log.app.no_apps"));
        }

        // Seed the tray channel's foreground history with the
        // window the user was on when the process started
        // (captured in main() before this window existed; see
        // tray.rs), so the first hide into the tray already has
        // a hand-off candidate.
        #[cfg(windows)]
        crate::tray::seed_startup_foreground(&app.tray_channel);

        if app.minimize_to_tray {
            app.tray = TrayIcon::spawn(
                cc.egui_ctx.clone(),
                Arc::clone(&app.tray_channel),
                app.logger.clone(),
            );
            if app.tray.is_none() {
                app.logger.push(i18n::t("log.app.tray_icon_failed"));
            }
        }
        // Setup asks a running install to exit through a named
        // event (see instance.rs); the watcher runs in every
        // configuration, tray or no tray, so the request reaches
        // the same exit path the tray menu uses.
        crate::instance::spawn_exit_request_watcher(
            Arc::clone(&app.tray_channel),
            cc.egui_ctx.clone(),
            app.logger.clone(),
        );
        app
    }

    /// Whether a working tray icon exists right now: its thread is
    /// still running its message loop AND the shell actually holds
    /// the icon. A thread that ended took the icon with it; a
    /// thread that survived an Explorer restart whose
    /// re-registration failed kept running without one — either
    /// way, presence of the handle alone is not enough (the pure
    /// check is tray_is_available in tray.rs).
    fn tray_available(&self) -> bool {
        let alive = self.tray.as_ref().is_some_and(|tray| tray.is_alive());
        crate::tray::tray_is_available(
            alive,
            self.tray_channel.icon_registered.load(Ordering::SeqCst),
        )
    }

    /// Queues every app flagged "Start on launch", in list order. The
    /// queue drains one app per frame in update(), so a slow launch
    /// (shell association especially) cannot stall the UI for the
    /// remaining apps.
    fn queue_launch_apps(&mut self) {
        self.pending_launch_ids = start_on_launch_ids(&self.destinations).into();
    }

    /// Reattaches management to processes inherited from headless mode.
    /// Existing apps are never started again during a runtime handoff.
    fn adopt_handoff_processes(&mut self, handoff: &RuntimeHandoff) {
        let destination_ids: Vec<(String, u64)> = self
            .destinations
            .iter()
            .map(|entry| (entry.config.id.clone(), entry.id))
            .collect();
        for (id, pid, job_name) in &handoff.processes {
            let Some(runtime_id) =
                handoff::runtime_id_for_entry(id, VRCHAT_ENTRY_ID, &destination_ids)
            else {
                continue;
            };
            let (name, exe_path) = match id {
                HandoffEntryId::VrChat => {
                    let configured = self.vrchat_exe_override.trim();
                    (
                        "VRChat".to_string(),
                        if configured.is_empty() {
                            "VRChat.exe".to_string()
                        } else {
                            configured.to_string()
                        },
                    )
                }
                HandoffEntryId::Destination(config_id) => {
                    let Some(destination) = self
                        .destinations
                        .iter()
                        .find(|entry| &entry.config.id == config_id)
                    else {
                        continue;
                    };
                    (
                        destination.config.name.clone(),
                        destination.config.exe_path.clone(),
                    )
                }
            };

            if let Err(error) =
                self.launcher
                    .adopt_existing(runtime_id, *pid, name, exe_path, job_name.clone())
            {
                self.logger.push(i18n::tf(
                    "log.launcher.handoff_adopt_failed",
                    &[("pid", &pid.to_string()), ("error", &error)],
                ));
            }
        }
    }

    /// Converts this process's runtime IDs to stable config IDs for handoff.
    fn handoff_processes(&self) -> Vec<(HandoffEntryId, u32, Option<String>)> {
        let destination_ids: Vec<(u64, String)> = self
            .destinations
            .iter()
            .map(|entry| (entry.id, entry.config.id.clone()))
            .collect();
        handoff::stable_processes(
            self.launcher.running_processes(),
            VRCHAT_ENTRY_ID,
            &destination_ids,
        )
    }

    /// Starts the next queued start-on-launch app that is not already
    /// running. Each outcome is logged by the launcher. Returns true
    /// while more apps are still queued.
    fn start_next_launch_app(&mut self) -> bool {
        let Some(id) = self.pending_launch_ids.pop_front() else {
            return false;
        };
        if !self.launcher.is_running(id) {
            if let Some(entry) = self.destinations.iter().find(|d| d.id == id) {
                self.launcher
                    .start(entry.id, &entry.config, self.listen_port, &self.logger);
            }
        }
        !self.pending_launch_ids.is_empty()
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn next_available_port(&self) -> u16 {
        let mut port = 9001_u16;
        for _ in 0..1000 {
            let used =
                port == self.listen_port || self.destinations.iter().any(|d| d.config.port == port);
            if !used {
                return port;
            }
            port = port.saturating_add(1);
            if port == 0 {
                port = 9001;
            }
        }
        9001
    }

    fn sync_relay_targets(&mut self) {
        // Rebuild only when the forwarding-relevant fields changed:
        // which apps take part (Use OSC / Relay toggles) and where
        // they point (host, port). Any other edit keeps the current
        // list, including its resolved addresses.
        let keys: Vec<(String, u16)> = self
            .destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(|d| (d.config.host.clone(), d.config.port))
            .collect();
        if keys == self.synced_target_keys {
            return;
        }
        self.synced_target_keys = keys;
        let targets = self
            .destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(DestinationEntry::to_relay_target)
            .collect();
        self.relay.update_targets(targets);
    }

    /// Assembles the full config from the live state. The VRChat
    /// argument editors hold the live args, so they are read here;
    /// profile app lists are pruned to apps that still exist, so a
    /// deleted app leaves its profiles when the config is saved
    /// (the runtime lists are not mutated, so an undo in the same
    /// run still restores the reference if it is saved after).
    fn config_snapshot(&self) -> AppConfig {
        let mut profiles = self.vrchat_profiles.clone();
        if let (Some(idx), Some(editor)) = (self.selected_profile, &self.profile_editor) {
            if let Some(profile) = profiles.get_mut(idx) {
                profile.args = editor.args.clone();
            }
        }
        for profile in &mut profiles {
            profile
                .app_ids
                .retain(|id| self.destinations.iter().any(|d| &d.config.id == id));
        }
        AppConfig {
            listen_port: self.listen_port,
            watch_interval_ms: self.watch_interval_ms,
            auto_oscquery_fallback: self.auto_oscquery_fallback,
            advertised_address_override: self.advertised_address_override.clone(),
            auto_start_relay: self.auto_start_relay,
            stop_apps_on_exit: self.stop_apps_on_exit,
            start_on_login: self.start_on_login,
            minimize_to_tray: self.minimize_to_tray,
            tray_close_default_migrated: self.tray_close_default_migrated,
            last_update_check_unix: self.last_update_check_unix,
            dismissed_update_version: self.dismissed_update_version.clone(),
            ui_language: self.ui_language.clone(),
            folders: self.folders.clone(),
            destinations: self.destinations.iter().map(|d| d.config.clone()).collect(),
            vrchat: VrchatSettings {
                exe_path_override: self.vrchat_exe_override.clone(),
                args: self.vrchat_editor.args.clone(),
            },
            vrchat_profiles: profiles,
        }
    }

    fn save_current_config(&self) {
        let cfg = self.config_snapshot();
        if let Err(err) = config::save_config(&self.config_path, &cfg) {
            self.logger.push(err);
        }
    }

    /// Schedules a config save 500 ms after the last change.
    fn mark_config_dirty(&mut self) {
        self.save_deadline = Some(Instant::now() + Duration::from_millis(500));
    }

    /// Writes the config now if a save is pending.
    fn flush_config_save(&mut self) {
        if self.save_deadline.take().is_some() {
            self.save_current_config();
        }
    }

    /// Runs a folder operation through AppConfig so the GUI and the tested
    /// helpers share one implementation. On success the folder list and the
    /// destinations' folder fields are written back.
    fn apply_folder_op(&mut self, op: impl FnOnce(&mut AppConfig) -> bool) -> bool {
        let mut cfg = self.config_snapshot();
        cfg.folders = std::mem::take(&mut self.folders);
        cfg.destinations = self.destinations.iter().map(|d| d.config.clone()).collect();
        let ok = op(&mut cfg);
        if ok {
            self.folders = cfg.folders;
            for (entry, updated) in self.destinations.iter_mut().zip(cfg.destinations) {
                entry.config.folder = updated.folder;
            }
        } else {
            self.folders = cfg.folders;
        }
        ok
    }

    /// The address the GUI's warnings work from: the override text
    /// itself when it parses as IPv4 (so an edit that has not lost
    /// focus yet still shows its own value), otherwise the cached
    /// resolution. Display only; the fallback start resolves fresh
    /// and logs an invalid override once.
    fn effective_advertised_ip(&self) -> std::net::Ipv4Addr {
        display_advertised_ip(&self.advertised_address_override, self.cached_advertised_ip)
    }

    /// Re-resolves the cached advertised address. The refresh points
    /// are startup, the override field losing focus, a relay start,
    /// and a fallback start (which stores its own fresh resolution);
    /// resolving can probe the network, so it never runs per frame
    /// or per keystroke.
    fn refresh_advertised_ip(&mut self) {
        self.cached_advertised_ip =
            crate::oscquery::resolve_advertised(&self.advertised_address_override).ip;
    }

    fn destination_points_at_listen_port(
        &self,
        cfg: &DestinationConfig,
        local_ip: std::net::Ipv4Addr,
    ) -> bool {
        if !cfg.use_osc || cfg.port != self.listen_port {
            return false;
        }
        // Same local-host test the relay loop applies when it skips
        // destinations in fallback mode, so the apps named in the
        // fallback warnings are exactly the apps that will be skipped.
        points_at_local_host(&cfg.host, local_ip)
    }

    /// New entries start with Use OSC off, so a relay can be running
    /// with nothing to forward to. Say so once per start instead of
    /// leaving the user to guess why no app receives anything.
    fn log_no_relay_targets_hint(&self) {
        let has_targets = self
            .destinations
            .iter()
            .any(|d| d.config.use_osc && d.config.enabled);
        if !has_targets {
            self.logger.push(i18n::t("log.app.no_targets"));
        }
    }

    /// True when the automatic update check is due: never
    /// checked, or the last successful check is over 24 hours old.
    fn update_check_due(&self) -> bool {
        self.last_update_check_unix == 0
            || now_unix().saturating_sub(self.last_update_check_unix) >= UPDATE_CHECK_INTERVAL_SECS
    }

    /// Starts a version check on a worker thread. `manual` checks
    /// report their outcome next to the button as well as in the
    /// log. Does nothing while a check or download is in flight.
    fn start_update_check(&mut self, manual: bool, ctx: &egui::Context) {
        if !matches!(
            self.update_state,
            UpdateState::Idle | UpdateState::Available(_)
        ) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        self.update_state = UpdateState::Checking;
        if manual {
            self.update_status = Some(i18n::t("update.status_checking").to_string());
        }
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".to_string())
            .spawn(move || {
                let result = crate::update::check_latest();
                let _ = tx.send(UpdateEvent::CheckDone { manual, result });
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.update_state = UpdateState::Idle;
            self.update_rx = None;
            if manual {
                self.update_status = Some(i18n::t("update.status_failed").to_string());
            }
        }
    }

    /// Downloads the available installer on a worker thread,
    /// verifies it, and reports back; the launch itself happens
    /// in poll_update_events so it can close the window cleanly.
    fn start_update_download(&mut self, ctx: &egui::Context) {
        let UpdateState::Available(info) = &self.update_state else {
            return;
        };
        let info = info.clone();
        let (tx, rx) = std::sync::mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        self.update_state = UpdateState::Downloading {
            info: info.clone(),
            done: 0,
            total: info.installer_size,
        };
        let ctx = ctx.clone();
        let dest = std::env::temp_dir().join(&info.installer_name);
        // Kept outside the worker closure: if the thread cannot
        // even start, the offer returns with this copy (SPEC 2.11).
        let retry_info = info.clone();
        let spawned = std::thread::Builder::new()
            .name("update-download".to_string())
            .spawn(move || {
                let progress_tx = tx.clone();
                let progress_ctx = ctx.clone();
                let mut progress = move |done: u64, total: Option<u64>| {
                    let _ = progress_tx.send(UpdateEvent::Progress { done, total });
                    progress_ctx.request_repaint();
                };
                let event = match crate::update::download(&info.installer_url, &dest, &mut progress)
                {
                    Ok(_) => {
                        if crate::update::verify_installer(&dest, info.installer_size) {
                            UpdateEvent::DownloadDone(dest)
                        } else {
                            UpdateEvent::DownloadBadInstaller
                        }
                    }
                    Err(err) => UpdateEvent::DownloadFailed(err),
                };
                let _ = tx.send(event);
                ctx.request_repaint();
            });
        if let Err(err) = spawned {
            // The release info is already in hand and the failure
            // is transient, so the offer stays: Update now retries
            // the download directly (SPEC 2.11).
            self.update_state = UpdateState::Available(retry_info);
            self.update_rx = None;
            self.logger.push(i18n::tf(
                "log.update.thread_spawn_failed",
                &[("error", &err.to_string())],
            ));
            self.update_status = Some(i18n::t("update.status_failed").to_string());
        }
    }

    /// Applies worker results. Runs every frame; the channel is
    /// empty almost always, so this costs one try_recv per event.
    fn poll_update_events(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.update_rx else {
            return;
        };
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        for event in events {
            match event {
                UpdateEvent::CheckDone { manual, result } => {
                    self.update_rx = None;
                    self.update_state = UpdateState::Idle;
                    match result {
                        Ok(info) => {
                            self.last_update_check_unix = now_unix();
                            self.mark_config_dirty();
                            match info {
                                Some(info) => {
                                    self.logger.push(i18n::tf(
                                        "log.update.found",
                                        &[("version", &info.version)],
                                    ));
                                    if manual {
                                        self.update_status = Some(i18n::tf(
                                            "update.available",
                                            &[("version", &info.version)],
                                        ));
                                    }
                                    if info.version != self.dismissed_update_version {
                                        if self.balloon_shown_for.as_deref()
                                            != Some(info.version.as_str())
                                        {
                                            if let Some(tray) = &self.tray {
                                                tray.show_balloon(
                                                    i18n::t("update.balloon_title"),
                                                    &i18n::tf(
                                                        "update.balloon_text",
                                                        &[("version", &info.version)],
                                                    ),
                                                );
                                            }
                                            self.balloon_shown_for = Some(info.version.clone());
                                        }
                                        self.update_state = UpdateState::Available(info);
                                    }
                                }
                                None => {
                                    if manual {
                                        self.logger.push(i18n::tf(
                                            "log.update.up_to_date",
                                            &[("version", env!("CARGO_PKG_VERSION"))],
                                        ));
                                        self.update_status =
                                            Some(i18n::t("update.status_latest").to_string());
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            self.logger
                                .push(i18n::tf("log.update.check_failed", &[("error", &err)]));
                            if manual {
                                self.update_status =
                                    Some(i18n::t("update.status_failed").to_string());
                            }
                        }
                    }
                }
                UpdateEvent::Progress { done, total } => {
                    if let UpdateState::Downloading {
                        done: d, total: t, ..
                    } = &mut self.update_state
                    {
                        *d = done;
                        if total.is_some() {
                            *t = total;
                        }
                    }
                }
                UpdateEvent::DownloadDone(path) => {
                    self.update_rx = None;
                    match std::process::Command::new(&path).arg("/UPDATE").spawn() {
                        Ok(_) => {
                            self.update_state = UpdateState::Launching;
                            // The installer waits for this process to
                            // exit (the single-instance mutex), then
                            // installs over the current copy and
                            // relaunches it. Flush pending config
                            // changes first; on_exit runs as usual.
                            self.flush_config_save();
                            self.allow_exit.store(true, Ordering::SeqCst);
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(err) => {
                            self.update_state = UpdateState::Idle;
                            self.logger.push(i18n::tf(
                                "log.update.launch_failed",
                                &[("error", &err.to_string())],
                            ));
                        }
                    }
                }
                UpdateEvent::DownloadFailed(err) => {
                    self.update_rx = None;
                    // Back to the offer (see after_download_failure):
                    // the failure is transient and the release info
                    // is already in hand. The failed status stays
                    // next to the button so the reason remains
                    // visible behind the returning banner.
                    let state = std::mem::replace(&mut self.update_state, UpdateState::Idle);
                    self.update_state = after_download_failure(state);
                    self.logger
                        .push(i18n::tf("log.update.download_failed", &[("error", &err)]));
                    self.update_status = Some(i18n::t("update.status_failed").to_string());
                }
                UpdateEvent::DownloadBadInstaller => {
                    self.update_rx = None;
                    self.update_state = UpdateState::Idle;
                    self.logger.push(i18n::t("log.update.bad_installer"));
                }
            }
        }
    }

    fn start_relay_flow(&mut self) {
        self.refresh_advertised_ip();
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.pending_conflict = None;
                self.fallback_ephemeral_port = None;
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(i18n::t("log.app.port_held_by_other"));
                } else if self.auto_oscquery_fallback {
                    self.start_fallback_flow();
                } else {
                    self.pending_conflict = Some(conflict);
                }
            }
            StartOutcome::Failed => {
                self.logger.push(i18n::t("log.app.relay_failed"));
            }
        }
    }

    /// Relay start at app launch, used when auto_start_relay is on.
    /// Unlike a manual start it never leaves a pending conflict prompt:
    /// when the port is taken and the fallback would need confirmation,
    /// the auto-start is skipped and the relay stays stopped.
    fn start_relay_on_launch(&mut self) {
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.logger.push(i18n::t("log.app.auto_started"));
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(i18n::t("log.app.auto_skipped_self"));
                } else if self.auto_oscquery_fallback {
                    self.logger.push(i18n::t("log.app.auto_fallback"));
                    self.start_fallback_flow();
                } else {
                    self.logger.push(i18n::t("log.app.auto_skipped_confirm"));
                }
            }
            StartOutcome::Failed => {
                self.logger.push(i18n::t("log.app.auto_failed"));
            }
        }
    }

    fn start_fallback_flow(&mut self) {
        let resolved = crate::oscquery::resolve_advertised(&self.advertised_address_override);
        // The fallback start is one of the cache's refresh points:
        // store this fresh resolution so later warnings read the
        // address this run actually advertises.
        self.cached_advertised_ip = resolved.ip;
        if let Some(text) = &resolved.invalid {
            self.logger
                .push(i18n::tf("log.app.invalid_override", &[("text", text)]));
        }
        let advertised_ip = resolved.ip;
        match self
            .relay
            .start_fallback(self.listen_port, advertised_ip, resolved.is_override)
        {
            Ok(ephemeral) => {
                self.fallback_ephemeral_port = Some(ephemeral);
                self.pending_conflict = None;
                self.log_no_relay_targets_hint();
                let local_ip = advertised_ip;
                let names: Vec<String> = self
                    .destinations
                    .iter()
                    .filter(|d| self.destination_points_at_listen_port(&d.config, local_ip))
                    .map(|d| d.config.name.clone())
                    .collect();
                for name in names {
                    self.logger.push(i18n::tf(
                        "log.app.fallback_skip",
                        &[("name", &name), ("port", &self.listen_port.to_string())],
                    ));
                }
            }
            Err(msg) => {
                self.logger.push(msg);
            }
        }
    }

    /// "Add App" button: on Windows, pick a file in the native dialog and
    /// register it (canceling adds nothing); elsewhere, add a blank entry
    /// as before.
    fn add_app_from_dialog(&mut self) {
        if let Some(path) = pick_file_dialog() {
            let cfg = destination_from_file(&path, self.next_available_port());
            self.add_destination(cfg);
            return;
        }
        #[cfg(not(windows))]
        self.add_destination(DestinationConfig {
            port: self.next_available_port(),
            ..Default::default()
        });
    }

    fn add_destination(&mut self, mut cfg: DestinationConfig) {
        if cfg.port == 0 {
            cfg.port = self.next_available_port();
        }
        if cfg.id.trim().is_empty() {
            let mut existing: Vec<DestinationConfig> =
                self.destinations.iter().map(|d| d.config.clone()).collect();
            // The undo snapshot keeps its id; do not hand that id to
            // a new app, or a later undo would restore a duplicate.
            if let Some((snapshot, _)) = &self.deleted_snapshot {
                existing.push(snapshot.clone());
            }
            cfg.id = config::fresh_destination_id(&existing);
        }
        let id = self.alloc_id();
        self.destinations
            .push(DestinationEntry::from_config(id, cfg));
        self.sync_relay_targets();
        self.mark_config_dirty();
    }

    /// Re-runs the VRChat launch-target detection and refreshes the
    /// cached override-missing flag with it. Called at startup, when
    /// the override is edited, and at each launch — never per frame.
    fn refresh_vrchat_detection(&mut self) {
        self.detected_vrchat_exe = vrchat::detect_vrchat_exe(&self.vrchat_exe_override);
        let trimmed = self.vrchat_exe_override.trim();
        self.vrchat_override_missing = !trimmed.is_empty() && !Path::new(trimmed).is_file();
    }

    /// Launches VRChat with one argument setup. When VRChat is
    /// already running (whoever started it), the launch is skipped:
    /// options cannot be applied to a running instance. A tracked
    /// launch uses the detected exe; when no exe was found, the
    /// steam:// protocol is used and the launch is not tracked.
    fn launch_vrchat_with(&mut self, args: &VrchatArgs, context: &str) {
        if self.watcher.status().vrchat_running {
            self.logger.push(i18n::tf(
                "log.app.vrchat_already_running",
                &[("context", context)],
            ));
            return;
        }
        let arg_vec = vrchat::build_vrchat_args(args);
        // Redetect in case VRChat was installed or moved since the
        // last detection.
        self.refresh_vrchat_detection();
        match &self.detected_vrchat_exe {
            Some(exe) => {
                let exe_str = exe.to_string_lossy().to_string();
                self.launcher
                    .start_vrchat(VRCHAT_ENTRY_ID, &exe_str, &arg_vec, &self.logger);
            }
            None => {
                let url = vrchat::steam_launch_url(&arg_vec);
                match vrchat::open_steam_url(&url) {
                    Ok(()) => self.logger.push(i18n::tf(
                        "log.app.vrchat_steam_launch",
                        &[("context", context)],
                    )),
                    Err(err) => self.logger.push(i18n::tf(
                        "log.app.vrchat_launch_failed",
                        &[("context", context), ("error", &err)],
                    )),
                }
            }
        }
    }

    /// Launches one preset: queues its apps (skipping ones already
    /// running), then launches VRChat with the preset's arguments.
    /// The launch is logged under the preset's name, and start-set
    /// ids that no longer name an app are logged as skipped.
    /// The apps start one per frame through the same queue as the
    /// start-on-launch apps, so a preset with several
    /// shell-association apps cannot stall the UI; VRChat launches
    /// right away, in parallel with the queued starts.
    fn launch_profile(&mut self, idx: usize) {
        let Some(profile) = self.vrchat_profiles.get(idx).cloned() else {
            return;
        };
        // The editor holds the selected profile's live args.
        let args = if self.selected_profile == Some(idx) {
            self.profile_editor
                .as_ref()
                .map(|editor| editor.args.clone())
                .unwrap_or_else(|| profile.args.clone())
        } else {
            profile.args.clone()
        };
        let context = i18n::tf("ctx.preset", &[("name", &profile.name)]);
        self.logger.push(i18n::tf(
            "log.app.preset_launching",
            &[("context", &context)],
        ));
        // Start-set ids that no longer name an app are logged, not
        // dropped silently: they can linger between an app's removal
        // and the next save, or come from a hand-edited config.
        let existing_ids: Vec<String> = self
            .destinations
            .iter()
            .map(|d| d.config.id.clone())
            .collect();
        let missing = missing_preset_app_ids(&profile.app_ids, &existing_ids);
        if !missing.is_empty() {
            // When a missing id is the app the undo snapshot holds,
            // name it: the id alone cannot be traced back to an app
            // that is no longer on screen.
            let deleted = self
                .deleted_snapshot
                .as_ref()
                .map(|(cfg, _)| (cfg.id.as_str(), cfg.name.as_str()));
            self.logger.push(i18n::tf(
                "log.app.preset_missing",
                &[
                    ("context", &context),
                    ("count", &missing.len().to_string()),
                    ("ids", &format_missing_preset_ids(&missing, deleted)),
                ],
            ));
        }
        for app_id in &profile.app_ids {
            if let Some(entry) = self.destinations.iter().find(|d| &d.config.id == app_id) {
                self.pending_profile_start_ids
                    .push_back((entry.config.id.clone(), context.clone()));
            }
        }
        if self.watcher.status().vrchat_running {
            self.logger.push(i18n::tf(
                "log.app.preset_apps_starting",
                &[("context", &context)],
            ));
            return;
        }
        self.launch_vrchat_with(&args, &context);
    }

    /// Starts the next queued preset app that is not already
    /// running. Returns true while more apps are still queued.
    fn start_next_profile_app(&mut self) -> bool {
        let Some((app_id, context)) = self.pending_profile_start_ids.pop_front() else {
            return false;
        };
        // Look up by config id, not the queued runtime id: an app
        // deleted and restored through undo before its frame comes
        // back with a new runtime id and must still start.
        let current_id = self
            .destinations
            .iter()
            .find(|d| d.config.id == app_id)
            .map(|d| d.id);
        if let Some(entry_id) = current_id {
            // A preset launch is a manual start: it cancels what
            // the app's triggers were waiting to do (SPEC 2.4).
            self.trigger_scheduler.cancel_app(entry_id);
            self.apply_trigger_action(entry_id, TriggerAction::Start, Some(&context));
        } else {
            // The app was removed after the preset launch queued it
            // (the queue drains one app per frame). Say so instead of
            // letting the start vanish silently; when the undo
            // snapshot holds that app, name it as well. The rendering
            // is shared with the missing start-set log through
            // format_preset_app_id.
            let deleted = self
                .deleted_snapshot
                .as_ref()
                .map(|(cfg, _)| (cfg.id.as_str(), cfg.name.as_str()));
            let hint = format_preset_app_id(&app_id, deleted);
            self.logger.push(i18n::tf(
                "log.app.preset_removed_before_start",
                &[("context", &context), ("id", &hint)],
            ));
        }
        !self.pending_profile_start_ids.is_empty()
    }

    fn apply_profile_action(&mut self, action: PendingProfileAction) {
        match action {
            PendingProfileAction::New => {
                let name = i18n::tf(
                    "preset.default_name",
                    &[("n", &(self.vrchat_profiles.len() + 1).to_string())],
                );
                self.vrchat_profiles.push(VrchatProfile {
                    name,
                    args: self.vrchat_editor.args.clone(),
                    app_ids: Vec::new(),
                    is_default: false,
                });
                let idx = self.vrchat_profiles.len() - 1;
                self.select_profile(Some(idx));
                self.mark_config_dirty();
            }
            PendingProfileAction::Select(idx) => {
                // The name is a toggle: pressing the selected
                // preset's name again deselects it and closes its
                // editor; pressing another name switches to it.
                if self.selected_profile == Some(idx) {
                    self.select_profile(None);
                } else {
                    self.select_profile(Some(idx));
                }
            }
            PendingProfileAction::Launch(idx) => {
                self.launch_profile(idx);
            }
            PendingProfileAction::Duplicate(idx) => {
                if let Some(mut copy) = self.vrchat_profiles.get(idx).cloned() {
                    // The editor holds the selected profile's live args.
                    if self.selected_profile == Some(idx) {
                        if let Some(editor) = &self.profile_editor {
                            copy.args = editor.args.clone();
                        }
                    }
                    copy.name = i18n::tf("preset.copy_suffix", &[("name", &copy.name)]);
                    copy.is_default = false;
                    self.vrchat_profiles.push(copy);
                    let new_idx = self.vrchat_profiles.len() - 1;
                    self.select_profile(Some(new_idx));
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::Delete(idx) => {
                if idx < self.vrchat_profiles.len() {
                    // Sync the editor into the selected profile while
                    // the indexes are still valid, then remove and
                    // rebuild the selection without another write-back
                    // (indexes shift in the removal).
                    if let (Some(sel), Some(editor)) = (self.selected_profile, &self.profile_editor)
                    {
                        if let Some(profile) = self.vrchat_profiles.get_mut(sel) {
                            profile.args = editor.args.clone();
                        }
                    }
                    let removed = self.vrchat_profiles.remove(idx);
                    self.logger.push(i18n::tf(
                        "log.app.preset_deleted",
                        &[("name", &removed.name)],
                    ));
                    self.selected_profile = index_after_removal(self.selected_profile, idx);
                    // The rename target shifts with the list too:
                    // without this, deleting an earlier preset while
                    // renaming a later one renames the wrong preset.
                    self.renaming_profile = index_after_removal(self.renaming_profile, idx);
                    self.profile_editor = self
                        .selected_profile
                        .and_then(|i| self.vrchat_profiles.get(i))
                        .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::SetDefault(idx) => {
                for (i, profile) in self.vrchat_profiles.iter_mut().enumerate() {
                    profile.is_default = i == idx;
                }
                self.mark_config_dirty();
            }
            PendingProfileAction::RenameStart(idx) => {
                if let Some(profile) = self.vrchat_profiles.get(idx) {
                    self.profile_rename_buffer = profile.name.clone();
                    self.renaming_profile = Some(idx);
                }
            }
            PendingProfileAction::RenameOk(idx) => {
                let new_name = self.profile_rename_buffer.trim().to_string();
                if new_name.is_empty() {
                    // Stay in edit mode so the name can be fixed,
                    // like folder rename.
                    self.logger
                        .push(i18n::t("log.app.preset_rename_empty").to_string());
                } else if let Some(profile) = self.vrchat_profiles.get_mut(idx) {
                    profile.name = new_name;
                    self.renaming_profile = None;
                    self.mark_config_dirty();
                }
            }
        }
    }

    /// Selects a profile and rebuilds its argument editor from the
    /// stored args. Any unsaved editor state of the previous
    /// selection is already in the config snapshot path, so callers
    /// sync before switching (the editor writes back on change).
    fn select_profile(&mut self, idx: Option<usize>) {
        // Write the outgoing editor's args back before switching.
        if let (Some(old), Some(editor)) = (self.selected_profile, &self.profile_editor) {
            if let Some(profile) = self.vrchat_profiles.get_mut(old) {
                profile.args = editor.args.clone();
            }
        }
        self.selected_profile = idx;
        self.profile_editor = idx
            .and_then(|i| self.vrchat_profiles.get(i))
            .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
    }

    fn handle_dropped_files(&mut self, dropped_files: Vec<egui::DroppedFile>) {
        let mut changed = false;

        for file in dropped_files {
            let Some(path) = file.path else {
                continue;
            };
            let path_str = path.to_string_lossy().to_string();
            let stem = app_name_from_path(&path);

            // Through add_destination, not a direct push: it is the
            // one place that hands a fresh config id to an app that
            // has none. destination_from_file leaves the id empty,
            // and entries pushed with it kept the empty id — every
            // dropped app then shared one id, so the preset editor's
            // per-app checkboxes (keyed on the config id) all
            // toggled together.
            let cfg = destination_from_file(&path, self.next_available_port());
            self.add_destination(cfg);
            self.logger.push(i18n::tf(
                "log.app.added_app",
                &[("name", &stem), ("path", &path_str)],
            ));
            changed = true;
        }

        if changed {
            self.sync_relay_targets();
            self.mark_config_dirty();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_destination_entries(
        &mut self,
        ui: &mut egui::Ui,
        idxs: &[usize],
        config_dirty: &mut bool,
        start_idx: &mut Option<usize>,
        stop_idx: &mut Option<usize>,
        remove_idx: &mut Option<usize>,
        move_up_idx: &mut Option<usize>,
        move_down_idx: &mut Option<usize>,
        test_idx: &mut Option<usize>,
        row_rects: &mut Vec<(u64, egui::Rect)>,
    ) {
        for &idx in idxs {
            let entry_id = self.destinations[idx].id;
            let is_proc_running = self.launcher.is_running(entry_id);
            // Reorder acts on the whole list, not the visible section.
            let can_move_up = idx > 0;
            let can_move_down = idx + 1 < self.destinations.len();
            let entry = &mut self.destinations[idx];
            let actions = show_destination(
                ui,
                entry,
                &self.folders,
                is_proc_running,
                can_move_up,
                can_move_down,
            );
            row_rects.push((entry_id, actions.rect));
            if actions.changed {
                *config_dirty = true;
            }
            if actions.automation_applied {
                // Applying replaced the app's automation settings:
                // waiting actions built from the old values are
                // dropped, and its condition rules re-baseline on
                // the states at apply time (SPEC 2.4).
                self.trigger_scheduler.cancel_app(entry_id);
                self.trigger_scheduler.forget_app_rule_states(entry_id);
            }
            if actions.start {
                *start_idx = Some(idx);
            }
            if actions.stop {
                *stop_idx = Some(idx);
            }
            if actions.remove {
                *remove_idx = Some(idx);
            }
            if actions.move_up {
                *move_up_idx = Some(idx);
            }
            if actions.move_down {
                *move_down_idx = Some(idx);
            }
            if actions.test_packet {
                *test_idx = Some(idx);
            }
            ui.add_space(4.0);
        }
    }

    /// Applies a Start/Stop to one app. `context` names the event
    /// behind an automatic (trigger) action; when it is set, a skipped
    /// action is logged with its reason, so a trigger that did nothing
    /// is visible instead of silent. Manual actions pass None: the
    /// user clicked the button and sees the result directly.
    fn apply_trigger_action(
        &mut self,
        entry_id: u64,
        action: TriggerAction,
        context: Option<&str>,
    ) {
        // A manual action (no event behind it) supersedes whatever
        // the app's triggers were still waiting to do (SPEC 2.4).
        if context.is_none() {
            self.trigger_scheduler.cancel_app(entry_id);
        }
        let Some(entry) = self.destinations.iter().find(|d| d.id == entry_id) else {
            return;
        };
        match action {
            TriggerAction::None => {}
            TriggerAction::Start => {
                if !self.launcher.is_running(entry.id) {
                    self.launcher
                        .start(entry.id, &entry.config, self.listen_port, &self.logger);
                } else if let Some(context) = context {
                    self.logger.push(i18n::tf(
                        "log.app.start_skipped",
                        &[("name", &entry.config.name), ("context", context)],
                    ));
                }
            }
            TriggerAction::Stop => {
                if self.launcher.is_running(entry.id) {
                    self.launcher
                        .stop(entry.id, &entry.config.name, &self.logger);
                } else if let Some(context) = context {
                    // "Not running" alone reads as if the app were
                    // closed; it may well be running, just not started
                    // by this launcher (which is why it is not stopped).
                    self.logger.push(i18n::tf(
                        "log.app.stop_skipped",
                        &[("name", &entry.config.name), ("context", context)],
                    ));
                }
            }
        }
    }

    fn handle_trigger_transition(
        &mut self,
        source: TriggerSource,
        was_active: bool,
        is_active: bool,
        rise_label: &str,
        fall_label: &str,
        on_rise: impl Fn(&DestinationConfig) -> (TriggerAction, u32),
        on_fall: impl Fn(&DestinationConfig) -> (TriggerAction, u32),
    ) {
        let (setting_of, label): (&dyn Fn(&DestinationConfig) -> (TriggerAction, u32), &str) =
            if !was_active && is_active {
                (&on_rise, rise_label)
            } else if was_active && !is_active {
                (&on_fall, fall_label)
            } else {
                return;
            };
        let settings: Vec<(u64, TriggerAction, u32)> = self
            .destinations
            .iter()
            .map(|d| {
                let (action, delay_secs) = setting_of(&d.config);
                (d.id, action, delay_secs)
            })
            .collect();
        let outcome =
            self.trigger_scheduler
                .on_transition(source, label, settings, self.trigger_now());
        for item in &outcome.scheduled {
            if let Some(entry) = self.destinations.iter().find(|d| d.id == item.entry_id) {
                // The configured delay itself, not a remainder
                // recomputed against a second clock reading: the
                // recompute truncated (a 30-second delay logged
                // as 29). The deadline was always right; only the
                // log line was off.
                let seconds = item.delay_secs.to_string();
                self.logger.push(i18n::tf(
                    "log.app.trigger_delayed",
                    &[
                        ("name", &entry.config.name),
                        ("context", label),
                        ("action", item.action.label()),
                        ("seconds", &seconds),
                    ],
                ));
            }
        }
        for item in outcome.due {
            self.apply_trigger_action(item.entry_id, item.action, Some(&item.context));
        }
    }

    /// Evaluates every app's condition rules against the current
    /// source states (SPEC 2.4). Runs on every frame: the scheduler
    /// owns the edge detection, so a rule fires on the frame its
    /// combination starts holding, and the full rule set is passed
    /// each time so deleted rules and apps reconcile. Scheduled
    /// rules are logged like scheduled event actions, under the
    /// Conditions label.
    fn evaluate_condition_rules(&mut self, status: HmdStatus) {
        let states = SourceStates {
            hmd: status.hmd_connected,
            steamvr: status.steamvr_running,
            vrchat: status.vrchat_running,
        };
        // The translation table is process-lifetime storage; borrow
        // this label instead of allocating a new String every frame.
        let context = i18n::t("row.conditions");
        let rules = self
            .destinations
            .iter()
            .flat_map(|d| d.config.conditions.iter().map(move |r| (d.id, r)));
        // An empty set is fine to pass: it reconciles the state of
        // rules and apps that were deleted since the last frame.
        let outcome =
            self.trigger_scheduler
                .evaluate_conditions(rules, states, context, self.trigger_now());
        for item in &outcome.scheduled {
            if let Some(entry) = self.destinations.iter().find(|d| d.id == item.entry_id) {
                let seconds = item.delay_secs.to_string();
                self.logger.push(i18n::tf(
                    "log.app.trigger_delayed",
                    &[
                        ("name", &entry.config.name),
                        ("context", context),
                        ("action", item.action.label()),
                        ("seconds", &seconds),
                    ],
                ));
            }
        }
        for item in outcome.due {
            self.apply_trigger_action(item.entry_id, item.action, Some(&item.context));
        }
    }

    /// The scheduler's clock: time since this app started, passed
    /// into the pure scheduling functions.
    fn trigger_now(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// Fires the delayed trigger actions whose deadline has
    /// arrived, through the same path as immediate ones, and
    /// schedules a frame for the next deadline. This runs in
    /// logic(): since eframe 0.34, a logic pass also runs while
    /// the window is hidden in the tray whenever a repaint was
    /// requested (throttled to a 100 ms floor), and the repaint
    /// armed below for the next deadline is such a request, so a
    /// due action fires while hidden too, at most the throttle
    /// interval late.
    fn fire_due_triggers(&mut self, ctx: &egui::Context) {
        let now = self.trigger_now();
        for item in self.trigger_scheduler.take_due(now) {
            self.apply_trigger_action(item.entry_id, item.action, Some(&item.context));
        }
        for item in self.trigger_scheduler.take_due_rules(now) {
            self.apply_trigger_action(item.entry_id, item.action, Some(&item.context));
        }
        if let Some(delay) = self.trigger_scheduler.next_delay(now) {
            ctx.request_repaint_after(delay);
        }
    }

    fn show_top_panel(&mut self, ui: &mut egui::Ui, hmd_status: HmdStatus) {
        let is_relay_running = self.relay.is_running();
        let relay_mode = self.relay.mode();
        let discovery_stage = self.relay.discovery_stage();

        egui::Panel::top("top_controls").show_inside(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(i18n::t("top.listen_port"));
                let port_resp = ui.add_enabled(
                    !is_relay_running,
                    egui::TextEdit::singleline(&mut self.listen_port_text).desired_width(64.0),
                );
                let port_resp = port_resp.on_hover_text(i18n::t("top.listen_port_hover"));
                if port_resp.changed() {
                    if let Ok(p) = self.listen_port_text.trim().parse::<u16>() {
                        if p > 0 {
                            self.listen_port = p;
                            self.mark_config_dirty();
                        }
                    }
                }
                if port_resp.lost_focus() {
                    self.listen_port_text = self.listen_port.to_string();
                    if let Some(hint) = config::stale_listen_port_hint(self.listen_port) {
                        self.logger.push(hint);
                    }
                }

                if is_relay_running {
                    if ui.button(i18n::t("top.stop_relay")).clicked() {
                        self.relay.stop();
                        self.fallback_ephemeral_port = None;
                    }
                    if relay_mode == Some(RelayMode::OscQueryFallback) {
                        let ephemeral = self
                            .fallback_ephemeral_port
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "?".to_string());
                        ui.colored_label(
                            egui::Color32::from_rgb(80, 200, 120),
                            i18n::tf("top.running_fallback", &[("port", &ephemeral)]),
                        );
                        if let Some(stage) = discovery_stage {
                            ui.label(stage.to_string());
                        }
                        if ui.button(i18n::t("top.retry_fixed_port")).clicked() {
                            self.relay.stop();
                            self.fallback_ephemeral_port = None;
                            self.start_relay_flow();
                        }
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(80, 200, 120),
                            i18n::t("common.running"),
                        );
                    }
                } else {
                    if ui.button(i18n::t("top.start_relay")).clicked() {
                        self.start_relay_flow();
                    }
                    ui.colored_label(egui::Color32::GRAY, i18n::t("common.stopped"));
                }

                ui.separator();
                ui.label(i18n::tf(
                    "top.rx",
                    &[("count", &self.relay.stats().rx().to_string())],
                ));
                ui.label(i18n::tf(
                    "top.tx",
                    &[("count", &self.relay.stats().tx().to_string())],
                ));

                ui.separator();
                ui.label(i18n::t("top.hmd"));
                if hmd_status.hmd_connected {
                    let text = match hmd_status.method {
                        Some(method) => {
                            i18n::tf("top.connected_method", &[("method", &method.to_string())])
                        }
                        None => i18n::t("common.connected").to_string(),
                    };
                    ui.colored_label(egui::Color32::from_rgb(80, 200, 120), text);
                } else {
                    ui.colored_label(egui::Color32::GRAY, i18n::t("common.not_connected"));
                }

                ui.separator();
                ui.label("SteamVR");
                if hmd_status.steamvr_running {
                    ui.colored_label(
                        egui::Color32::from_rgb(80, 200, 120),
                        i18n::t("common.running"),
                    );
                } else {
                    ui.colored_label(egui::Color32::GRAY, i18n::t("common.not_running"));
                }

                ui.separator();
                ui.label("VRChat");
                if hmd_status.vrchat_running {
                    ui.colored_label(
                        egui::Color32::from_rgb(80, 200, 120),
                        i18n::t("common.running"),
                    );
                } else {
                    ui.colored_label(egui::Color32::GRAY, i18n::t("common.not_running"));
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.auto_start_relay,
                        i18n::t("settings.auto_start_relay"),
                    )
                    .on_hover_text(i18n::t("settings.auto_start_relay_hover"))
                    .changed()
                {
                    self.mark_config_dirty();
                }
            });

            // The UI language (SPEC 2.12): Auto follows the
            // system, the other two fix the language. The change
            // applies immediately and is persisted as the
            // setting itself ("auto" / "en" / "ja"). The two
            // fixed options are language names in their own
            // script, not localized text, so the selector stays
            // readable in either UI language.
            ui.horizontal(|ui| {
                ui.label(i18n::t("settings.language"));
                let current = match self.ui_language.as_str() {
                    "en" => "en",
                    "ja" => "ja",
                    _ => "auto",
                };
                let mut selected = current;
                egui::ComboBox::from_id_salt("ui_language_selector")
                    .selected_text(match current {
                        "en" => "English",
                        "ja" => "日本語",
                        _ => i18n::t("settings.language_auto"),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut selected,
                            "auto",
                            i18n::t("settings.language_auto"),
                        );
                        ui.selectable_value(&mut selected, "en", "English");
                        ui.selectable_value(&mut selected, "ja", "日本語");
                    });
                if selected != current {
                    self.ui_language = selected.to_string();
                    let resolved =
                        i18n::resolve_language(Some(selected), None, platform::os_is_japanese());
                    i18n::set_language(resolved);
                    self.mark_config_dirty();
                }
            });

            egui::CollapsingHeader::new(i18n::t("settings.advanced"))
                .id_salt("advanced_settings")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(
                                &mut self.auto_oscquery_fallback,
                                i18n::t("settings.auto_fallback"),
                            )
                            .on_hover_text(i18n::t("settings.auto_fallback_hover"))
                            .changed()
                        {
                            self.mark_config_dirty();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(i18n::t("settings.advertised_override"));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.advertised_address_override)
                                .desired_width(120.0)
                                .hint_text(i18n::t("settings.advertised_override_hint")),
                        );
                        let resp =
                            resp.on_hover_text(i18n::t("settings.advertised_override_hover"));
                        if resp.changed() {
                            self.mark_config_dirty();
                        }
                        if resp.lost_focus() {
                            self.refresh_advertised_ip();
                        }
                    });
                });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.stop_apps_on_exit,
                        i18n::t("settings.stop_on_exit"),
                    )
                    .on_hover_text(i18n::t("settings.stop_on_exit_hover"))
                    .changed()
                {
                    self.mark_config_dirty();
                }
                #[cfg(windows)]
                {
                    ui.separator();
                    let login_resp = ui
                        .checkbox(&mut self.start_on_login, i18n::t("settings.start_on_login"))
                        .on_hover_text(i18n::t("settings.start_on_login_hover"));
                    if login_resp.changed() {
                        match platform::set_start_on_login(self.start_on_login) {
                            Ok(()) => {
                                self.logger.push(if self.start_on_login {
                                    i18n::t("log.app.login_registered")
                                } else {
                                    i18n::t("log.app.login_removed")
                                });
                                self.mark_config_dirty();
                            }
                            Err(err) => {
                                // The registry does not match the checkbox;
                                // put the flag back so the UI stays true.
                                self.start_on_login = !self.start_on_login;
                                self.logger
                                    .push(i18n::tf("log.app.login_failed", &[("error", &err)]));
                            }
                        }
                    }
                    ui.separator();
                    let tray_resp = ui
                        .checkbox(
                            &mut self.minimize_to_tray,
                            i18n::t("settings.minimize_to_tray"),
                        )
                        .on_hover_text(i18n::t("settings.minimize_to_tray_hover"));
                    if tray_resp.changed() {
                        self.mark_config_dirty();
                        if self.minimize_to_tray {
                            if self.tray.is_none() {
                                self.tray = TrayIcon::spawn(
                                    ui.ctx().clone(),
                                    Arc::clone(&self.tray_channel),
                                    self.logger.clone(),
                                );
                                if self.tray.is_none() {
                                    self.logger.push(i18n::t("log.app.tray_create_failed"));
                                }
                            }
                        } else if let Some(tray) = self.tray.take() {
                            tray.shutdown();
                        }
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(i18n::tf(
                        "settings.config_path",
                        &[("path", &self.config_path.display().to_string())],
                    ))
                    .weak()
                    .small(),
                );
                #[cfg(windows)]
                if ui
                    .button(i18n::t("settings.open_folder"))
                    .on_hover_text(i18n::t("settings.open_folder_hover"))
                    .clicked()
                {
                    if let Err(err) = platform::open_folder_of(&self.config_path) {
                        self.logger.push(err);
                    }
                }
            });

            // Version and the manual update check (SPEC 2.11).
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(i18n::tf(
                        "settings.version",
                        &[("version", env!("CARGO_PKG_VERSION"))],
                    ))
                    .weak()
                    .small(),
                );
                let checking = matches!(
                    self.update_state,
                    UpdateState::Checking
                        | UpdateState::Downloading { .. }
                        | UpdateState::Launching
                );
                if ui
                    .add_enabled(!checking, egui::Button::new(i18n::t("update.check_button")))
                    .on_hover_text(i18n::t("update.check_hover"))
                    .clicked()
                {
                    self.start_update_check(true, ui.ctx());
                }
                if let Some(status) = &self.update_status {
                    ui.label(egui::RichText::new(status.clone()).weak().small());
                }
                ui.separator();
                // The permanent escape hatch: an app that can hide
                // into the tray must always be quittable from its
                // own window, even if the tray icon is unusable. It
                // sets the same exit flag the tray menu sets; the
                // poll at the top of update() turns it into a real
                // exit on the next frame.
                if ui.button(i18n::t("settings.quit")).clicked() {
                    self.tray_channel
                        .exit_requested
                        .store(true, Ordering::SeqCst);
                    ui.ctx().request_repaint();
                }
            });

            // The update banner (SPEC 2.11): an available update,
            // a download in progress, or the installer hand-off.
            // Snapshotted first: the buttons mutate the state.
            enum UpdateBanner {
                None,
                Available(String),
                Downloading(u64, Option<u64>),
                Launching,
            }
            let banner = match &self.update_state {
                UpdateState::Available(info) if info.version != self.dismissed_update_version => {
                    UpdateBanner::Available(info.version.clone())
                }
                UpdateState::Downloading { done, total, .. } => {
                    UpdateBanner::Downloading(*done, *total)
                }
                UpdateState::Launching => UpdateBanner::Launching,
                _ => UpdateBanner::None,
            };
            match banner {
                UpdateBanner::Available(version) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(80, 200, 120),
                            i18n::tf("update.available", &[("version", &version)]),
                        );
                        if ui.button(i18n::t("update.now")).clicked() {
                            self.start_update_download(ui.ctx());
                        }
                        if ui.button(i18n::t("update.later")).clicked() {
                            self.dismissed_update_version = version.clone();
                            self.update_state = UpdateState::Idle;
                            self.mark_config_dirty();
                        }
                    });
                }
                UpdateBanner::Downloading(done, total) => {
                    let text = match total {
                        Some(total) => i18n::tf(
                            "update.downloading",
                            &[("done", &done.to_string()), ("total", &total.to_string())],
                        ),
                        None => {
                            i18n::tf("update.downloading_unknown", &[("done", &done.to_string())])
                        }
                    };
                    ui.label(text);
                }
                UpdateBanner::Launching => {
                    ui.label(i18n::t("update.launching_installer"));
                }
                UpdateBanner::None => {}
            }

            if let Some(conflict) = self.pending_conflict.clone() {
                ui.horizontal_wrapped(|ui| {
                    let owner_text = match &conflict.owner {
                        Some(owner) => {
                            format!("{} (PID {})", owner.process_name, owner.pid)
                        }
                        None => i18n::t("conflict.owner_none").to_string(),
                    };
                    let mut text = i18n::tf(
                        "conflict.text",
                        &[("port", &conflict.port.to_string()), ("owner", &owner_text)],
                    );
                    let local_ip = self.effective_advertised_ip();
                    let has_port_destination = self
                        .destinations
                        .iter()
                        .any(|d| self.destination_points_at_listen_port(&d.config, local_ip));
                    if has_port_destination {
                        text.push_str(&i18n::tf(
                            "conflict.note_skipped",
                            &[("port", &conflict.port.to_string())],
                        ));
                    }
                    ui.colored_label(egui::Color32::from_rgb(230, 200, 90), text);
                    if ui.button(i18n::t("conflict.use_fallback")).clicked() {
                        self.start_fallback_flow();
                    }
                    if ui.button(i18n::t("conflict.dismiss")).clicked() {
                        self.pending_conflict = None;
                    }
                });
            }
            ui.add_space(4.0);
        });
    }

    fn show_log_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("log_panel")
            .resizable(true)
            .default_size(160.0)
            .min_size(80.0)
            .show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong(i18n::t("log.title"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(i18n::t("log.clear")).clicked() {
                            self.logger.clear();
                        }
                        if ui
                            .button(i18n::t("log.copy"))
                            .on_hover_text(i18n::t("log.copy_hover"))
                            .clicked()
                        {
                            ui.ctx().copy_text(self.logger.text());
                        }
                    });
                });
                ui.separator();

                // Only the visible rows are built (and only their
                // lines cloned), instead of laying out the full
                // 500-line buffer every frame.
                let logger = self.logger.clone();
                let row_count = logger.line_count();
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                ui.push_id("log_scroll", |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show_rows(ui, row_height, row_count, |ui, row_range| {
                            for line in logger.lines_in_range(row_range) {
                                ui.monospace(line);
                            }
                        });
                });
            });
    }

    /// The VRChat section at the top of the central panel: status,
    /// launch buttons, the exe path, the custom launch options, and
    /// the launch profiles. Button presses are deferred through the
    /// pending flags and actions, like the rest of the panel.
    #[allow(clippy::too_many_arguments)]
    fn show_vrchat_panel(
        &mut self,
        ui: &mut egui::Ui,
        hmd_status: HmdStatus,
        config_dirty: &mut bool,
        profile_actions: &mut Vec<PendingProfileAction>,
        launch_manual: &mut bool,
        stop_vrchat: &mut bool,
        launch_default_profile: &mut bool,
    ) {
        let tracked = self.launcher.is_running(VRCHAT_ENTRY_ID);
        ui.horizontal(|ui| {
            ui.strong("VRChat");
            if hmd_status.vrchat_running {
                ui.colored_label(
                    egui::Color32::from_rgb(80, 200, 120),
                    i18n::t("common.running"),
                );
                if !tracked {
                    ui.label(egui::RichText::new(i18n::t("vrchat.not_tracked")).weak());
                }
            } else {
                ui.colored_label(egui::Color32::GRAY, i18n::t("common.not_running"));
            }
            if ui
                .button(i18n::t("vrchat.launch"))
                .on_hover_text(i18n::t("vrchat.launch_hover"))
                .clicked()
            {
                *launch_manual = true;
            }
            if ui
                .add_enabled(tracked, egui::Button::new(i18n::t("vrchat.stop")))
                .on_hover_text(i18n::t("vrchat.stop_hover"))
                .clicked()
            {
                *stop_vrchat = true;
            }
            if self.vrchat_profiles.iter().any(|p| p.is_default) {
                if ui
                    .button(i18n::t("vrchat.launch_default"))
                    .on_hover_text(i18n::t("vrchat.launch_default_hover"))
                    .clicked()
                {
                    *launch_default_profile = true;
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label(i18n::t("vrchat.launcher_label"));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.vrchat_exe_override)
                    .desired_width(430.0)
                    .hint_text(i18n::t("vrchat.launcher_hint")),
            );
            let resp = resp.on_hover_text(i18n::t("vrchat.launcher_hover"));
            if resp.changed() {
                *config_dirty = true;
            }
            if resp.lost_focus() {
                self.refresh_vrchat_detection();
            }
            if ui.button(i18n::t("common.browse")).clicked() {
                if let Some(path) = pick_file_dialog() {
                    self.vrchat_exe_override = path.to_string_lossy().to_string();
                    self.refresh_vrchat_detection();
                    *config_dirty = true;
                }
            }
        });
        let override_missing = self.vrchat_override_missing;
        match &self.detected_vrchat_exe {
            Some(exe) => {
                let mut text = i18n::tf(
                    "vrchat.target_detected",
                    &[("path", &exe.display().to_string())],
                );
                if override_missing {
                    text.push_str(i18n::t("vrchat.target_missing_suffix"));
                }
                ui.label(egui::RichText::new(text).weak().small());
            }
            None => {
                let mut text = i18n::t("vrchat.target_steam").to_string();
                if override_missing {
                    text.push_str(i18n::t("vrchat.target_steam_missing_suffix"));
                }
                ui.label(egui::RichText::new(text).weak().small());
            }
        }

        // The OSC mismatch check needs this machine's LAN address,
        // but only when an editor on screen can actually mismatch.
        let osc_check = OscCheckContext {
            listen_port: self.listen_port,
            local_ip: if self.vrchat_editor.args.osc_override
                || self
                    .profile_editor
                    .as_ref()
                    .is_some_and(|e| e.args.osc_override)
            {
                Some(self.effective_advertised_ip())
            } else {
                None
            },
        };

        egui::CollapsingHeader::new(i18n::t("vrchat.custom_options"))
            .id_salt("vrchat_custom_options")
            .default_open(false)
            .show(ui, |ui| {
                if show_vrchat_args_editor(ui, &mut self.vrchat_editor, "custom", &osc_check) {
                    *config_dirty = true;
                }
            });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.strong(i18n::t("preset.title"));
            if ui
                .button(i18n::t("preset.new"))
                .on_hover_text(i18n::t("preset.new_hover"))
                .clicked()
            {
                profile_actions.push(PendingProfileAction::New);
            }
        });
        ui.label(egui::RichText::new(i18n::t("preset.note")).weak().small());
        if self.vrchat_profiles.is_empty() {
            ui.label(egui::RichText::new(i18n::t("preset.empty")).weak());
        }
        for idx in 0..self.vrchat_profiles.len() {
            let selected = self.selected_profile == Some(idx);
            let is_default = self.vrchat_profiles[idx].is_default;
            ui.horizontal(|ui| {
                if self.renaming_profile == Some(idx) {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile_rename_buffer)
                            .desired_width(160.0),
                    );
                    if ui.button(i18n::t("common.ok")).clicked() {
                        profile_actions.push(PendingProfileAction::RenameOk(idx));
                    }
                    if ui.button(i18n::t("common.cancel")).clicked() {
                        self.renaming_profile = None;
                    }
                } else {
                    let mut label = self.vrchat_profiles[idx].name.clone();
                    if is_default {
                        label.push_str(i18n::t("preset.default_suffix"));
                    }
                    if ui
                        .selectable_label(selected, label)
                        .on_hover_text(i18n::t("preset.select_hover"))
                        .clicked()
                    {
                        profile_actions.push(PendingProfileAction::Select(idx));
                    }
                    if ui.button(i18n::t("preset.launch")).clicked() {
                        profile_actions.push(PendingProfileAction::Launch(idx));
                    }
                    if !is_default {
                        if ui.button(i18n::t("preset.set_default")).clicked() {
                            profile_actions.push(PendingProfileAction::SetDefault(idx));
                        }
                    }
                    if ui.button(i18n::t("preset.duplicate")).clicked() {
                        profile_actions.push(PendingProfileAction::Duplicate(idx));
                    }
                    if ui.button(i18n::t("preset.rename")).clicked() {
                        profile_actions.push(PendingProfileAction::RenameStart(idx));
                    }
                    if ui.button(i18n::t("preset.delete")).clicked() {
                        profile_actions.push(PendingProfileAction::Delete(idx));
                    }
                }
            });
            if selected {
                ui.indent(("profile_body", idx), |ui| {
                    if let Some(editor) = &mut self.profile_editor {
                        if show_vrchat_args_editor(ui, editor, "profile", &osc_check) {
                            *config_dirty = true;
                        }
                    }
                    ui.add_space(2.0);
                    ui.label(i18n::t("preset.apps_label"));
                    if self.destinations.is_empty() {
                        ui.label(egui::RichText::new(i18n::t("preset.no_apps")).weak());
                    }
                    for dest_idx in 0..self.destinations.len() {
                        let dest_id = self.destinations[dest_idx].config.id.clone();
                        let dest_name = self.destinations[dest_idx].config.name.clone();
                        let profile = &mut self.vrchat_profiles[idx];
                        let mut checked = profile.app_ids.iter().any(|id| id == &dest_id);
                        if ui.checkbox(&mut checked, dest_name).changed() {
                            if toggle_profile_app_id(&mut profile.app_ids, &dest_id, checked) {
                                *config_dirty = true;
                            }
                        }
                    }
                });
            }
        }
        ui.separator();
    }
}

/// Whether a close request now reaching the app hides the window
/// into the tray instead of exiting: only while minimize-to-tray is
/// on, a live tray icon exists to bring the window back, and no exit
/// has been latched (by the tray Exit poll or the self-update
/// hand-off).
fn close_should_hide(minimize_to_tray: bool, tray_alive: bool, allow_exit: bool) -> bool {
    minimize_to_tray && tray_alive && !allow_exit
}

/// Whether update() should act on the tray channel's exit flag in
/// this frame: the flag is set and the exit is not latched yet.
/// Acting latches it, which also keeps the observation log line
/// once-only.
fn should_act_on_exit_request(exit_requested: bool, allow_exit: bool) -> bool {
    exit_requested && !allow_exit
}

// Desktop OpenGL drivers commonly report a 16K texture limit. epaint uses
// that value as the font-atlas width and allocates a 32-pixel-high image
// immediately, even though this UI only needs ordinary text glyphs. Keep
// the atlas at egui's portable default; no app UI textures exceed this size.
const MAX_UI_TEXTURE_SIDE: usize = 2048;

fn cap_ui_texture_side(raw_input: &mut egui::RawInput) {
    let supported = raw_input.max_texture_side.unwrap_or(MAX_UI_TEXTURE_SIDE);
    raw_input.max_texture_side = Some(supported.min(MAX_UI_TEXTURE_SIDE));
}

impl eframe::App for OscRelayApp {
    // The per-frame work is split the way eframe 0.34 divides it:
    // logic() holds everything that is not painting — tray channel
    // and exit handling, watcher transitions, the trigger and
    // condition schedulers, process polling, the config save
    // debounce, update events — and ui() below holds the rendering
    // and the actions the widgets asked for. eframe runs logic()
    // before each painted frame, and also while the window is
    // hidden in the tray whenever a repaint was requested
    // (throttled to a 100 ms floor by eframe), so the schedulers
    // and the exit path keep working while hidden; ui() runs only
    // for frames that are actually painted.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        cap_ui_texture_side(raw_input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Publish the main window handle for the tray thread's Win32
        // wake (see tray.rs): the tray shows the window and posts
        // WM_CLOSE with plain window calls, because commands queued
        // into the egui context from its thread are only drained when
        // a frame runs — and a window hidden into the tray gets no
        // frames, so nothing it queued ever landed there.
        #[cfg(windows)]
        {
            use raw_window_handle::HasWindowHandle as _;
            if let Ok(handle) = _frame.window_handle() {
                if let raw_window_handle::RawWindowHandle::Win32(win32) = handle.as_raw() {
                    self.tray_channel
                        .main_hwnd
                        .store(win32.hwnd.get() as usize, Ordering::SeqCst);
                }
            }
            // The foreground history for the hide hand-off is
            // tracked by the tray thread's WinEvent hook (see
            // tray.rs), not from here: an on-demand app runs no
            // frames while it sits in the background, so a
            // frame-time observation misses the switches that
            // matter and remembers stale windows.
        }

        // Act on the tray channel. For Exit the tray thread only
        // sets a flag (plus the Win32 wake); the acting happens
        // here, in a running frame, through the same in-frame
        // commands as any UI action, so it cannot be lost with an
        // undrained queue. For Show the unhide and the foreground
        // activation happen in the tray thread, at the moment of
        // the click (see tray.rs); this poll only syncs the hidden
        // state, plus the in-frame Focus as a last resort when the
        // tray thread reports its activation was denied. This runs
        // before the close handling below, so the exit latch is
        // already set when this frame's close request is judged.
        if should_act_on_exit_request(
            self.tray_channel.exit_requested.load(Ordering::SeqCst),
            self.allow_exit.load(Ordering::SeqCst),
        ) {
            self.allow_exit.store(true, Ordering::SeqCst);
            // The tray thread runs the whole exit foreground
            // sequence itself when the Exit is picked from the
            // hidden state (see tray.rs): it activates the
            // hand-off target and wakes this window with a
            // no-flash wake, then verifies the wake landed by
            // watching for this flag. Setting it here — in the
            // frame that latches the exit — is the whole of the
            // app's part in that sequence. Nothing here waits on
            // the tray thread in return: the fix36 design had
            // on_exit wait for a tray confirmation and deadlocked
            // against the tray thread's own wake (see tray.rs).
            self.tray_channel.exit_latched.store(true, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self
            .tray_channel
            .show_requested
            .swap(false, Ordering::SeqCst)
        {
            self.window_hidden.store(false, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            // The tray thread already unhid the window and tried
            // to foreground it synchronously, at the moment of the
            // click, and stored the outcome in the channel before
            // setting the flag. The in-frame Focus is only the last
            // resort for a denied activation: issued from this
            // thread in a later frame it holds no foreground right
            // of its own, and after a successful tray-side
            // activation it could only race the result, so it is
            // gated on the reported outcome.
            let outcome = crate::tray::activation_from_code(
                self.tray_channel
                    .show_activation
                    .swap(crate::tray::ACTIVATION_NONE, Ordering::SeqCst),
            );
            if crate::tray::in_frame_focus_needed(outcome) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }

        // If the tray was lost after a successful start — its thread
        // ended, or the thread survived an Explorer restart but the
        // icon's re-registration failed — the icon is gone. Drop the
        // handle so the close handling below treats the tray as
        // absent (closing exits as usual), log the loss, and bring
        // the window back if it was hidden into the tray: the app
        // must never be left running with no way to reach or quit
        // it. A thread that is still running is shut down properly
        // rather than left orphaned without its icon. Runs once;
        // the dropped handle keeps it from repeating on later
        // frames.
        if self.tray.is_some() && !self.tray_available() {
            if let Some(tray) = self.tray.take() {
                if tray.is_alive() {
                    tray.shutdown();
                }
            }
            self.logger.push(i18n::t("log.app.tray_lost"));
            if self.window_hidden.load(Ordering::SeqCst) {
                self.window_hidden.store(false, Ordering::SeqCst);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }

        // With minimize-to-tray on, a window close hands the runtime
        // to the lightweight process. If a delayed action is pending
        // or the child cannot start, the established tray-hide path is
        // retained. A tray-menu Exit has allow_exit latched above and
        // remains a real exit; without a live tray there is no handoff.
        if ctx.input(|i| i.viewport().close_requested()) {
            let allow_exit = self.allow_exit.load(Ordering::SeqCst);
            let hide = close_should_hide(self.minimize_to_tray, self.tray_available(), allow_exit);
            if hide {
                let mut fallback_to_tray = false;
                if self.trigger_scheduler.has_pending_actions() {
                    self.logger
                        .push(i18n::t("log.app.headless_handoff_deferred"));
                    fallback_to_tray = true;
                } else {
                    self.launcher.poll_exits(&self.logger);
                    let handoff = RuntimeHandoff {
                        relay_mode: if self.relay.is_running() {
                            self.relay.mode()
                        } else {
                            None
                        },
                        processes: self.handoff_processes(),
                    };
                    match crate::instance::spawn_after_current_exit(true, &handoff) {
                        Ok(()) => {
                            // The new headless process waits for this GUI to
                            // flush config and release the instance mutex.
                            // Do not cancel the close request or stop managed
                            // apps from on_exit.
                            self.handing_off_to_headless = true;
                            self.logger
                                .push(i18n::t("log.app.headless_handoff_started"));
                        }
                        Err(error) => {
                            self.logger.push(i18n::tf(
                                "log.app.headless_handoff_failed",
                                &[("error", &error)],
                            ));
                            fallback_to_tray = true;
                        }
                    }
                }
                if fallback_to_tray {
                    // Preserve delayed automations and keep the existing
                    // recovery route if the lightweight process failed.
                    #[cfg(windows)]
                    crate::tray::request_foreground_handoff(&self.tray_channel);
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    self.window_hidden.store(true, Ordering::SeqCst);
                    if !self.tray_hide_notice_logged {
                        self.tray_hide_notice_logged = true;
                        self.logger.push(i18n::t("log.app.tray_hidden"));
                    }
                }
            }
        }

        // Launch actions (relay auto-start, start-on-launch apps) run
        // from the first frame on, not in new(): starting apps can be
        // slow (shell association launches especially), and the window
        // should paint first. The apps start one per frame, after the
        // relay, so it is already listening when apps that read the OSC
        // ports from their arguments start.
        if self.launch_actions_pending {
            self.launch_actions_pending = false;
            if let Some(handoff) = self.runtime_handoff.as_ref() {
                match handoff.relay_mode {
                    Some(crate::relay::RelayMode::Fixed) => self.start_relay_on_launch(),
                    Some(crate::relay::RelayMode::OscQueryFallback) => self.start_fallback_flow(),
                    None => {}
                }
            } else if self.auto_start_relay {
                self.start_relay_on_launch();
            }
            if self.runtime_handoff.is_none() {
                self.queue_launch_apps();
            }
            if self.update_check_due() {
                self.start_update_check(false, ctx);
            }
        }
        self.poll_update_events(ctx);
        if self.start_next_launch_app() {
            ctx.request_repaint();
        }
        if self.start_next_profile_app() {
            ctx.request_repaint();
        }

        self.launcher.poll_exits(&self.logger);

        // Debounced config save: write once changes settle, and schedule
        // a frame so the write happens even when nothing else repaints.
        if let Some(deadline) = self.save_deadline {
            if Instant::now() >= deadline {
                self.flush_config_save();
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
            }
        }

        let hmd_status = self.watcher.status();
        self.frame_hmd_status = hmd_status;

        if self.handoff_trigger_seed_pending
            && self.watcher.wait_for_initial_poll(Duration::from_millis(0))
        {
            self.last_hmd_connected = hmd_status.hmd_connected;
            self.last_steamvr_running = hmd_status.steamvr_running;
            self.last_vrchat_running = hmd_status.vrchat_running;
            self.handoff_trigger_seed_pending = false;
        }

        if self.handoff_trigger_seed_pending {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            self.handle_trigger_transition(
                TriggerSource::Hmd,
                self.last_hmd_connected,
                hmd_status.hmd_connected,
                i18n::t("ctx.hmd_connect"),
                i18n::t("ctx.hmd_disconnect"),
                |c| (c.on_hmd_connect, c.on_hmd_connect_delay_secs),
                |c| (c.on_hmd_disconnect, c.on_hmd_disconnect_delay_secs),
            );
            self.last_hmd_connected = hmd_status.hmd_connected;

            self.handle_trigger_transition(
                TriggerSource::SteamVr,
                self.last_steamvr_running,
                hmd_status.steamvr_running,
                i18n::t("ctx.steamvr_start"),
                i18n::t("ctx.steamvr_stop"),
                |c| (c.on_steamvr_start, c.on_steamvr_start_delay_secs),
                |c| (c.on_steamvr_stop, c.on_steamvr_stop_delay_secs),
            );
            self.last_steamvr_running = hmd_status.steamvr_running;

            self.handle_trigger_transition(
                TriggerSource::VrChat,
                self.last_vrchat_running,
                hmd_status.vrchat_running,
                i18n::t("ctx.vrchat_start"),
                i18n::t("ctx.vrchat_exit"),
                |c| (c.on_vrchat_start, c.on_vrchat_start_delay_secs),
                |c| (c.on_vrchat_stop, c.on_vrchat_stop_delay_secs),
            );
            self.last_vrchat_running = hmd_status.vrchat_running;

            self.evaluate_condition_rules(hmd_status);

            self.fire_due_triggers(ctx);
        }

        // One hint per relay run when nothing arrives for a while:
        // the usual cause is OSC being off in VRChat, which otherwise
        // looks like a relay that silently does nothing.
        if self.relay.is_running() {
            match self.relay_start_mark {
                None => {
                    self.relay_start_mark = Some((Instant::now(), self.relay.stats().rx()));
                    self.relay_rx_hint_done = false;
                }
                Some((started, rx_at_start)) => {
                    if !self.relay_rx_hint_done {
                        let elapsed = started.elapsed();
                        if elapsed >= Duration::from_secs(30) {
                            if self.relay.stats().rx() == rx_at_start {
                                self.logger.push(i18n::t("log.app.no_packets"));
                            }
                            self.relay_rx_hint_done = true;
                        } else {
                            ctx.request_repaint_after(Duration::from_secs(30) - elapsed);
                        }
                    }
                }
            }
        } else {
            self.relay_start_mark = None;
        }

        // The relay needs no timer: incoming packets and discovery
        // stage changes request repaints themselves, and the conflict
        // banner is static. Running apps are the one state that only
        // this frame loop can observe (process exits), so poll for
        // those at a slow rate.
        if self.launcher.has_running() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // An owned clone: a borrowed ctx would hold the root Ui
        // immutably for the whole body, and the panels below need
        // it mutably.
        let ctx = ui.ctx().clone();

        let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let pointer_pos = ctx.input(|i| {
            i.pointer
                .interact_pos()
                .or_else(|| i.pointer.hover_pos())
                .or_else(|| i.pointer.latest_pos())
        });
        let hmd_status = self.frame_hmd_status;
        self.show_top_panel(ui, hmd_status);

        self.show_log_panel(ui);

        let mut config_dirty = false;
        let mut profile_actions: Vec<PendingProfileAction> = Vec::new();
        let mut launch_manual = false;
        let mut stop_vrchat = false;
        let mut launch_default_profile = false;
        let mut remove_idx: Option<usize> = None;
        let mut start_idx: Option<usize> = None;
        let mut stop_idx: Option<usize> = None;
        let mut move_up_idx: Option<usize> = None;
        let mut move_down_idx: Option<usize> = None;
        let mut test_idx: Option<usize> = None;
        let mut undo_delete = false;
        let mut folder_actions: Vec<PendingFolderAction> = Vec::new();
        let mut pending_drop: Option<(u64, Option<String>)> = None;
        let mut pending_reorder: Option<(u64, u64, bool)> = None;
        let mut row_rects: Vec<(u64, egui::Rect)> = Vec::new();
        let mut start_selected = false;
        let mut stop_selected = false;
        let mut select_all = false;
        let mut clear_selection = false;
        let mut cancel_rename = false;

        egui::CentralPanel::default().show_inside(ui, |ui| {
            // Solid scroll bars in this panel: egui's default
            // floating bar reserves no width and is hit-tested
            // over the content's right edge — exactly where the
            // app rows anchor their grip handle — so presses on
            // the grip went to the bar and the row drag never
            // started. A solid bar takes its own lane, reserved
            // only while the bar is shown (the reservation
            // animates with its visibility), and the content,
            // grip included, always ends left of it. The style
            // is set on this panel's Ui only; the other panels
            // keep the default.
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
            // One scroll area for the whole central panel: the VRChat
            // section, the list headers, and the app list scroll together,
            // so at short window heights the list is not squeezed to
            // nothing by the sections above it. The list keeps its
            // push_id so its widgets keep their ids.
            egui::ScrollArea::vertical()
                .id_salt("central_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.show_vrchat_panel(
                        ui,
                        hmd_status,
                        &mut config_dirty,
                        &mut profile_actions,
                        &mut launch_manual,
                        &mut stop_vrchat,
                        &mut launch_default_profile,
                    );
                    ui.horizontal(|ui| {
                        ui.strong(i18n::t("apps.title"));
                        if ui.button(i18n::t("apps.add")).clicked() {
                            self.add_app_from_dialog();
                        }
                        if self.deleted_snapshot.is_some() {
                            if ui
                                .button(i18n::t("apps.undo_delete"))
                                .on_hover_text(i18n::t("apps.undo_delete_hover"))
                                .clicked()
                            {
                                undo_delete = true;
                            }
                        }
                        if is_hovering_files {
                            ui.colored_label(
                                egui::Color32::from_rgb(90, 170, 255),
                                i18n::t("apps.drop_hint"),
                            );
                        } else {
                            ui.label(egui::RichText::new(i18n::t("apps.drop_hint")).weak());
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(i18n::t("common.folder"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_folder_text)
                                .desired_width(120.0)
                                .hint_text(i18n::t("apps.folder_name_hint")),
                        );
                        if ui.button(i18n::t("apps.create_folder")).clicked() {
                            let name = self.new_folder_text.trim().to_string();
                            if self.apply_folder_op(|cfg| cfg.add_folder(&name)) {
                                self.new_folder_text.clear();
                                config_dirty = true;
                            } else {
                                self.logger.push(i18n::t("log.app.folder_not_added"));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button(i18n::t("apps.start_selected")).clicked() {
                            start_selected = true;
                        }
                        if ui.button(i18n::t("apps.stop_selected")).clicked() {
                            stop_selected = true;
                        }
                        ui.separator();
                        if ui.button(i18n::t("apps.select_all")).clicked() {
                            select_all = true;
                        }
                        if ui.button(i18n::t("apps.clear_selection")).clicked() {
                            clear_selection = true;
                        }
                    });
                    ui.separator();

                    ui.push_id("dest_scroll", |ui| {
                        if self.destinations.is_empty() {
                            ui.add_space(12.0);
                            ui.label(egui::RichText::new(i18n::t("apps.empty")).weak());
                            return;
                        }

                        // Sections in display order: each folder in
                        // config order, then ungrouped destinations.
                        // With no folders, one flat section keeps the
                        // previous layout.
                        let mut sections: Vec<(Option<String>, Vec<usize>)> = Vec::new();
                        if self.folders.is_empty() {
                            sections.push((None, (0..self.destinations.len()).collect()));
                        } else {
                            for folder in &self.folders {
                                let idxs: Vec<usize> = self
                                    .destinations
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, d)| {
                                        effective_folder(&self.folders, &d.config)
                                            == Some(folder.as_str())
                                    })
                                    .map(|(i, _)| i)
                                    .collect();
                                sections.push((Some(folder.clone()), idxs));
                            }
                            let ungrouped: Vec<usize> = self
                                .destinations
                                .iter()
                                .enumerate()
                                .filter(|(_, d)| {
                                    effective_folder(&self.folders, &d.config).is_none()
                                })
                                .map(|(i, _)| i)
                                .collect();
                            if !ungrouped.is_empty() {
                                sections.push((None, ungrouped));
                            }
                        }

                        for (section_folder, idxs) in &sections {
                            match section_folder {
                                Some(name) => {
                                    let section = egui::CollapsingHeader::new(name.clone())
                                        .id_salt(("folder_section", name.clone()))
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                if self.renaming_folder.as_deref()
                                                    == Some(name.as_str())
                                                {
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.rename_buffer,
                                                        )
                                                        .desired_width(120.0),
                                                    );
                                                    if ui.button(i18n::t("common.ok")).clicked() {
                                                        folder_actions.push(
                                                            PendingFolderAction::Rename {
                                                                old: name.clone(),
                                                                new: self.rename_buffer.clone(),
                                                            },
                                                        );
                                                    }
                                                    if ui.button(i18n::t("common.cancel")).clicked()
                                                    {
                                                        cancel_rename = true;
                                                    }
                                                } else {
                                                    if ui.button(i18n::t("folder.rename")).clicked()
                                                    {
                                                        self.renaming_folder = Some(name.clone());
                                                        self.rename_buffer = name.clone();
                                                    }
                                                    if ui.button(i18n::t("folder.delete")).clicked()
                                                    {
                                                        folder_actions.push(
                                                            PendingFolderAction::Delete(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                    ui.separator();
                                                    if ui
                                                        .button(i18n::t("folder.start_all"))
                                                        .clicked()
                                                    {
                                                        folder_actions.push(
                                                            PendingFolderAction::StartAll(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                    if ui
                                                        .button(i18n::t("folder.stop_all"))
                                                        .clicked()
                                                    {
                                                        folder_actions.push(
                                                            PendingFolderAction::StopAll(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                }
                                            });
                                            ui.separator();
                                            self.show_destination_entries(
                                                ui,
                                                idxs,
                                                &mut config_dirty,
                                                &mut start_idx,
                                                &mut stop_idx,
                                                &mut remove_idx,
                                                &mut move_up_idx,
                                                &mut move_down_idx,
                                                &mut test_idx,
                                                &mut row_rects,
                                            );
                                        });
                                    let mut rect = section.header_response.rect;
                                    if let Some(body) = &section.body_response {
                                        rect = rect.union(body.rect);
                                    }
                                    if let Some(dragged_id) = section_drop(ui, rect, pointer_pos) {
                                        pending_drop = Some((dragged_id, Some(name.clone())));
                                    }
                                }
                                None => {
                                    if self.folders.is_empty() {
                                        self.show_destination_entries(
                                            ui,
                                            idxs,
                                            &mut config_dirty,
                                            &mut start_idx,
                                            &mut stop_idx,
                                            &mut remove_idx,
                                            &mut move_up_idx,
                                            &mut move_down_idx,
                                            &mut test_idx,
                                            &mut row_rects,
                                        );
                                    } else {
                                        let section =
                                            egui::CollapsingHeader::new(i18n::t("apps.ungrouped"))
                                                .id_salt("ungrouped_section")
                                                .default_open(true)
                                                .show(ui, |ui| {
                                                    self.show_destination_entries(
                                                        ui,
                                                        idxs,
                                                        &mut config_dirty,
                                                        &mut start_idx,
                                                        &mut stop_idx,
                                                        &mut remove_idx,
                                                        &mut move_up_idx,
                                                        &mut move_down_idx,
                                                        &mut test_idx,
                                                        &mut row_rects,
                                                    );
                                                });
                                        let mut rect = section.header_response.rect;
                                        if let Some(body) = &section.body_response {
                                            rect = rect.union(body.rect);
                                        }
                                        if let Some(dragged_id) =
                                            section_drop(ui, rect, pointer_pos)
                                        {
                                            pending_drop = Some((dragged_id, None));
                                        }
                                    }
                                }
                            }
                            ui.add_space(4.0);
                        }

                        // Grip drag follow-up, run once every row is
                        // placed: a floating tile of the dragged row
                        // follows the pointer so the drag is visible,
                        // the row under the pointer is marked with an
                        // insertion line, and releasing over a row
                        // reorders (and re-folders) the dragged app
                        // next to it. A row drop wins over the section
                        // drop collected above; a release over section
                        // space outside any row keeps the section
                        // behavior (move to that folder). The tile is
                        // painted on a foreground layer and never
                        // interacts, so the drop detection below is
                        // unaffected by it.
                        let tile_anchor_id = egui::Id::new("drag_tile_anchor");
                        if egui::DragAndDrop::payload::<u64>(&ctx).is_none() {
                            ctx.data_mut(|d| {
                                d.remove_temp::<(u64, egui::Vec2, f32)>(tile_anchor_id)
                            });
                        }
                        if let Some(payload) = egui::DragAndDrop::payload::<u64>(&ctx) {
                            let dragged_id = *payload;
                            if let Some(pos) = pointer_pos {
                                let painter = ui.painter();
                                let source_rect = row_rects
                                    .iter()
                                    .find(|(id, _)| *id == dragged_id)
                                    .map(|(_, rect)| *rect);
                                if let Some(entry) =
                                    self.destinations.iter().find(|d| d.id == dragged_id)
                                {
                                    // The grab offset — where inside
                                    // the source row the pointer took
                                    // hold — is captured on the first
                                    // drag frame and kept in temp data,
                                    // so the tile stays on the pointer
                                    // at that same spot for the whole
                                    // drag, grip included.
                                    let stored = ctx.data_mut(|d| {
                                        d.get_temp::<(u64, egui::Vec2, f32)>(tile_anchor_id)
                                    });
                                    let (grab_offset, tile_width) = match (stored, source_rect) {
                                        (Some((id, offset, width)), rect) if id == dragged_id => {
                                            (offset, rect.map_or(width, |r| r.width()))
                                        }
                                        (_, Some(rect)) => {
                                            let offset = pos - rect.min;
                                            let width = rect.width();
                                            ctx.data_mut(|d| {
                                                d.insert_temp(
                                                    tile_anchor_id,
                                                    (dragged_id, offset, width),
                                                );
                                            });
                                            (offset, width)
                                        }
                                        _ => (egui::vec2(14.0, 12.0), 240.0),
                                    };
                                    let drag_style = ui.style();
                                    let visuals = &drag_style.visuals;
                                    let fade = |c: egui::Color32| {
                                        egui::Color32::from_rgba_unmultiplied(
                                            c.r(),
                                            c.g(),
                                            c.b(),
                                            (c.a() as f32 * 0.88) as u8,
                                        )
                                    };
                                    let font = egui::FontId::proportional(14.0);
                                    // Frame::group's inner margin,
                                    // matching the row's own box.
                                    let margin = 6.0;
                                    let text_width = (tile_width - 2.0 * margin).max(0.0);
                                    let tile_painter = ctx.layer_painter(egui::LayerId::new(
                                        egui::Order::Foreground,
                                        egui::Id::new("drag_tile"),
                                    ));
                                    let name_galley = tile_painter.layout(
                                        entry.config.name.clone(),
                                        font.clone(),
                                        fade(visuals.text_color()),
                                        text_width,
                                    );
                                    let path_galley = tile_painter.layout(
                                        entry.config.exe_path.clone(),
                                        font,
                                        fade(visuals.weak_text_color()),
                                        text_width,
                                    );
                                    let name_height = name_galley.size().y;
                                    let tile_height =
                                        margin + name_height + 2.0 + path_galley.size().y + margin;
                                    let tile = egui::Rect::from_min_size(
                                        pos - grab_offset,
                                        egui::vec2(tile_width, tile_height),
                                    );
                                    let group_stroke = visuals.widgets.noninteractive.bg_stroke;
                                    tile_painter.rect(
                                        tile,
                                        visuals.widgets.noninteractive.corner_radius,
                                        fade(visuals.widgets.noninteractive.weak_bg_fill),
                                        egui::Stroke::new(
                                            group_stroke.width,
                                            fade(group_stroke.color),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    let text_painter = tile_painter.with_clip_rect(tile);
                                    let text_min = tile.min + egui::vec2(margin, margin);
                                    text_painter.galley(
                                        text_min,
                                        name_galley,
                                        fade(visuals.text_color()),
                                    );
                                    text_painter.galley(
                                        text_min + egui::vec2(0.0, name_height + 2.0),
                                        path_galley,
                                        fade(visuals.weak_text_color()),
                                    );
                                }
                                let row_target = row_rects
                                    .iter()
                                    .find(|(_, rect)| rect.contains(pos))
                                    .map(|(id, rect)| (*id, *rect));
                                if let Some((target_id, rect)) = row_target {
                                    if target_id != dragged_id {
                                        let before = pos.y < rect.center().y;
                                        let line_y =
                                            if before { rect.top() } else { rect.bottom() };
                                        painter.hline(
                                            rect.x_range(),
                                            line_y,
                                            egui::Stroke::new(
                                                2.0_f32,
                                                egui::Color32::from_rgb(90, 170, 255),
                                            ),
                                        );
                                        if ctx.input(|i| i.pointer.any_released()) {
                                            pending_reorder = Some((dragged_id, target_id, before));
                                            pending_drop = None;
                                        }
                                    }
                                }
                            }
                        }
                    });
                });
        });

        for action in profile_actions {
            self.apply_profile_action(action);
        }
        if launch_manual {
            let args = self.vrchat_editor.args.clone();
            let context = i18n::t("ctx.vrchat_launch").to_string();
            self.launch_vrchat_with(&args, &context);
        }
        if stop_vrchat {
            self.launcher.stop(VRCHAT_ENTRY_ID, "VRChat", &self.logger);
        }
        if launch_default_profile {
            match self.vrchat_profiles.iter().position(|p| p.is_default) {
                Some(idx) => self.launch_profile(idx),
                None => self.logger.push(i18n::t("log.app.no_default_preset")),
            }
        }

        if let Some(idx) = start_idx {
            let entry = &self.destinations[idx];
            self.trigger_scheduler.cancel_app(entry.id);
            self.launcher
                .start(entry.id, &entry.config, self.listen_port, &self.logger);
        }
        if let Some(idx) = stop_idx {
            let entry = &self.destinations[idx];
            self.trigger_scheduler.cancel_app(entry.id);
            self.launcher
                .stop(entry.id, &entry.config.name, &self.logger);
        }
        if let Some(idx) = test_idx {
            let entry = &self.destinations[idx];
            crate::relay::send_test_packet(
                &entry.config.name,
                &entry.config.host,
                entry.config.port,
                &self.logger,
            );
        }
        if let Some(idx) = remove_idx {
            let entry = self.destinations.remove(idx);
            self.trigger_scheduler.cancel_app(entry.id);
            if self.launcher.is_running(entry.id) {
                self.launcher
                    .stop(entry.id, &entry.config.name, &self.logger);
            }
            // Keep the deleted app so "Undo delete" can restore it. A
            // second delete replaces the snapshot; the replaced app
            // can no longer be restored, so its profile references
            // end here, in the runtime lists too. Without this they
            // would linger until the next save pruned them, and a
            // new app handed the freed id in between would silently
            // join the replaced app's presets.
            if let Some((replaced, _)) = self.deleted_snapshot.replace((entry.config.clone(), idx))
            {
                prune_profile_app_id(&mut self.vrchat_profiles, &replaced.id);
            }
            config_dirty = true;
        }

        if undo_delete {
            if let Some((cfg, index)) = self.deleted_snapshot.take() {
                let id = self.alloc_id();
                let name = cfg.name.clone();
                restore_deleted(&mut self.destinations, cfg, index, id);
                self.logger
                    .push(i18n::tf("log.app.restored", &[("name", &name)]));
                config_dirty = true;
            }
        }

        // The index comes from this frame's render; a delete handled
        // above may have shrunk the list since, so look the entry up
        // instead of indexing directly.
        if let Some(id) = move_up_idx.and_then(|idx| self.destinations.get(idx).map(|e| e.id)) {
            if move_destination(&mut self.destinations, id, -1) {
                config_dirty = true;
            }
        }
        if let Some(id) = move_down_idx.and_then(|idx| self.destinations.get(idx).map(|e| e.id)) {
            if move_destination(&mut self.destinations, id, 1) {
                config_dirty = true;
            }
        }

        if cancel_rename {
            self.renaming_folder = None;
        }

        if select_all {
            for entry in &mut self.destinations {
                entry.selected = true;
            }
        }
        if clear_selection {
            for entry in &mut self.destinations {
                entry.selected = false;
            }
        }
        if start_selected {
            let mut count = 0;
            for id in selected_entry_ids(&self.destinations) {
                let was_running = self.launcher.is_running(id);
                self.apply_trigger_action(id, TriggerAction::Start, None);
                if !was_running && self.launcher.is_running(id) {
                    count += 1;
                }
            }
            self.logger.push(i18n::tf(
                "log.app.started_selected",
                &[("count", &count.to_string())],
            ));
        }
        if stop_selected {
            let mut count = 0;
            for id in selected_entry_ids(&self.destinations) {
                let was_running = self.launcher.is_running(id);
                self.apply_trigger_action(id, TriggerAction::Stop, None);
                if was_running && !self.launcher.is_running(id) {
                    count += 1;
                }
            }
            self.logger.push(i18n::tf(
                "log.app.stopped_selected",
                &[("count", &count.to_string())],
            ));
        }

        for action in folder_actions {
            match action {
                PendingFolderAction::Rename { old, new } => {
                    if new.trim() == old {
                        // Unchanged name: just leave edit mode, this is
                        // not a rejection.
                        if self.renaming_folder.as_deref() == Some(old.as_str()) {
                            self.renaming_folder = None;
                        }
                    } else if self.apply_folder_op(|cfg| cfg.rename_folder(&old, &new)) {
                        if self.renaming_folder.as_deref() == Some(old.as_str()) {
                            self.renaming_folder = None;
                        }
                        config_dirty = true;
                    } else {
                        // Stay in edit mode so the name can be fixed.
                        self.logger.push(i18n::tf(
                            "log.app.folder_rename_rejected",
                            &[("name", &new)],
                        ));
                    }
                }
                PendingFolderAction::Delete(name) => {
                    if self.apply_folder_op(|cfg| cfg.remove_folder(&name)) {
                        if self.renaming_folder.as_deref() == Some(name.as_str()) {
                            self.renaming_folder = None;
                        }
                        config_dirty = true;
                    }
                }
                PendingFolderAction::StartAll(name) => {
                    let ids: Vec<u64> = self
                        .destinations
                        .iter()
                        .filter(|d| d.config.folder == name)
                        .map(|d| d.id)
                        .collect();
                    for id in ids {
                        self.apply_trigger_action(id, TriggerAction::Start, None);
                    }
                }
                PendingFolderAction::StopAll(name) => {
                    let ids: Vec<u64> = self
                        .destinations
                        .iter()
                        .filter(|d| d.config.folder == name)
                        .map(|d| d.id)
                        .collect();
                    for id in ids {
                        self.apply_trigger_action(id, TriggerAction::Stop, None);
                    }
                }
            }
        }

        if let Some((dragged_id, target)) = pending_drop {
            let folders_snapshot = self.folders.clone();
            if move_destination_to_folder(
                &mut self.destinations,
                &folders_snapshot,
                dragged_id,
                target.as_deref(),
            ) {
                config_dirty = true;
            }
        }

        if let Some((dragged_id, target_id, before)) = pending_reorder {
            let folders_snapshot = self.folders.clone();
            if move_destination_next_to(
                &mut self.destinations,
                &folders_snapshot,
                dragged_id,
                target_id,
                before,
            ) {
                config_dirty = true;
            }
        }

        if config_dirty {
            self.sync_relay_targets();
            self.mark_config_dirty();
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            self.handle_dropped_files(dropped);
        }

        // If a change during this frame set the save deadline, make sure
        // a frame happens when it comes due.
        if let Some(deadline) = self.save_deadline {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Stop the relay explicitly so the OSCQuery goodbye goes out
        // here, not only when the controller drops after on_exit.
        self.relay.stop();
        if self.stop_apps_on_exit && !self.handing_off_to_headless {
            self.launcher.stop_all(&self.logger);
        }
        // No exit hand-off is waited for here: a tray Exit out
        // of the hidden state runs its foreground sequence
        // entirely on the tray thread, before the wake that
        // produced this exit (see tray.rs). The fix36 design
        // waited here for the tray thread to confirm, and the
        // wait deadlocked against the tray thread's own wake.
        if let Some(tray) = self.tray.take() {
            tray.shutdown();
        }
        // Do not lose changes still waiting out the save debounce.
        self.flush_config_save();
    }
}

/// The launch-option controls for one VrchatArgs, shared by the
/// custom setup and the preset editor. Every control maps to one
/// documented VRChat launch option (SPEC 2.8). Returns true when
/// anything changed. A numeric field whose text does not parse is
/// shown in red and named in a note below the controls: it is
/// ignored when the arguments are built, instead of the text and
/// the effective value diverging silently.
fn show_vrchat_args_editor(
    ui: &mut egui::Ui,
    editor: &mut VrchatArgsEditor,
    id_prefix: &str,
    osc_check: &OscCheckContext,
) -> bool {
    let mut changed = false;
    let invalid_color = egui::Color32::from_rgb(255, 110, 110);
    let field_color = |valid: bool| -> Option<egui::Color32> {
        if valid {
            None
        } else {
            Some(invalid_color)
        }
    };
    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.desktop_mode, i18n::t("args.desktop_mode"))
            .on_hover_text(i18n::t("args.desktop_mode_hover"))
            .changed()
        {
            changed = true;
        }
        ui.separator();
        ui.label(i18n::t("args.fps_cap"));
        let fps_color = field_color(opt_u32_text_valid(&editor.fps_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.fps_text)
                .desired_width(48.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(fps_color),
        );
        let resp = resp.on_hover_text(i18n::t("args.fps_hover"));
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.separator();
        ui.label(i18n::t("args.profile"));
        let profile_color = field_color(opt_u32_text_valid(&editor.profile_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.profile_text)
                .desired_width(32.0)
                .hint_text(i18n::t("args.profile_hint"))
                .text_color_opt(profile_color),
        );
        let resp = resp.on_hover_text(i18n::t("args.profile_hover"));
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.osc_override, i18n::t("args.osc_custom"))
            .on_hover_text(i18n::t("args.osc_custom_hover"))
            .changed()
        {
            changed = true;
        }
        ui.add_enabled_ui(editor.args.osc_override, |ui| {
            ui.label(i18n::t("args.osc_recv_label"));
            let osc_in_color = field_color(port_text_valid(&editor.osc_in_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_in_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_in_color),
            );
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
            if resp.lost_focus() {
                // An unparsable port keeps the last value; show that
                // value again instead of the ignored text (the same
                // reformatting the listen port field does).
                editor.osc_in_text = editor.args.osc_in_port.to_string();
            }
            ui.label(i18n::t("args.osc_send_label"));
            if ui
                .add(egui::TextEdit::singleline(&mut editor.args.osc_out_ip).desired_width(104.0))
                .changed()
            {
                changed = true;
            }
            ui.label(i18n::t("args.port_word"));
            let osc_out_color = field_color(port_text_valid(&editor.osc_out_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_out_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_out_color),
            );
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
            if resp.lost_focus() {
                editor.osc_out_text = editor.args.osc_out_port.to_string();
            }
        });
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.priority"));
        if priority_combo(
            ui,
            &format!("{id_prefix}_process_priority"),
            &mut editor.args.process_priority,
        ) {
            changed = true;
        }
        ui.separator();
        ui.label(i18n::t("args.main_thread_priority"));
        if priority_combo(
            ui,
            &format!("{id_prefix}_main_thread_priority"),
            &mut editor.args.main_thread_priority,
        ) {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.debug_gui, i18n::t("args.debug_gui"))
            .on_hover_text(i18n::t("args.debug_gui_hover"))
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(&mut editor.args.sdk_log_levels, i18n::t("args.sdk_log"))
            .on_hover_text(i18n::t("args.sdk_log_hover"))
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut editor.args.udon_debug_logging,
                i18n::t("args.udon_log"),
            )
            .on_hover_text(i18n::t("args.udon_log_hover"))
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.midi_label"));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.midi_device)
                .desired_width(150.0)
                .hint_text(i18n::t("args.hint_optional")),
        );
        let resp = resp.on_hover_text(i18n::t("args.midi_hover"));
        if resp.changed() {
            changed = true;
        }
        ui.separator();
        if ui
            .checkbox(&mut editor.args.watch_worlds, i18n::t("args.watch_worlds"))
            .on_hover_text(i18n::t("args.watch_worlds_hover"))
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut editor.args.watch_avatars,
                i18n::t("args.watch_avatars"),
            )
            .on_hover_text(i18n::t("args.watch_avatars_hover"))
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.screen_width"));
        let width_color = field_color(opt_u32_text_valid(&editor.width_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.width_text)
                .desired_width(56.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(width_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.label(i18n::t("args.screen_height"));
        let height_color = field_color(opt_u32_text_valid(&editor.height_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.height_text)
                .desired_width(56.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(height_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.label(i18n::t("args.fullscreen_label"));
        if fullscreen_combo(
            ui,
            &format!("{id_prefix}_fullscreen"),
            &mut editor.args.fullscreen,
        ) {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.world_label"));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.world_link)
                .desired_width(430.0)
                .hint_text(i18n::t("args.world_hint")),
        );
        let resp = resp.on_hover_text(i18n::t("args.world_hover"));
        if resp.changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.extra_label"));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.extra_args)
                .desired_width(430.0)
                .hint_text(i18n::t("args.extra_hint")),
        );
        let resp = resp.on_hover_text(i18n::t("args.extra_hover"));
        if resp.changed() {
            changed = true;
        }
    });

    let invalid = editor.invalid_number_fields();
    if !invalid.is_empty() {
        ui.colored_label(
            invalid_color,
            i18n::tf("args.invalid_numbers", &[("fields", &invalid.join(", "))]),
        );
    }

    // With custom OSC ports, VRChat sends to the configured address;
    // unless that is this computer at the relay's listen port, the
    // relay receives nothing and the failure is silent. Say so here,
    // where the mismatch is being typed.
    if editor.args.osc_override {
        if let Some(local_ip) = osc_check.local_ip {
            let out_ip = editor.args.osc_out_ip.trim();
            if editor.args.osc_out_port != osc_check.listen_port
                || !points_at_local_host(out_ip, local_ip)
            {
                ui.colored_label(
                    egui::Color32::from_rgb(230, 170, 60),
                    i18n::tf(
                        "args.osc_mismatch",
                        &[
                            ("ip", out_ip),
                            ("port", &editor.args.osc_out_port.to_string()),
                            ("listen", &osc_check.listen_port.to_string()),
                        ],
                    ),
                );
            }
        }
    }

    changed
}

fn priority_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<i32>) -> bool {
    let mut changed = false;
    let text = match value {
        None => i18n::t("args.hint_default").to_string(),
        Some(v) => v.to_string(),
    };
    let resp = egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(84.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_value(value, None, i18n::t("args.hint_default"))
                .changed()
            {
                changed = true;
            }
            for v in -2..=2_i32 {
                if ui.selectable_value(value, Some(v), v.to_string()).changed() {
                    changed = true;
                }
            }
        });
    resp.response.on_hover_text(i18n::t("args.priority_hover"));
    changed
}

fn fullscreen_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<bool>) -> bool {
    let mut changed = false;
    let text = match value {
        None => i18n::t("args.hint_default"),
        Some(true) => i18n::t("args.fullscreen_value"),
        Some(false) => i18n::t("args.windowed_value"),
    };
    egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(96.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_value(value, None, i18n::t("args.hint_default"))
                .changed()
            {
                changed = true;
            }
            if ui
                .selectable_value(value, Some(true), i18n::t("args.fullscreen_value"))
                .changed()
            {
                changed = true;
            }
            if ui
                .selectable_value(value, Some(false), i18n::t("args.windowed_value"))
                .changed()
            {
                changed = true;
            }
        });
    changed
}

struct DestinationUiActions {
    changed: bool,
    start: bool,
    stop: bool,
    remove: bool,
    move_up: bool,
    move_down: bool,
    test_packet: bool,
    /// The Automation draft was applied this frame: the caller
    /// drops the app's waiting trigger actions and re-baselines
    /// its condition rules (SPEC 2.4).
    automation_applied: bool,
    /// The row's outer frame rect, collected by the caller during a
    /// grip drag to find the row under the pointer.
    rect: egui::Rect,
}

impl Default for DestinationUiActions {
    fn default() -> Self {
        Self {
            changed: false,
            start: false,
            stop: false,
            remove: false,
            move_up: false,
            move_down: false,
            test_packet: false,
            automation_applied: false,
            rect: egui::Rect::NOTHING,
        }
    }
}

/// Renders one destination row. Changes and button presses are reported
/// through the returned actions so the caller can act after the UI pass.
#[allow(clippy::too_many_arguments)]
/// Width given to the flexible text field of an app row. The row's
/// fixed controls are placed before the field — the head in the
/// normal direction, the tail anchored to the right edge by a
/// right-to-left layout — so when the field is placed, `available`
/// is the row width minus the head, the tail and the gaps between
/// them: the placer has already subtracted all three. The field
/// takes that width, clamped to `min`, so it grows one-for-one with
/// the window while the fixed controls keep their sizes and gaps at
/// any window width, and nothing can be pushed into anything else.
fn flexible_field_width(available: f32, min: f32) -> f32 {
    available.max(min)
}

fn show_destination(
    ui: &mut egui::Ui,
    entry: &mut DestinationEntry,
    folders: &[String],
    is_proc_running: bool,
    can_move_up: bool,
    can_move_down: bool,
) -> DestinationUiActions {
    let mut actions = DestinationUiActions::default();

    let frame = egui::Frame::group(ui.style());

    let inner = frame.show(ui, |ui| {
        // Fill the available width so the box grows and shrinks with the
        // window instead of staying at its content width.
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let use_osc = entry.config.use_osc;
            ui.checkbox(&mut entry.selected, "")
                .on_hover_text(i18n::t("row.select_hover"));

            ui.label(i18n::t("row.name"));

            // The rest of the row runs right-to-left: the fixed-size
            // controls anchor to the right edge at their natural
            // sizes, and the name field, added last, takes exactly
            // the width that remains. No width is computed by
            // subtracting an estimated tail width, so widening the
            // window grows only the field, and the controls can
            // never be pushed into each other. Widgets are added in
            // reverse visual order; for a label-and-field pair the
            // field goes first so the label lands on its left.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Grip handle at the right end of the row. Only this
                // area starts a drag; the payload is the destination id.
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(14.0, 20.0), egui::Sense::drag());
                response.dnd_set_drag_payload(entry.id);
                let response = response
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(i18n::t("row.grip_hover"));
                if response.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                let color = ui.visuals().weak_text_color();
                let painter = ui.painter();
                for dx in [-2.5_f32, 2.5] {
                    for dy in [-5.0_f32, 0.0, 5.0] {
                        let center = rect.center() + egui::vec2(dx, dy);
                        painter.circle_filled(center, 1.6, color);
                    }
                }

                if ui.button(i18n::t("row.remove")).clicked() {
                    actions.remove = true;
                }

                if is_proc_running {
                    if ui.button(i18n::t("common.stop")).clicked() {
                        actions.stop = true;
                    }
                    ui.colored_label(
                        egui::Color32::from_rgb(80, 200, 120),
                        i18n::t("common.running"),
                    );
                } else {
                    if ui.button(i18n::t("common.start")).clicked() {
                        actions.start = true;
                    }
                    ui.colored_label(egui::Color32::GRAY, i18n::t("common.stopped"));
                }

                ui.separator();

                if use_osc {
                    if ui
                        .button(i18n::t("row.test_packet"))
                        .on_hover_text(i18n::t("row.test_packet_hover"))
                        .clicked()
                    {
                        actions.test_packet = true;
                    }
                }

                let port_resp = ui.add_enabled(
                    use_osc,
                    egui::TextEdit::singleline(&mut entry.port_text).desired_width(56.0),
                );
                let port_resp = port_resp.on_hover_text(i18n::t("row.port_hover"));
                if port_resp.changed() {
                    if let Ok(p) = entry.port_text.trim().parse::<u16>() {
                        if p > 0 {
                            entry.config.port = p;
                            actions.changed = true;
                        }
                    }
                }
                if port_resp.lost_focus() {
                    entry.port_text = entry.config.port.to_string();
                }
                ui.label(i18n::t("row.port"));

                ui.add_enabled_ui(use_osc, |ui| {
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut entry.config.host).desired_width(110.0),
                        )
                        .changed()
                    {
                        actions.changed = true;
                    }
                    ui.label(i18n::t("row.host"));
                });

                if use_osc {
                    if ui
                        .checkbox(&mut entry.config.enabled, i18n::t("row.relay"))
                        .on_hover_text(i18n::t("row.relay_hover"))
                        .changed()
                    {
                        actions.changed = true;
                    }
                }

                if ui
                    .checkbox(&mut entry.config.use_osc, i18n::t("row.use_osc"))
                    .on_hover_text(i18n::t("row.use_osc_hover"))
                    .changed()
                {
                    actions.changed = true;
                }

                // The name field takes the space left over by the
                // head controls and everything placed above; the
                // placer has already subtracted both and the gaps
                // between them from the available width.
                let name_width = flexible_field_width(ui.available_width(), 120.0);
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.config.name)
                            .desired_width(name_width),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label(i18n::t("row.file"));

            // Same layout rule as the name row: the fixed controls
            // anchor right-to-left at their natural sizes and the
            // file field, added last, takes the width that remains.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.working_dir_text)
                            .desired_width(150.0)
                            .hint_text(i18n::t("args.hint_optional")),
                    )
                    .changed()
                {
                    let trimmed = entry.working_dir_text.trim();
                    entry.config.working_dir = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                    actions.changed = true;
                }
                ui.label(i18n::t("row.working_dir"));

                let args_resp = ui.add(
                    egui::TextEdit::singleline(&mut entry.config.args_template)
                        .desired_width(170.0)
                        .hint_text("{RcvIp} {RcvPort}"),
                );
                let args_resp = args_resp.on_hover_text(i18n::t("row.args_hover"));
                if args_resp.changed() {
                    actions.changed = true;
                }
                ui.label(i18n::t("row.args"));

                if ui
                    .button(i18n::t("common.browse"))
                    .on_hover_text(i18n::t("row.browse_hover"))
                    .clicked()
                {
                    if let Some(path) = pick_file_dialog() {
                        retarget_entry_file(entry, &path);
                        actions.changed = true;
                    }
                }

                let file_width = flexible_field_width(ui.available_width(), 140.0);
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.config.exe_path)
                            .desired_width(file_width)
                            .hint_text(i18n::t("row.file_hint")),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
            });
        });

        // Order and start-on-launch sit outside the Automation
        // subsection: ordering is list management and start-on-launch
        // is a startup setting, neither is an automation trigger.
        let mut move_up = false;
        let mut move_down = false;
        ui.horizontal(|ui| {
            ui.label(i18n::t("row.order"));
            if ui
                .add_enabled(can_move_up, egui::Button::new(i18n::t("row.up")))
                .on_hover_text(i18n::t("row.up_hover"))
                .clicked()
            {
                move_up = true;
            }
            if ui
                .add_enabled(can_move_down, egui::Button::new(i18n::t("row.down")))
                .on_hover_text(i18n::t("row.down_hover"))
                .clicked()
            {
                move_down = true;
            }
            ui.separator();
            if ui
                .checkbox(
                    &mut entry.config.start_on_launch,
                    i18n::t("row.start_on_launch"),
                )
                .on_hover_text(i18n::t("row.start_on_launch_hover"))
                .changed()
            {
                actions.changed = true;
            }
        });

        // The summary names the applied settings (the config);
        // unapplied draft edits get their own marker on the header
        // so they are visible while the section is collapsed.
        let summary = automation_summary(&entry.config);
        let automation_dirty = entry.automation_draft.differs_from(&entry.config);
        let mut header = if summary.is_empty() {
            // Just the feature's name while nothing is set yet;
            // the one-line explanation sits inside the section
            // (below) instead of stretching the header.
            i18n::t("row.auto_header_empty").to_string()
        } else {
            i18n::tf("row.auto_header", &[("summary", &summary)])
        };
        if automation_dirty {
            header.push_str(i18n::t("row.auto_unapplied"));
        }
        let mut apply_draft = false;
        let mut discard_draft = false;
        egui::CollapsingHeader::new(header)
            .id_salt((entry.id, "automation"))
            .default_open(false)
            .show(ui, |ui| {
                if summary.is_empty() {
                    ui.label(i18n::t("row.auto_note"));
                }
                egui::Grid::new((entry.id, "automation_grid"))
                    .num_columns(3)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("");
                        ui.label(i18n::t("row.on_connect"));
                        ui.label(i18n::t("row.on_disconnect"));
                        ui.end_row();

                        ui.label(i18n::t("row.hmd"));
                        trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_connect"),
                            &mut entry.automation_draft.on_hmd_connect,
                            &mut entry.automation_draft.on_hmd_connect_delay_secs,
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_disconnect"),
                            &mut entry.automation_draft.on_hmd_disconnect,
                            &mut entry.automation_draft.on_hmd_disconnect_delay_secs,
                        );
                        ui.end_row();

                        ui.label("SteamVR");
                        trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_start"),
                            &mut entry.automation_draft.on_steamvr_start,
                            &mut entry.automation_draft.on_steamvr_start_delay_secs,
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_stop"),
                            &mut entry.automation_draft.on_steamvr_stop,
                            &mut entry.automation_draft.on_steamvr_stop_delay_secs,
                        );
                        ui.end_row();

                        ui.label("VRChat");
                        trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_start"),
                            &mut entry.automation_draft.on_vrchat_start,
                            &mut entry.automation_draft.on_vrchat_start_delay_secs,
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_stop"),
                            &mut entry.automation_draft.on_vrchat_stop,
                            &mut entry.automation_draft.on_vrchat_stop_delay_secs,
                        );
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.label(i18n::t("row.conditions"));
                ui.label(i18n::t("row.conditions_note"));
                let mut remove_rule: Option<usize> = None;
                if !entry.automation_draft.conditions.is_empty() {
                    egui::Grid::new((entry.id, "conditions_grid"))
                        .num_columns(6)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            ui.label(i18n::t("row.hmd"));
                            ui.label("SteamVR");
                            ui.label("VRChat");
                            ui.label(i18n::t("row.action"));
                            ui.label(i18n::t("row.delay"));
                            ui.label("");
                            ui.end_row();
                            for idx in 0..entry.automation_draft.conditions.len() {
                                let rule_id = entry.automation_draft.conditions[idx].id.clone();
                                let rule = &mut entry.automation_draft.conditions[idx];
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_hmd", rule_id.clone()),
                                    &mut rule.hmd,
                                    i18n::t("common.connected"),
                                    i18n::t("row.req_disconnected"),
                                );
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_steamvr", rule_id.clone()),
                                    &mut rule.steamvr,
                                    i18n::t("common.running"),
                                    i18n::t("common.stopped"),
                                );
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_vrchat", rule_id.clone()),
                                    &mut rule.vrchat,
                                    i18n::t("common.running"),
                                    i18n::t("common.stopped"),
                                );
                                egui::ComboBox::from_id_salt((entry.id, "cond_action", rule_id))
                                    .selected_text(rule.action.label())
                                    .width(72.0)
                                    .show_ui(ui, |ui| {
                                        for option in [TriggerAction::Start, TriggerAction::Stop] {
                                            ui.selectable_value(
                                                &mut rule.action,
                                                option,
                                                option.label(),
                                            );
                                        }
                                    });
                                ui.add(
                                    egui::DragValue::new(&mut rule.delay_secs)
                                        .range(0..=3600)
                                        .speed(1.0),
                                )
                                .on_hover_text(i18n::t("row.condition_delay_hover"));
                                if ui.button(i18n::t("row.remove")).clicked() {
                                    remove_rule = Some(idx);
                                }
                                ui.end_row();
                            }
                        });
                }
                if let Some(idx) = remove_rule {
                    entry.automation_draft.conditions.remove(idx);
                }
                if ui.button(i18n::t("row.add_condition")).clicked() {
                    let id = config::fresh_rule_id(&entry.automation_draft.conditions);
                    entry.automation_draft.conditions.push(ConditionRule {
                        id,
                        action: TriggerAction::Start,
                        ..ConditionRule::default()
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(automation_dirty, egui::Button::new(i18n::t("row.apply")))
                        .on_hover_text(i18n::t("row.apply_hover"))
                        .clicked()
                    {
                        apply_draft = true;
                    }
                    if ui
                        .add_enabled(automation_dirty, egui::Button::new(i18n::t("row.discard")))
                        .on_hover_text(i18n::t("row.discard_hover"))
                        .clicked()
                    {
                        discard_draft = true;
                    }
                });
            });
        if apply_draft {
            entry.automation_draft.apply_to(&mut entry.config);
            actions.changed = true;
            actions.automation_applied = true;
        }
        if discard_draft {
            entry.automation_draft = AutomationDraft::from_config(&entry.config);
        }
        actions.move_up = move_up;
        actions.move_down = move_down;

        ui.horizontal(|ui| {
            ui.label(i18n::t("common.folder"));
            let mut selected = if !entry.config.folder.is_empty()
                && folders.iter().any(|f| f == &entry.config.folder)
            {
                entry.config.folder.clone()
            } else {
                String::new()
            };
            let selected_text = if selected.is_empty() {
                i18n::t("apps.ungrouped").to_string()
            } else {
                selected.clone()
            };
            let mut picked = false;
            egui::ComboBox::from_id_salt((entry.id, "folder"))
                .selected_text(selected_text)
                .width(140.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut selected, String::new(), i18n::t("apps.ungrouped"))
                        .changed()
                    {
                        picked = true;
                    }
                    for folder in folders {
                        if ui
                            .selectable_value(&mut selected, folder.clone(), folder.as_str())
                            .changed()
                        {
                            picked = true;
                        }
                    }
                });
            if picked {
                entry.config.folder = selected;
                actions.changed = true;
            }
        });
    });
    // While this row is the one being dragged, fade it toward the
    // panel background: the floating tile drawn by the caller is the
    // row in motion, and the dimmed original only marks where it
    // came from. Paint only; the row's hit-testing is unchanged.
    if let Some(payload) = egui::DragAndDrop::payload::<u64>(ui.ctx()) {
        if *payload == entry.id {
            let panel_fill = ui.visuals().panel_fill;
            let fade = egui::Color32::from_rgba_unmultiplied(
                panel_fill.r(),
                panel_fill.g(),
                panel_fill.b(),
                150,
            );
            ui.painter().rect_filled(
                inner.response.rect,
                ui.visuals().widgets.noninteractive.corner_radius,
                fade,
            );
        }
    }
    actions.rect = inner.response.rect;

    actions
}

fn trigger_combo_cell(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str),
    action: &mut TriggerAction,
    delay_secs: &mut u32,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .selected_text(action.label())
            .width(72.0)
            .show_ui(ui, |ui| {
                for option in [
                    TriggerAction::None,
                    TriggerAction::Start,
                    TriggerAction::Stop,
                ] {
                    if ui
                        .selectable_value(action, option, option.label())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
        // The delay only means something next to an action; with
        // None it stays in the config, hidden, and comes back if
        // an action is picked again.
        if *action != TriggerAction::None {
            ui.label(i18n::t("row.delay"));
            let resp = ui
                .add(egui::DragValue::new(delay_secs).range(0..=3600).speed(1.0))
                .on_hover_text(i18n::t("row.delay_hover"));
            if resp.changed() {
                changed = true;
            }
        }
    });
    changed
}

/// One source's requirement selector in a condition rule row:
/// Any, or the source's active / inactive state labels (Connected /
/// Disconnected for the HMD, Running / Stopped for the others).
fn requirement_combo(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str, String),
    value: &mut Requirement,
    active_label: &'static str,
    inactive_label: &'static str,
) -> bool {
    let mut changed = false;
    let selected = match value {
        Requirement::Any => i18n::t("row.req_any"),
        Requirement::MustBeActive => active_label,
        Requirement::MustBeInactive => inactive_label,
    };
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(selected)
        .width(104.0)
        .show_ui(ui, |ui| {
            for (option, label) in [
                (Requirement::Any, i18n::t("row.req_any")),
                (Requirement::MustBeActive, active_label),
                (Requirement::MustBeInactive, inactive_label),
            ] {
                if ui.selectable_value(value, option, label).changed() {
                    changed = true;
                }
            }
        });
    changed
}

/// Compact summary of the non-None trigger actions, shown in the
/// Automation header while the subsection is collapsed.
fn automation_summary(cfg: &DestinationConfig) -> String {
    let mut parts = Vec::new();
    for (label, action) in [
        (i18n::t("ctx.hmd_connect"), cfg.on_hmd_connect),
        (i18n::t("ctx.hmd_disconnect"), cfg.on_hmd_disconnect),
        (i18n::t("ctx.steamvr_start"), cfg.on_steamvr_start),
        (i18n::t("ctx.steamvr_stop"), cfg.on_steamvr_stop),
        (i18n::t("ctx.vrchat_start"), cfg.on_vrchat_start),
        (i18n::t("ctx.vrchat_exit"), cfg.on_vrchat_stop),
    ] {
        if action != TriggerAction::None {
            parts.push(format!("{label} {}", action.label()));
        }
    }
    for rule in &cfg.conditions {
        let armed = rule.action != TriggerAction::None
            && (rule.hmd != Requirement::Any
                || rule.steamvr != Requirement::Any
                || rule.vrchat != Requirement::Any);
        if armed {
            parts.push(format!(
                "{} {}",
                i18n::t("row.conditions"),
                rule.action.label()
            ));
        }
    }
    parts.join(", ")
}

/// Drop handling for one folder section while a grip drag is in progress.
/// Highlights the section when the pointer is over it and returns the
/// dragged destination id on the frame the pointer is released over it.
fn section_drop(ui: &egui::Ui, rect: egui::Rect, pointer_pos: Option<egui::Pos2>) -> Option<u64> {
    let payload = egui::DragAndDrop::payload::<u64>(ui.ctx())?;
    let pos = pointer_pos?;
    if !rect.contains(pos) {
        return None;
    }
    ui.painter().rect_stroke(
        rect,
        4.0_f32,
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 170, 255)),
        egui::StrokeKind::Middle,
    );
    if ui.ctx().input(|i| i.pointer.any_released()) {
        Some(*payload)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_texture_side_is_capped_without_exceeding_hardware_support() {
        let mut raw_input = egui::RawInput {
            max_texture_side: Some(16_384),
            ..Default::default()
        };
        cap_ui_texture_side(&mut raw_input);
        assert_eq!(raw_input.max_texture_side, Some(MAX_UI_TEXTURE_SIDE));

        raw_input.max_texture_side = Some(1024);
        cap_ui_texture_side(&mut raw_input);
        assert_eq!(raw_input.max_texture_side, Some(1024));

        raw_input.max_texture_side = None;
        cap_ui_texture_side(&mut raw_input);
        assert_eq!(raw_input.max_texture_side, Some(MAX_UI_TEXTURE_SIDE));
    }

    #[test]
    fn flexible_field_tiles_the_row_and_grows_with_it() {
        // The layout contract the app rows rely on: the fixed parts
        // (head + tail + the gaps between every part) take F points,
        // measured by egui's placer at run time, and the field placed
        // last sees the rest. For any fixed total F the parts must
        // tile the row exactly — no overlap, no slack — and the field
        // must grow one-for-one with the row. Below the minimum the
        // field clamps instead of shrinking further. The F values
        // span both rows with OSC on and off; the exact totals do not
        // matter, the contract must hold for all of them.
        for (fixed, min) in [(850.0_f32, 120.0_f32), (640.0, 120.0), (570.0, 140.0)] {
            for row in [880.0_f32, 960.0, 1200.0, 1600.0] {
                let field = flexible_field_width(row - fixed, min);
                if row - fixed >= min {
                    assert_eq!(fixed + field, row, "the parts must tile the row");
                    assert_eq!(
                        flexible_field_width(row + 200.0 - fixed, min) - field,
                        200.0,
                        "the field must grow one-for-one with the row"
                    );
                } else {
                    assert_eq!(field, min, "the field must clamp at its minimum");
                }
            }
        }
        // The clamp also covers a row narrower than the fixed parts.
        assert_eq!(flexible_field_width(-10.0, 120.0), 120.0);
    }

    #[test]
    fn close_only_hides_with_minimize_a_live_tray_and_no_exit_latch() {
        // The full truth table of the close decision: hiding is the
        // one combination that keeps the app running, and a latched
        // exit must win over it from every state.
        assert!(close_should_hide(true, true, false));
        assert!(!close_should_hide(true, true, true)); // tray Exit latched
        assert!(!close_should_hide(true, false, false)); // tray gone: no way back
        assert!(!close_should_hide(false, true, false)); // minimize off
        assert!(!close_should_hide(false, false, false));
        assert!(!close_should_hide(false, false, true));
        assert!(!close_should_hide(false, true, true));
        assert!(!close_should_hide(true, false, true));
    }

    #[test]
    fn exit_request_is_acted_on_once_until_latched() {
        assert!(should_act_on_exit_request(true, false));
        // Latched: later frames must not re-log or re-close.
        assert!(!should_act_on_exit_request(true, true));
        assert!(!should_act_on_exit_request(false, false));
        assert!(!should_act_on_exit_request(false, true));
    }

    #[test]
    fn app_name_from_path_uses_file_stem() {
        assert_eq!(
            app_name_from_path(Path::new("C:/tools/My Tool.exe")),
            "My Tool"
        );
        assert_eq!(app_name_from_path(Path::new("/opt/apps/run.py")), "run");
        assert_eq!(
            app_name_from_path(Path::new("archive.tar.gz")),
            "archive.tar"
        );
        // No extension: the whole file name is the stem.
        assert_eq!(app_name_from_path(Path::new("launcher")), "launcher");
        // Trailing dot: stem still wins.
        assert_eq!(app_name_from_path(Path::new("tool.")), "tool");
    }

    #[test]
    fn untouched_name_covers_defaults_and_current_file_stem() {
        assert!(name_is_untouched("", "C:/tools/foo.exe"));
        assert!(name_is_untouched("  ", "C:/tools/foo.exe"));
        assert!(name_is_untouched("App", "C:/tools/foo.exe"));
        assert!(name_is_untouched("Destination", "C:/tools/foo.exe"));
        // The name still matches the file it points at.
        assert!(name_is_untouched("foo", "C:/tools/foo.exe"));
        assert!(name_is_untouched("My Tool", "C:/tools/My Tool.exe"));
        // A name the user typed, or one matching a different file.
        assert!(!name_is_untouched("Custom", "C:/tools/foo.exe"));
        assert!(!name_is_untouched("foo", "C:/tools/bar.exe"));
        // No current file: a non-default name cannot be a file stem.
        assert!(!name_is_untouched("foo", ""));
    }

    #[test]
    fn retarget_renames_untouched_entry_and_keeps_custom_name() {
        let mut entry = DestinationEntry::from_config(
            1,
            DestinationConfig {
                name: "foo".to_string(),
                exe_path: "C:/tools/foo.exe".to_string(),
                ..Default::default()
            },
        );
        retarget_entry_file(&mut entry, Path::new("C:/other/bar.py"));
        assert_eq!(entry.config.exe_path, "C:/other/bar.py");
        assert_eq!(entry.config.name, "bar");

        let mut entry = DestinationEntry::from_config(
            2,
            DestinationConfig {
                name: "My Launcher".to_string(),
                exe_path: "C:/tools/foo.exe".to_string(),
                ..Default::default()
            },
        );
        retarget_entry_file(&mut entry, Path::new("C:/other/bar.py"));
        assert_eq!(entry.config.exe_path, "C:/other/bar.py");
        assert_eq!(entry.config.name, "My Launcher");
    }

    #[test]
    fn destination_from_file_sets_name_path_and_defaults() {
        let cfg = destination_from_file(Path::new("C:/tools/My Tool.exe"), 9007);
        assert_eq!(cfg.name, "My Tool");
        assert_eq!(cfg.exe_path, "C:/tools/My Tool.exe");
        assert_eq!(cfg.port, 9007);
        assert!(!cfg.use_osc);
    }

    #[test]
    fn download_failure_returns_to_the_offer_with_the_same_release() {
        let info = ReleaseInfo {
            version: "1.2.0".to_string(),
            installer_name: "VRCIgnition-Setup-1.2.0.exe".to_string(),
            installer_url: "https://example.invalid/dl".to_string(),
            installer_size: Some(42),
        };
        let state = after_download_failure(UpdateState::Downloading {
            info: info.clone(),
            done: 10,
            total: Some(42),
        });
        match state {
            UpdateState::Available(back) => {
                assert_eq!(back.version, info.version);
                assert_eq!(back.installer_name, info.installer_name);
                assert_eq!(back.installer_url, info.installer_url);
                assert_eq!(back.installer_size, info.installer_size);
            }
            _ => panic!("a failed download must return to the offer"),
        }
        // Outside a download there is nothing to restore.
        assert!(matches!(
            after_download_failure(UpdateState::Idle),
            UpdateState::Idle
        ));
        assert!(matches!(
            after_download_failure(UpdateState::Checking),
            UpdateState::Checking
        ));
    }

    #[test]
    fn points_at_local_host_matches_relay_skip_test() {
        let lan = std::net::Ipv4Addr::new(192, 168, 1, 10);
        assert!(points_at_local_host("127.0.0.1", lan));
        assert!(points_at_local_host("localhost", lan));
        assert!(points_at_local_host("LOCALHOST", lan));
        assert!(points_at_local_host("0.0.0.0", lan));
        assert!(points_at_local_host("::1", lan));
        assert!(points_at_local_host("[::1]", lan));
        assert!(points_at_local_host("192.168.1.10", lan));
        assert!(!points_at_local_host("192.168.1.20", lan));
        assert!(!points_at_local_host("example.com", lan));
    }

    #[test]
    fn automation_summary_lists_only_set_actions() {
        // The expected text is in the default locale (English):
        // the tests never init a language, so i18n resolves to
        // the fallback. The composition — which entries appear,
        // in which order, joined how — is what is tested here;
        // the wording itself is covered by the i18n tests.
        let mut cfg = DestinationConfig::default();
        assert_eq!(automation_summary(&cfg), "");
        cfg.on_hmd_connect = TriggerAction::Start;
        cfg.on_steamvr_stop = TriggerAction::Start;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start"
        );
        // Start on launch is not automation (it moved out of the
        // subsection in revision 41) and stays out of the summary.
        cfg.start_on_launch = true;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start"
        );
        cfg.on_vrchat_start = TriggerAction::Start;
        cfg.on_vrchat_stop = TriggerAction::Stop;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start, \
             Start VRChat Start, Exit VRChat Stop"
        );
    }

    #[test]
    fn automation_draft_detects_applies_and_discards() {
        let mut cfg = DestinationConfig::default();
        cfg.on_hmd_connect = TriggerAction::Start;
        cfg.on_hmd_connect_delay_secs = 30;
        cfg.conditions.push(ConditionRule {
            id: "rule-1".to_string(),
            action: TriggerAction::Stop,
            ..ConditionRule::default()
        });

        // A fresh draft mirrors the applied settings exactly.
        let mut draft = AutomationDraft::from_config(&cfg);
        assert!(!draft.differs_from(&cfg));

        // Editing any part of the draft — an event action, a
        // delay, the rule list — is detected, and the config is
        // untouched until the draft is applied.
        draft.on_steamvr_stop = TriggerAction::Start;
        assert!(draft.differs_from(&cfg));
        assert_eq!(cfg.on_steamvr_stop, TriggerAction::None);
        draft.conditions.clear();
        draft.apply_to(&mut cfg);
        assert_eq!(cfg.on_steamvr_stop, TriggerAction::Start);
        assert!(cfg.conditions.is_empty());
        assert!(!draft.differs_from(&cfg));

        // Discarding is rebuilding the draft from the config: the
        // applied values come back and nothing differs.
        draft.on_vrchat_start = TriggerAction::Stop;
        draft.on_vrchat_start_delay_secs = 5;
        assert!(draft.differs_from(&cfg));
        let draft = AutomationDraft::from_config(&cfg);
        assert!(!draft.differs_from(&cfg));
        assert_eq!(draft.on_vrchat_start, TriggerAction::None);
    }

    #[test]
    fn system_font_data_clone_borrows_the_same_static_buffer() {
        let data = system_font_data(vec![0, 1, 2, 3, 4]);
        let original_pointer = data.font.as_ptr();
        assert!(matches!(&data.font, std::borrow::Cow::Borrowed(_)));

        let cloned = data.clone();
        assert!(matches!(&cloned.font, std::borrow::Cow::Borrowed(_)));
        assert_eq!(cloned.font.as_ptr(), original_pointer);
    }

    #[test]
    fn system_font_definitions_register_only_one_font_for_both_families() {
        let Some(source) = system_font_source_logged(None) else {
            return;
        };
        let definitions = font_definitions_from_source(source);
        assert_eq!(definitions.font_data.len(), 1);
        assert!(definitions.font_data.contains_key("system_font"));
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Proportional),
            Some(&vec!["system_font".to_owned()])
        );
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Monospace),
            Some(&vec!["system_font".to_owned()])
        );
    }

    #[test]
    fn jp_font_candidates_start_with_meiryo() {
        let candidate = JP_FONT_CANDIDATES
            .first()
            .expect("the Japanese font candidate list is not empty");
        assert_eq!(candidate.path, r"C:\Windows\Fonts\meiryo.ttc");
        assert_eq!(candidate.index, 0);
    }

    #[test]
    fn jp_font_face_parses_with_full_width_kana_advance() {
        // Uses the same candidate list and face index as the app. Skips on
        // machines with none of the candidate fonts installed.
        let Some(source) = jp_font_source() else {
            return;
        };
        let font = ab_glyph::FontVec::try_from_vec_and_index(source.bytes, 0)
            .expect("the chosen Japanese font must parse");
        use ab_glyph::Font as _;
        let upem = font.units_per_em().expect("font has units per em");
        assert!(upem > 0.0);
        let glyph = font.glyph_id('あ');
        assert_ne!(glyph.0, 0, "font has a glyph for あ");
        assert_ne!(
            font.glyph_id('A').0,
            0,
            "font has a glyph for Latin UI text"
        );
        let ratio = font.h_advance_unscaled(glyph) / upem;
        assert!(
            (0.9..=1.1).contains(&ratio),
            "full-width kana advance should be about 1 em, got ratio {ratio}"
        );
    }

    #[test]
    fn jp_font_parses_rejects_a_corrupt_buffer() {
        // The adoption check the production path runs: bytes
        // that are not a font at all must not parse, at any face
        // index, so a corrupt candidate file is skipped instead
        // of reaching epaint.
        let garbage: Vec<u8> = (0..256).map(|i| (i * 37 % 251) as u8).collect();
        assert!(!jp_font_parses(&garbage, 0));
        assert!(!jp_font_parses(&garbage, 1));
        assert!(!jp_font_parses(&[], 0));
        // And a real candidate, when one is installed here,
        // parses — the check must not reject everything.
        if let Some(source) = jp_font_source() {
            assert!(jp_font_parses(&source.bytes, 0));
        }
    }

    #[test]
    fn jp_font_collection_is_repacked_as_a_valid_single_face() {
        let Some(source) = jp_font_source() else {
            return;
        };
        assert_ne!(source.bytes.get(..4), Some(b"ttcf".as_slice()));
        assert!(jp_font_parses(&source.bytes, 0));
        assert_eq!(sfnt_checksum(&source.bytes), 0xB1B0AFBA);
        if source.path.to_ascii_lowercase().ends_with(".ttc") {
            assert!(
                source.bytes.len() < source.original_size,
                "a TTC face should be smaller than its collection"
            );
        }
    }

    #[test]
    fn jp_font_collection_extraction_supports_nonzero_face_indices() {
        let Some(collection) = JP_FONT_CANDIDATES.iter().find_map(|candidate| {
            let bytes = std::fs::read(candidate.path).ok()?;
            (bytes.get(..4) == Some(b"ttcf".as_slice())
                && read_u32_be(&bytes, 8).is_some_and(|faces| faces > 1))
            .then_some(bytes)
        }) else {
            return;
        };
        let original = ab_glyph::FontVec::try_from_vec_and_index(collection.clone(), 1)
            .expect("the second collection face should parse");
        let extracted =
            jp_font_face_bytes(&collection, 1).expect("the second collection face should extract");
        assert_eq!(sfnt_checksum(&extracted), 0xB1B0AFBA);
        let standalone = ab_glyph::FontVec::try_from_vec_and_index(extracted, 0)
            .expect("the extracted second face should parse standalone");
        use ab_glyph::Font as _;
        let original_glyph = original.glyph_id('あ');
        let extracted_glyph = standalone.glyph_id('あ');
        assert_eq!(original_glyph, extracted_glyph);
        assert!(
            (original.h_advance_unscaled(original_glyph)
                - standalone.h_advance_unscaled(extracted_glyph))
            .abs()
                < 0.001
        );
    }

    #[test]
    fn jp_font_layout_gives_full_width_rows() {
        // Lays out five full-width kana through egui's own text layout and
        // checks the row comes out at about five em wide.
        let Some(source) = jp_font_source() else {
            return;
        };
        let definitions = font_definitions_from_source(source);
        let mut fonts = egui::epaint::text::Fonts::new(
            egui::epaint::text::TextOptions {
                max_texture_side: 1024,
                ..Default::default()
            },
            definitions,
        );
        let font_id = egui::FontId::proportional(14.0);
        assert!(fonts.has_glyphs(&font_id, "VRC & Ignition 日本語 123"));
        let galley = fonts.with_pixels_per_point(1.0).layout(
            "あああああ".to_owned(),
            font_id,
            egui::Color32::WHITE,
            1_000.0,
        );
        let width = galley.size().x;
        assert!(
            (60.0..=80.0).contains(&width),
            "five kana at 14 px should lay out near 70 px wide, got {width}"
        );
    }
}

/// Whether a destination host refers to this machine: a loopback or
/// unspecified address, "localhost", or this machine's LAN address.
/// Mirrors the relay loop's local-host test for the fallback skip.
fn points_at_local_host(host: &str, local_ip: std::net::Ipv4Addr) -> bool {
    use std::net::IpAddr;
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified() || ip == IpAddr::V4(local_ip),
        Err(_) => false,
    }
}

/// Display name for an app registered from a file: the file stem, or the
/// full file name when the stem is empty.
fn app_name_from_path(path: &Path) -> String {
    if let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stem.to_string();
    }
    if let Some(name) = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    "App".to_string()
}

/// Whether an entry's name was left as the software set it, rather
/// than typed by the user: empty, a default name ("App", or the
/// pre-revision-7 "Destination"), or the stem of the file the entry
/// currently points at. Untouched names follow the file when it is
/// replaced; a name the user chose is kept.
fn name_is_untouched(name: &str, current_exe_path: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name == "App" || name == "Destination" {
        return true;
    }
    !current_exe_path.is_empty() && name == app_name_from_path(Path::new(current_exe_path))
}

/// Points an entry at a new file (file drop or the Browse button),
/// renaming it after the new file when its name is untouched.
fn retarget_entry_file(entry: &mut DestinationEntry, path: &Path) {
    if name_is_untouched(&entry.config.name, &entry.config.exe_path) {
        entry.config.name = app_name_from_path(path);
    }
    entry.config.exe_path = path.to_string_lossy().to_string();
}

/// A new entry for a picked or dropped file, named after the file.
fn destination_from_file(path: &Path, port: u16) -> DestinationConfig {
    DestinationConfig {
        name: app_name_from_path(path),
        exe_path: path.to_string_lossy().to_string(),
        port,
        ..Default::default()
    }
}

/// Native open-file dialog (all files). Windows only; returns None on
/// other platforms and when the user cancels.
#[cfg(windows)]
fn pick_file_dialog() -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    let mut buffer = vec![0u16; 32768];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

#[cfg(not(windows))]
fn pick_file_dialog() -> Option<PathBuf> {
    None
}

/// Whether font bytes pass ab_glyph's preflight parser at the given face
/// index. epaint 0.34.3 uses skrifa instead, so this reduces obviously bad
/// candidates but does not guarantee that epaint will accept the font; its
/// face construction can still fail when the registered font is first used.
/// A system font candidate and its face index. Japanese candidates come
/// first; the Windows Japanese fonts ship as .ttc collections, so the index
/// is needed to select the face.
struct FontCandidate {
    path: &'static str,
    index: u32,
}

struct FontSource {
    bytes: Vec<u8>,
    path: &'static str,
    original_size: usize,
}

const JP_FONT_CANDIDATES: &[FontCandidate] = &[
    // Meiryo's kana fill the full em width and its strokes are heavier than
    // Yu Gothic's, so text stays legible at egui's small default sizes,
    // where Yu Gothic Medium renders thin and cramped (egui applies no hinting).
    FontCandidate {
        path: r"C:\Windows\Fonts\meiryo.ttc",
        index: 0,
    },
    // Keep the other Japanese fonts as fallbacks if Meiryo is unavailable.
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothM.ttc",
        index: 1,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothR.ttc",
        index: 1,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothM.ttc",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\BIZ-UDGothicR.ttc",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\msgothic.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
        index: 0,
    },
];

// Keep controls readable if no Japanese font is installed. Japanese glyph
// coverage still depends on one of the preferred candidates above.
const FALLBACK_FONT_CANDIDATES: &[FontCandidate] = &[
    FontCandidate {
        path: r"C:\Windows\Fonts\segoeui.ttf",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\arial.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        index: 0,
    },
];

fn jp_font_parses(bytes: &[u8], index: u32) -> bool {
    ab_glyph::FontRef::try_from_slice_and_index(bytes, index).is_ok()
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_be_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_be_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn write_u16_be(bytes: &mut [u8], offset: usize, value: u16) -> Option<()> {
    let end = offset.checked_add(2)?;
    bytes
        .get_mut(offset..end)?
        .copy_from_slice(&value.to_be_bytes());
    Some(())
}

fn write_u32_be(bytes: &mut [u8], offset: usize, value: u32) -> Option<()> {
    let end = offset.checked_add(4)?;
    bytes
        .get_mut(offset..end)?
        .copy_from_slice(&value.to_be_bytes());
    Some(())
}

/// Returns the selected face as an ordinary standalone SFNT font. TTC
/// table offsets are collection-relative, so handing the whole collection
/// to epaint keeps every face's tables resident. Repacking copies only this
/// face's tables and recalculates the SFNT checksums before registration.
fn jp_font_face_bytes(bytes: &[u8], index: u32) -> Option<Vec<u8>> {
    if bytes.get(..4) != Some(b"ttcf".as_slice()) {
        return (index == 0).then(|| bytes.to_vec());
    }

    const TTC_HEADER_LEN: usize = 12;
    const SFNT_HEADER_LEN: usize = 12;
    const SFNT_TABLE_RECORD_LEN: usize = 16;
    const CHECKSUM_MAGIC: u32 = 0xB1B0AFBA;

    let version = read_u32_be(bytes, 4)?;
    if version != 0x0001_0000 && version != 0x0002_0000 {
        return None;
    }
    let face_count = usize::try_from(read_u32_be(bytes, 8)?).ok()?;
    let face_index = usize::try_from(index).ok()?;
    if face_count == 0 || face_index >= face_count {
        return None;
    }
    let offset_entry = TTC_HEADER_LEN.checked_add(face_index.checked_mul(4)?)?;
    let sfnt_offset = usize::try_from(read_u32_be(bytes, offset_entry)?).ok()?;
    let sfnt_header_end = sfnt_offset.checked_add(SFNT_HEADER_LEN)?;
    let sfnt_header = bytes.get(sfnt_offset..sfnt_header_end)?;
    let table_count = usize::from(read_u16_be(sfnt_header, 4)?);
    if table_count == 0 {
        return None;
    }
    let source_directory_len = table_count.checked_mul(SFNT_TABLE_RECORD_LEN)?;
    let source_directory_start = sfnt_header_end;
    let source_directory_end = source_directory_start.checked_add(source_directory_len)?;
    let source_directory = bytes.get(source_directory_start..source_directory_end)?;

    struct Table<'a> {
        tag: [u8; 4],
        data: &'a [u8],
    }

    let mut tables = Vec::with_capacity(table_count);
    for record in source_directory.chunks_exact(SFNT_TABLE_RECORD_LEN) {
        let tag: [u8; 4] = record.get(..4)?.try_into().ok()?;
        // DSIG signatures are invalidated by rewriting the face's directory
        // and checksums; the signature table is optional and not used to
        // render glyphs, so omit it from the standalone font.
        if &tag == b"DSIG" {
            continue;
        }
        let table_offset = usize::try_from(read_u32_be(record, 8)?).ok()?;
        let table_len = usize::try_from(read_u32_be(record, 12)?).ok()?;
        let table_end = table_offset.checked_add(table_len)?;
        tables.push(Table {
            tag,
            data: bytes.get(table_offset..table_end)?,
        });
    }
    tables.sort_unstable_by_key(|table| table.tag);
    let head_index = tables.iter().position(|table| &table.tag == b"head")?;
    if tables[head_index].data.len() < 12 {
        return None;
    }

    let output_table_count = u16::try_from(tables.len()).ok()?;
    let output_directory_len = tables.len().checked_mul(SFNT_TABLE_RECORD_LEN)?;
    let output_data_start = SFNT_HEADER_LEN.checked_add(output_directory_len)?;
    let mut output = Vec::new();
    output.try_reserve_exact(output_data_start).ok()?;
    output.resize(output_data_start, 0);
    output.get_mut(..4)?.copy_from_slice(sfnt_header.get(..4)?);
    write_u16_be(&mut output, 4, output_table_count)?;

    let search_power = if tables.is_empty() {
        0
    } else {
        1usize << (usize::BITS - 1 - tables.len().leading_zeros())
    };
    write_u16_be(
        &mut output,
        6,
        u16::try_from(search_power.checked_mul(16)?).ok()?,
    )?;
    write_u16_be(
        &mut output,
        8,
        u16::try_from(search_power.trailing_zeros()).ok()?,
    )?;
    write_u16_be(
        &mut output,
        10,
        u16::try_from(
            tables
                .len()
                .checked_mul(16)?
                .checked_sub(search_power.checked_mul(16)?)?,
        )
        .ok()?,
    )?;

    let mut head_adjustment_offset = None;
    for (table_index, table) in tables.iter().enumerate() {
        while output.len() % 4 != 0 {
            output.push(0);
        }
        let table_offset = u32::try_from(output.len()).ok()?;
        let table_len = u32::try_from(table.data.len()).ok()?;
        let data_start = output.len();
        output.try_reserve(table.data.len()).ok()?;
        output.extend_from_slice(table.data);
        if table_index == head_index {
            let adjustment = data_start.checked_add(8)?;
            write_u32_be(&mut output, adjustment, 0)?;
            head_adjustment_offset = Some(adjustment);
        }
        let data_end = output.len();
        let record_offset =
            SFNT_HEADER_LEN.checked_add(table_index.checked_mul(SFNT_TABLE_RECORD_LEN)?)?;
        output
            .get_mut(record_offset..record_offset.checked_add(4)?)?
            .copy_from_slice(&table.tag);
        let table_checksum = sfnt_checksum(output.get(data_start..data_end)?);
        write_u32_be(&mut output, record_offset + 4, table_checksum)?;
        write_u32_be(&mut output, record_offset + 8, table_offset)?;
        write_u32_be(&mut output, record_offset + 12, table_len)?;
    }

    let head_adjustment_offset = head_adjustment_offset?;
    let adjustment = CHECKSUM_MAGIC.wrapping_sub(sfnt_checksum(&output));
    write_u32_be(&mut output, head_adjustment_offset, adjustment)?;
    (sfnt_checksum(&output) == CHECKSUM_MAGIC).then_some(output)
}

fn sfnt_checksum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// Reads the first installed Japanese font candidate that parses. Tests use
/// this Japanese-only list to verify glyph coverage.
#[cfg(test)]
fn jp_font_source() -> Option<FontSource> {
    jp_font_source_logged(None)
}

fn jp_font_source_logged(logger: Option<&Logger>) -> Option<FontSource> {
    font_source_from_candidates(JP_FONT_CANDIDATES, logger)
}

fn system_font_source_logged(logger: Option<&Logger>) -> Option<FontSource> {
    jp_font_source_logged(logger)
        .or_else(|| font_source_from_candidates(FALLBACK_FONT_CANDIDATES, logger))
}

fn font_source_from_candidates(
    candidates: &[FontCandidate],
    logger: Option<&Logger>,
) -> Option<FontSource> {
    for candidate in candidates {
        let Ok(source_bytes) = std::fs::read(candidate.path) else {
            continue;
        };
        let original_size = source_bytes.len();
        let Some(bytes) = jp_font_face_bytes(&source_bytes, candidate.index) else {
            if let Some(logger) = logger {
                logger.push(i18n::tf(
                    "log.font.candidate_skipped",
                    &[("path", candidate.path)],
                ));
            }
            continue;
        };
        if jp_font_parses(&bytes, 0) {
            return Some(FontSource {
                bytes,
                path: candidate.path,
                original_size,
            });
        }
        if let Some(logger) = logger {
            logger.push(i18n::tf(
                "log.font.candidate_skipped",
                &[("path", candidate.path)],
            ));
        }
    }
    None
}

fn system_font_definitions(logger: Option<&Logger>) -> Option<egui::FontDefinitions> {
    let source = system_font_source_logged(logger)?;
    if let Some(logger) = logger {
        let size = source.bytes.len().to_string();
        let original_size = source.original_size.to_string();
        logger.push(i18n::tf(
            "log.font.loaded",
            &[
                ("path", source.path),
                ("size", &size),
                ("original_size", &original_size),
            ],
        ));
    }
    Some(font_definitions_from_source(source))
}

fn font_definitions_from_source(source: FontSource) -> egui::FontDefinitions {
    let data = system_font_data(source.bytes);
    let mut fonts = egui::FontDefinitions::empty();
    fonts
        .font_data
        .insert("system_font".to_owned(), data.into());
    fonts.families.insert(
        egui::FontFamily::Proportional,
        vec!["system_font".to_owned()],
    );
    fonts
        .families
        .insert(egui::FontFamily::Monospace, vec!["system_font".to_owned()]);
    fonts
}

/// Keeps the extracted font bytes for the process lifetime as a borrowed
/// static slice, so epaint's FontData clones do not duplicate the allocation.
fn system_font_data(bytes: Vec<u8>) -> egui::FontData {
    egui::FontData::from_static(Box::leak(bytes.into_boxed_slice()))
}

fn setup_fonts(ctx: &egui::Context, logger: &Logger) {
    if let Some(fonts) = system_font_definitions(Some(logger)) {
        ctx.set_fonts(fonts);
    } else {
        logger.push(i18n::t("log.font.none").to_string());
    }
}
