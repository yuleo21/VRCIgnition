use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

mod destination_row;
mod theme;
mod top_panel;
mod update_flow;
mod vrchat_panel;

use self::destination_row::{section_drop, show_destination};
use self::theme::{card, invalid_field_color, status_color, status_label, Status};
use self::update_flow::{UpdateEvent, UpdateState};
use crate::fonts::setup_fonts;

use crate::app_state::{
    display_advertised_ip, effective_folder, format_missing_preset_ids, format_preset_app_id,
    history_key, index_after_removal, missing_preset_app_ids, move_destination_next_to,
    move_destination_to_folder, prune_profile_app_id, push_deleted, selected_entry_ids,
    set_default_profile, start_on_launch_ids, swap_destinations, toggle_profile_app_id,
    ConfigHistory, DeletedItem,
};
use crate::config::{
    self, AppConfig, ConditionRule, DestinationConfig, EventSetting, Requirement, TriggerAction,
    VrchatArgs, VrchatProfile,
};
use crate::exit_lifecycle::{decide_background_flow, BackgroundFlow};
use crate::i18n;
use crate::launcher::{vrchat_launch_origin, Launcher, VrchatLaunchOrigin, VrchatPortContext};
use crate::logger::Logger;
use crate::model::{AutomationDraft, DestinationEntry};
use crate::platform;
use crate::relay::{PortConflict, RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::tray::{TrayChannel, TrayIcon};
use crate::triggers::{TriggerScheduler, TriggerSource};
use crate::update::{format_byte_amount, ReleaseInfo};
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
    /// Full-width digits are first rewritten to ASCII in the
    /// buffers themselves, so the field shows what was accepted.
    fn sync_numbers(&mut self) {
        self.fps_text = crate::normalize_fullwidth_digits(&self.fps_text);
        self.profile_text = crate::normalize_fullwidth_digits(&self.profile_text);
        self.osc_in_text = crate::normalize_fullwidth_digits(&self.osc_in_text);
        self.osc_out_text = crate::normalize_fullwidth_digits(&self.osc_out_text);
        self.width_text = crate::normalize_fullwidth_digits(&self.width_text);
        self.height_text = crate::normalize_fullwidth_digits(&self.height_text);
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
/// unsigned number (full-width digits count; they are
/// normalized before parsing). Anything else — units, a
/// sign — does not parse and the field is ignored.
fn opt_u32_text_valid(text: &str) -> bool {
    let normalized = crate::normalize_fullwidth_digits(text);
    let trimmed = normalized.trim();
    trimmed.is_empty() || trimmed.parse::<u32>().is_ok()
}

/// A port field must hold a nonzero port number; anything else
/// keeps the last value instead of the typed one.
fn port_text_valid(text: &str) -> bool {
    crate::normalize_fullwidth_digits(text)
        .trim()
        .parse::<u16>()
        .is_ok_and(|p| p > 0)
}

/// What the end of a window means for the process, decided by
/// the close handling in logic() and read by main() once the
/// window is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseIntent {
    /// The process exits: the window's end runs the full
    /// shutdown.
    Exit,
    /// The window is destroyed and the same process keeps the
    /// runtime in a background phase (see run_background).
    Background,
}

/// How a background phase ended (see OscRelayApp::run_background).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundExit {
    /// The window was asked for: main() recreates it in this
    /// process.
    ShowWindow,
    /// An exit was requested: main() shuts the runtime down and
    /// the process ends.
    Quit,
}

pub struct OscRelayApp {
    config_path: PathBuf,
    // The saved settings, held as one AppConfig. Its destinations
    // list stays empty here: the live list is `destinations`
    // (entries carry runtime state), and config_snapshot fills
    // the saved list from the entries.
    config: AppConfig,
    listen_port_text: String,
    destinations: Vec<DestinationEntry>,
    next_id: u64,
    relay: RelayController,
    launcher: Launcher,
    watcher: HmdWatcher,
    // The watcher snapshot logic() took on its latest pass. ui()
    // renders from this copy rather than polling the watcher
    // again, so a painted frame shows exactly the state its
    // trigger evaluation acted on.
    frame_hmd_status: Arc<HmdStatus>,
    // The registered apps' ports, rebuilt only when a port or the
    // app set changes (refresh_cached_app_ports checks). Poll and
    // launch paths read this instead of rebuilding the list.
    cached_app_ports: Vec<u16>,
    // When logic() last ran its periodic poll_exits; the poll runs
    // at most every 250 ms there. The window-close path polls
    // immediately and does not consult this.
    last_poll_exits_at: Option<Instant>,
    last_hmd_connected: bool,
    last_steamvr_running: bool,
    logger: Logger,
    // The advertised address resolved from the override, cached.
    // Resolving the automatic address probes the routing table
    // through a UDP socket, and the panel renders every frame, so
    // the value is resolved at startup, when the override field
    // loses focus, and at relay start — never per frame. Only the
    // GUI warnings read it; the fallback start resolves fresh for
    // its own run.
    cached_advertised_ip: std::net::Ipv4Addr,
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
    allow_exit: bool,
    pending_conflict: Option<PortConflict>,
    fallback_ephemeral_port: Option<u16>,
    // The app rows whose Details sections are open: each row
    // toggles its own, and any number can be open at once.
    // Runtime state only. Never saved to config.json.
    expanded_destinations: HashSet<u64>,
    // The first-run guide: on when the session started with no
    // apps registered, off once the relay receives its first
    // packet. Runtime state only.
    guide_active: bool,
    // Cursor position while OS files are being dragged over the
    // window, in egui points. egui reports no position during a
    // Windows file drag (the source application owns it), so on
    // Windows this is read from Win32 each frame; elsewhere it
    // comes from PointerMoved events. It stays None only when no
    // position can be had at all, and then the drop overlay
    // falls back to showing. Runtime state only.
    drag_pointer_pos: Option<egui::Pos2>,
    // Screen y where the apps list starts, below the pane
    // header (title row, drop hint, folder and selection
    // rows). The drop overlay frame starts there so its top
    // edge does not cross the header text. Refreshed every
    // frame the section is drawn. Runtime state only.
    apps_list_top: f32,
    new_folder_text: String,
    // Runtime state for folder rename edit mode. Never saved to config.json.
    renaming_folder: Option<String>,
    rename_buffer: String,
    // When set, the config is written once this time is reached. Every
    // change pushes the deadline out, so typing does not save per key.
    save_deadline: Option<Instant>,
    // Recent deletions and their positions, for the undo button:
    // apps, launch presets and folders share one stack, newest
    // last, capped in app_state::push_deleted. Runtime state
    // only. Never saved to config.json.
    deleted_stack: Vec<DeletedItem>,
    // A deletion staged by a delete click, waiting for the
    // confirmation dialog's answer. Runtime state only.
    pending_delete: Option<PendingDelete>,
    // Undo/redo over config changes. The history starts on the
    // first frame, with that frame's config as its baseline; a
    // change commits once it settles (see the end of `ui`).
    // Runtime state only. Never saved to config.json.
    history: Option<ConfigHistory>,
    history_pending_key: String,
    history_pending_since: Option<Instant>,
    history_prev_focus: Option<egui::Id>,
    launch_actions_pending: bool,
    // Start-on-launch apps still waiting to be started. Drained one per
    // frame so a slow launch cannot stall the UI for the rest of them.
    pending_launch_ids: std::collections::VecDeque<u64>,
    // What the end of the current window means (see CloseIntent).
    // Defaults to Exit — and attach_window restores that default
    // for every new window — so a window that ends for any other
    // reason — an OS shutdown, an eframe failure — still takes
    // the full exit path. A close-to-background transition
    // intentionally leaves managed apps alive; ordinary Exit
    // still honors stop_apps_on_exit.
    close_intent: CloseIntent,
    // Whether the first window attach has run: the tray seeding
    // and the installer exit watcher happen there, once, because
    // both outlive any one window.
    first_attach_done: bool,
    // The window context the installer exit watcher may wake,
    // in a slot attach fills and a background transition clears
    // (see instance::ExitWatcherCtxSlot): the watcher thread
    // outlives every window, so a context it held outright
    // would keep the first window's allocations alive.
    exit_watcher_ctx: crate::instance::ExitWatcherCtxSlot,
    // Whether the startup update check still has to run. It runs
    // from the first window's frames (its events are polled
    // there), so a process that starts in a background phase
    // leaves this set until a window exists.
    update_check_pending: bool,
    // Set by shutdown_runtime: the cleanup runs once, whichever
    // phase ends the process.
    runtime_stopped: bool,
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
    // Whether the first-run tray notice balloon is still owed
    // (decided from the loaded config in new(); see
    // tray_notice_pending). Runtime-only: the persisted record
    // is config.tray_notice_shown.
    tray_notice_pending: bool,
    // When the current relay run started and how many packets had
    // been received by then; drives the one-time no-packets hint.
    relay_start_mark: Option<(Instant, u64)>,
    relay_rx_hint_done: bool,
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
    // The launcher path row's natural width, measured on an
    // earlier frame: the row is laid out in a strip at least
    // this wide (see show_vrchat_controls), so its
    // right-to-left layout never spills past the side column's
    // scroll origin when the divider squeezes the column.
    vrchat_path_natural_width: f32,
    last_vrchat_running: bool,
    // Delayed trigger actions (SPEC 2.4) waiting for their
    // deadline, and the clock they are scheduled against: the
    // scheduler takes plain Durations, and this instant is the
    // fixed point they count from. Runtime state only.
    trigger_scheduler: TriggerScheduler,
    started_at: Instant,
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
    balloon_shown_for: Option<String>,
    // When the log's Copy button was last pressed; the button
    // shows its confirmation label for a few seconds after.
    log_copied_at: Option<std::time::Instant>,
    // The side card column's current width in the two-column
    // layout. The first frame places it at the even split of
    // the window (see even_split_side_width); dragging the
    // column's divider updates it (read back from the panel
    // on every frame the panel is shown). Runtime state
    // only; never saved to config.json.
    side_column_width: f32,
    // Whether the first frame has placed side_column_width
    // at the even split yet; the field's value is not used
    // before that.
    side_column_placed: bool,
}

enum PendingProfileAction {
    New,
    Select(usize),
    SelectCustom,
    Launch(usize),
    Duplicate(usize),
    Delete(usize),
    SetDefault(usize),
    ClearDefault(usize),
    RenameStart(usize),
    RenameOk(usize),
}

enum PendingFolderAction {
    Rename { old: String, new: String },
    Delete(String),
    StartAll(String),
    StopAll(String),
}

/// A deletion staged by a delete click, waiting for the
/// confirmation dialog: the click alone deletes nothing, and
/// the dialog's Delete button runs the removal itself.
#[derive(Clone)]
enum PendingDelete {
    App(u64),
    Preset(usize, String),
    Folder(String),
}

/// Actions requested from the apps list and its header controls
/// during one frame, collected while the list is drawn and
/// applied by `ui` once the panels close.
#[derive(Default)]
struct AppsActions {
    start_idx: Option<usize>,
    stop_idx: Option<usize>,
    remove_idx: Option<usize>,
    move_up_swap: Option<(u64, u64)>,
    move_down_swap: Option<(u64, u64)>,
    test_idx: Option<usize>,
    undo: bool,
    redo: bool,
    folder_actions: Vec<PendingFolderAction>,
    pending_drop: Option<(u64, Option<String>)>,
    pending_reorder: Option<(u64, u64, bool)>,
    row_rects: Vec<(u64, egui::Rect)>,
    start_selected: bool,
    stop_selected: bool,
    select_all: bool,
    clear_selection: bool,
    cancel_rename: bool,
}

/// Splits a loaded config for startup: the startup fix-ups run
/// (profile app ids assigned, profile defaults normalized), the
/// destinations move out for the app to own as entries, and the
/// config itself is kept whole — every other field carries over
/// unchanged, so a field added to AppConfig cannot be dropped here.
/// The returned flag says whether the fix-ups changed anything
/// (new() then saves once at startup).
fn prepare_startup_config(mut config: AppConfig) -> (AppConfig, Vec<DestinationConfig>, bool) {
    let ids_assigned = config.assign_missing_ids();
    let use_osc_folded = config.fold_use_osc_into_enabled();
    // A hand-edited config can mark several profiles default;
    // only the first may stay default (the panel launches the
    // first, so keeping the rest would mislead).
    let defaults_normalized = config.normalize_profile_defaults();
    // The first-run tray notice is owed only to a genuinely fresh
    // config (see tray_notice_pending). A config that already has
    // apps registered is an existing user's: record the notice as
    // dealt with, so it never fires for them — not even if every
    // app is deleted later.
    let tray_notice_classified = !config.tray_notice_shown && !config.destinations.is_empty();
    if tray_notice_classified {
        config.tray_notice_shown = true;
    }
    let destinations = std::mem::take(&mut config.destinations);
    (
        config,
        destinations,
        ids_assigned > 0 || defaults_normalized || tray_notice_classified || use_osc_folded,
    )
}

impl OscRelayApp {
    /// Builds the runtime — config, relay, watcher, launcher —
    /// with no window: the window is a phase over this state, so
    /// its context is attached per window by attach_window.
    /// `log_to_file` is the --headless start: no window is
    /// guaranteed to ever open, so log lines also go to
    /// headless.log beside the config (the in-memory buffer
    /// still fills for the log panel if a window opens later).
    pub fn new(log_to_file: bool) -> Result<Self, String> {
        let logger = Logger::new();

        let loaded = config::load_config();
        if log_to_file {
            let log_path = loaded.path.with_file_name("headless.log");
            rotate_background_log_if_oversized(&log_path);
            // English on purpose: this error returns before i18n
            // is initialized and reaches only the terminal.
            logger
                .set_log_file(&log_path)
                .map_err(|err| format!("could not open log file {}: {err}", log_path.display()))?;
        }
        if let Some(warning) = &loaded.warning {
            logger.push(warning.clone());
        }

        // Profiles reference apps by id; configs written before
        // profiles existed have none, so assign them now and save
        // once at startup (the debounced save below).
        let config_needs_save = loaded.needs_save;
        let (config, startup_destinations, startup_fixups_changed) =
            prepare_startup_config(loaded.config);
        // Decided from the loaded config, before any app is added
        // this run: prepare_startup_config has already recorded
        // the notice as dealt with for an existing config.
        let notice_pending =
            tray_notice_pending(config.tray_notice_shown, !startup_destinations.is_empty());
        let detected_vrchat_exe = vrchat::detect_vrchat_exe(&config.vrchat.exe_path_override);
        let vrchat_override_missing = {
            let trimmed = config.vrchat.exe_path_override.trim();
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
        let ui_language = config.ui_language.clone();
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
        let cached_advertised_ip =
            crate::oscquery::resolve_advertised(&config.advertised_address_override).ip;

        // Keep the logon task pointing at this exe, and clear any
        // Run value an older version left. Done before the first
        // frame; it is a single task query (and a re-register only
        // when the exe moved), and failures only log.
        platform::reconcile_start_on_login(
            config.start_on_login,
            config.start_headless_on_login,
            &logger,
        );

        let mut next_id = 1_u64;
        let destinations: Vec<DestinationEntry> = startup_destinations
            .into_iter()
            .map(|cfg| {
                let id = next_id;
                next_id += 1;
                DestinationEntry::from_config(id, cfg)
            })
            .collect();

        let cached_app_ports: Vec<u16> = destinations.iter().map(|d| d.config.port).collect();
        let guide_active = destinations.is_empty();

        // No window context yet: the repaint targets are attached
        // with the first window (attach_window) and rebound on
        // every recreation.
        let relay = RelayController::new(logger.clone(), None);
        let targets: Vec<RelayTarget> = destinations
            .iter()
            .filter(|d| d.config.enabled)
            .map(DestinationEntry::to_relay_target)
            .collect();
        let synced_target_keys: Vec<(String, u16)> =
            targets.iter().map(|t| (t.host.clone(), t.port)).collect();
        relay.update_targets(targets);

        let watcher = HmdWatcher::start(config.watch_interval_ms, logger.clone(), None);

        let vrchat_editor = VrchatArgsEditor::from_args(config.vrchat.args.clone());
        let listen_port_text = config.listen_port.to_string();

        let mut app = Self {
            config_path: loaded.path,
            config,
            listen_port_text,
            destinations,
            next_id,
            relay,
            launcher: Launcher::default(),
            watcher,
            frame_hmd_status: Arc::new(HmdStatus::default()),
            cached_app_ports,
            last_poll_exits_at: None,
            last_hmd_connected: false,
            last_steamvr_running: false,
            logger,
            cached_advertised_ip,
            tray: None,
            tray_channel: Arc::new(TrayChannel::new()),
            allow_exit: false,
            pending_conflict: None,
            fallback_ephemeral_port: None,
            expanded_destinations: HashSet::new(),
            guide_active,
            drag_pointer_pos: None,
            apps_list_top: 0.0,
            new_folder_text: String::new(),
            renaming_folder: None,
            rename_buffer: String::new(),
            save_deadline: None,
            deleted_stack: Vec::new(),
            pending_delete: None,
            history: None,
            history_pending_key: String::new(),
            history_pending_since: None,
            history_prev_focus: None,
            launch_actions_pending: true,
            pending_launch_ids: std::collections::VecDeque::new(),
            close_intent: CloseIntent::Exit,
            first_attach_done: false,
            exit_watcher_ctx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            update_check_pending: true,
            runtime_stopped: false,
            pending_profile_start_ids: std::collections::VecDeque::new(),
            synced_target_keys,
            tray_notice_pending: notice_pending,
            relay_start_mark: None,
            relay_rx_hint_done: false,
            vrchat_editor,
            detected_vrchat_exe,
            vrchat_override_missing,
            vrchat_path_natural_width: 0.0,
            last_vrchat_running: false,
            trigger_scheduler: TriggerScheduler::new(),
            started_at: Instant::now(),
            selected_profile: None,
            profile_editor: None,
            renaming_profile: None,
            profile_rename_buffer: String::new(),
            update_state: UpdateState::Idle,
            update_rx: None,
            update_status: None,
            balloon_shown_for: None,
            log_copied_at: None,
            side_column_width: SIDE_COLUMN_MIN_WIDTH,
            side_column_placed: false,
        };

        if startup_fixups_changed || config_needs_save {
            app.mark_config_dirty();
        }

        if app.destinations.is_empty() {
            app.logger.push(i18n::t("log.app.no_apps"));
        }

        Ok(app)
    }

    /// Attaches a freshly created window's context, called by
    /// main() from the eframe creation closure every time the
    /// window is (re)created. The logger, relay and watcher
    /// repaint targets move to the new context and the fonts are
    /// installed into it. The tray and the installer exit watcher
    /// start at the first attach only: both outlive any one
    /// window. (A tray that already exists keeps the context it
    /// was spawned with until a background transition releases
    /// it — its repaint requests are only a best-effort wake
    /// beside the Win32 one; see tray.rs. A request that arrives
    /// while no window exists is also polled directly by the
    /// background loop, so the watcher starting here leaves no
    /// gap.)
    pub fn attach_window(&mut self, cc: &eframe::CreationContext<'_>) {
        // Every window starts from the default intent: the
        // previous window's close may have set Background, and
        // that decision belonged to that window's close alone.
        // Left standing, it would send this window's real exits
        // — a self-update hand-off, a tray Exit, a close with
        // minimize-to-tray off — into a background phase instead
        // of shutting down. logic() sets Background again when
        // this window's own close earns it.
        self.close_intent = CloseIntent::Exit;
        self.logger.set_egui_ctx(cc.egui_ctx.clone());
        // Fonts go in after the logger and the locale exist, so
        // a skipped (unparsable) candidate can be logged in the
        // user's language; nothing has painted yet at this point,
        // so the later set_fonts is not a visible one.
        setup_fonts(&cc.egui_ctx, &self.logger);
        self.relay.set_repaint_ctx(Some(cc.egui_ctx.clone()));
        self.watcher.set_repaint_ctx(Some(cc.egui_ctx.clone()));
        if let Ok(mut guard) = self.exit_watcher_ctx.lock() {
            *guard = Some(cc.egui_ctx.clone());
        }
        if !self.first_attach_done {
            self.first_attach_done = true;
            // Seed the tray channel's foreground history with the
            // window the user was on when the process started
            // (captured in main() before this window existed; see
            // tray.rs), so the first hide into the tray already
            // has a hand-off candidate.
            #[cfg(windows)]
            crate::tray::seed_startup_foreground(&self.tray_channel);
            // Setup asks a running install to exit through a named
            // event (see instance.rs); the watcher runs in every
            // configuration, tray or no tray, so the request
            // reaches the same exit path the tray menu uses. It
            // reads the context slot when the event fires, so no
            // window's context is captured for its lifetime.
            crate::instance::spawn_exit_request_watcher(
                Arc::clone(&self.tray_channel),
                Arc::clone(&self.exit_watcher_ctx),
                self.logger.clone(),
            );
        }
        if self.config.minimize_to_tray && self.tray.is_none() {
            self.tray = TrayIcon::spawn(
                Some(cc.egui_ctx.clone()),
                Arc::clone(&self.tray_channel),
                self.logger.clone(),
            );
            if self.tray.is_none() {
                self.logger.push(i18n::t("log.app.tray_icon_failed"));
            }
        } else if let Some(tray) = &self.tray {
            // A tray that already exists was spawned for a
            // background phase (a --headless start) and skipped
            // its foreground hook: tell it a window exists now,
            // so the hook is installed before any hide of this
            // window needs its hand-off history.
            tray.notify_window_available();
        }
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

    /// Starts the next queued start-on-launch app that is not already
    /// running. Each outcome is logged by the launcher. Returns true
    /// while more apps are still queued.
    fn start_next_launch_app(&mut self) -> bool {
        let Some(id) = self.pending_launch_ids.pop_front() else {
            return false;
        };
        if !self.launcher.is_running(id) {
            if let Some(entry) = self.destinations.iter().find(|d| d.id == id) {
                self.launcher.start(
                    entry.id,
                    &entry.config,
                    self.config.listen_port,
                    &self.logger,
                );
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
            let used = port == self.config.listen_port
                || self.destinations.iter().any(|d| d.config.port == port);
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
            .filter(|d| d.config.enabled)
            .map(|d| (d.config.host.clone(), d.config.port))
            .collect();
        if keys == self.synced_target_keys {
            return;
        }
        self.synced_target_keys = keys;
        let targets = self
            .destinations
            .iter()
            .filter(|d| d.config.enabled)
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
        let mut cfg = self.config.clone();
        if let (Some(idx), Some(editor)) = (self.selected_profile, &self.profile_editor) {
            if let Some(profile) = cfg.vrchat_profiles.get_mut(idx) {
                profile.args = editor.args.clone();
            }
        }
        for profile in &mut cfg.vrchat_profiles {
            profile
                .app_ids
                .retain(|id| self.destinations.iter().any(|d| &d.config.id == id));
        }
        cfg.destinations = self.destinations.iter().map(|d| d.config.clone()).collect();
        cfg.vrchat.args = self.vrchat_editor.args.clone();
        cfg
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
            // The saved VRChat settings are the editor's now;
            // keep the in-memory copy at what was saved, so the
            // launch-origin comparison (launch_vrchat_with's
            // callers) judges against the current saved settings,
            // not the ones loaded at startup.
            self.config.vrchat.args = self.vrchat_editor.args.clone();
        }
    }

    /// Runs a folder operation through AppConfig so the GUI and the tested
    /// helpers share one implementation. On success the folder list and the
    /// destinations' folder fields are written back.
    fn apply_folder_op(&mut self, op: impl FnOnce(&mut AppConfig) -> bool) -> bool {
        let mut cfg = self.config_snapshot();
        let ok = op(&mut cfg);
        self.config.folders = cfg.folders;
        if ok {
            for (entry, updated) in self.destinations.iter_mut().zip(cfg.destinations) {
                entry.config.folder = updated.folder;
            }
        }
        ok
    }

    /// The address the GUI's warnings work from: the override text
    /// itself when it parses as IPv4 (so an edit that has not lost
    /// focus yet still shows its own value), otherwise the cached
    /// resolution. Display only; the fallback start resolves fresh
    /// and logs an invalid override once.
    fn effective_advertised_ip(&self) -> std::net::Ipv4Addr {
        display_advertised_ip(
            &self.config.advertised_address_override,
            self.cached_advertised_ip,
        )
    }

    /// Re-resolves the cached advertised address. The refresh points
    /// are startup, the override field losing focus, a relay start,
    /// and a fallback start (which stores its own fresh resolution);
    /// resolving can probe the network, so it never runs per frame
    /// or per keystroke.
    fn refresh_advertised_ip(&mut self) {
        self.cached_advertised_ip =
            crate::oscquery::resolve_advertised(&self.config.advertised_address_override).ip;
    }

    fn destination_points_at_listen_port(
        &self,
        cfg: &DestinationConfig,
        local_ip: std::net::Ipv4Addr,
    ) -> bool {
        if !cfg.enabled || cfg.port != self.config.listen_port {
            return false;
        }
        // Same local-host test the relay loop applies when it skips
        // destinations in fallback mode, so the apps named in the
        // fallback warnings are exactly the apps that will be skipped.
        crate::relay::is_local_host(&cfg.host, local_ip)
    }

    /// New entries start with relay off, so a relay can be running
    /// with nothing to forward to. Say so once per start instead of
    /// leaving the user to guess why no app receives anything.
    fn log_no_relay_targets_hint(&self) {
        let has_targets =
            crate::relay::any_relay_targets(self.destinations.iter().map(|d| &d.config));
        if !has_targets {
            self.logger.push(i18n::t("log.app.no_targets"));
        }
    }

    fn start_relay_flow(&mut self) {
        self.refresh_advertised_ip();
        match self.relay.start(self.config.listen_port) {
            StartOutcome::Started => {
                self.pending_conflict = None;
                self.fallback_ephemeral_port = None;
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(i18n::t("log.app.port_held_by_other"));
                } else if self.config.auto_oscquery_fallback {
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
        let has_targets =
            crate::relay::any_relay_targets(self.destinations.iter().map(|d| &d.config));
        if crate::relay::start_auto_on_launch(
            &mut self.relay,
            self.config.listen_port,
            self.config.auto_oscquery_fallback,
            has_targets,
            &self.logger,
        ) {
            self.start_fallback_flow();
        }
    }

    fn start_fallback_flow(&mut self) {
        let resolved =
            crate::oscquery::resolve_advertised(&self.config.advertised_address_override);
        // The fallback start is one of the cache's refresh points:
        // store this fresh resolution so later warnings read the
        // address this run actually advertises.
        self.cached_advertised_ip = resolved.ip;
        if let Some(text) = &resolved.invalid {
            self.logger
                .push(i18n::tf("log.app.invalid_override", &[("text", text)]));
        }
        let advertised_ip = resolved.ip;
        match self.relay.start_fallback(
            self.config.listen_port,
            advertised_ip,
            resolved.is_override,
        ) {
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
                        &[
                            ("name", &name),
                            ("port", &self.config.listen_port.to_string()),
                        ],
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
        if let Some(path) = pick_file_dialog(self.tray_channel.main_hwnd.load(Ordering::SeqCst)) {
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
            let mut existing: Vec<&str> = self
                .destinations
                .iter()
                .map(|d| d.config.id.as_str())
                .collect();
            // The undo stack keeps its ids; do not hand one of those
            // ids to a new app, or a later undo would restore a
            // duplicate.
            for item in &self.deleted_stack {
                if let DeletedItem::App(snapshot, _) = item {
                    existing.push(snapshot.id.as_str());
                }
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
        self.detected_vrchat_exe = vrchat::detect_vrchat_exe(&self.config.vrchat.exe_path_override);
        let trimmed = self.config.vrchat.exe_path_override.trim();
        self.vrchat_override_missing = !trimmed.is_empty() && !Path::new(trimmed).is_file();
    }

    /// Launches VRChat with one argument setup, as one more
    /// instance: a launch is never skipped for a VRChat already
    /// running, whoever started it — each launch applies its own
    /// options to its own instance. The launcher defers the launch
    /// while the EAC bootstrapper is busy (see launcher.rs). A
    /// tracked launch uses the detected exe; when no exe was
    /// found, the steam:// protocol is used and the launch is not
    /// tracked. The origin records how the launch was set up —
    /// the preset it came from, or how its options compare to the
    /// saved settings — and is shown on the instance's panel row.
    fn launch_vrchat_with(&mut self, args: &VrchatArgs, origin: VrchatLaunchOrigin, context: &str) {
        // Redetect in case VRChat was installed or moved since the
        // last detection.
        self.refresh_vrchat_detection();
        match &self.detected_vrchat_exe {
            Some(exe) => {
                let exe_str = exe.to_string_lossy().to_string();
                let status = self.watcher.status();
                // The port facts for the instance's OSC port
                // allocation (SPEC 2.8): the panel-wide switches,
                // the relay listen port, and the registered apps'
                // ports.
                let ports = VrchatPortContext {
                    avoid_in_conflict: self.config.vrchat.osc_avoid_in_conflict,
                    avoid_out_conflict: self.config.vrchat.osc_avoid_out_conflict,
                    listen_port: self.config.listen_port,
                    app_ports: self.registered_app_ports(),
                };
                self.launcher.start_vrchat(
                    VRCHAT_ENTRY_ID,
                    &exe_str,
                    args,
                    &ports,
                    origin,
                    &status.vrchat_pids,
                    status.vrchat_launch_busy(),
                    &self.logger,
                );
            }
            None => {
                let arg_vec = vrchat::build_vrchat_args(args);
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

    /// Rebuilds the cached app-port list when a port or the app
    /// set changed since it was built. The check is a plain
    /// comparison, so port edits made in the app rows (which write
    /// the config directly) are picked up without a change hook.
    fn refresh_cached_app_ports(&mut self) {
        let stale = self.cached_app_ports.len() != self.destinations.len()
            || self
                .destinations
                .iter()
                .zip(self.cached_app_ports.iter())
                .any(|(d, cached)| d.config.port != *cached);
        if stale {
            self.cached_app_ports = self.destinations.iter().map(|d| d.config.port).collect();
        }
    }

    /// The ports the config assigns to the registered apps, as
    /// the VRChat port allocation judges them (SPEC 2.8).
    fn registered_app_ports(&mut self) -> Vec<u16> {
        self.refresh_cached_app_ports();
        self.cached_app_ports.clone()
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
        let Some(profile) = self.config.vrchat_profiles.get(idx).cloned() else {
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
        let existing_ids: Vec<&str> = self
            .destinations
            .iter()
            .map(|d| d.config.id.as_str())
            .collect();
        let missing = missing_preset_app_ids(&profile.app_ids, &existing_ids);
        if !missing.is_empty() {
            // When a missing id is an app the undo stack holds, name
            // it: the id alone cannot be traced back to an app that
            // is no longer on screen.
            self.logger.push(i18n::tf(
                "log.app.preset_missing",
                &[
                    ("context", &context),
                    ("count", &missing.len().to_string()),
                    (
                        "ids",
                        &format_missing_preset_ids(&missing, &self.deleted_stack),
                    ),
                ],
            ));
        }
        for app_id in &profile.app_ids {
            if let Some(entry) = self.destinations.iter().find(|d| &d.config.id == app_id) {
                self.pending_profile_start_ids
                    .push_back((entry.config.id.clone(), context.clone()));
            }
        }
        // A preset launch is recorded under its preset's name, so
        // the instance's panel row names the setup it runs with.
        let origin = vrchat_launch_origin(Some(&profile.name), &args, &self.config.vrchat.args);
        self.launch_vrchat_with(&args, origin, &context);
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
            // letting the start vanish silently; when the undo stack
            // holds that app, name it as well. The rendering is
            // shared with the missing start-set log through
            // format_preset_app_id.
            let hint = format_preset_app_id(&app_id, &self.deleted_stack);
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
                    &[("n", &(self.config.vrchat_profiles.len() + 1).to_string())],
                );
                // Copy the setup selected in the VRChat card:
                // a preset's options and companion apps, or the
                // custom options.
                let (args, app_ids) = match self.selected_profile {
                    Some(idx) => {
                        let profile = &self.config.vrchat_profiles[idx];
                        let args = self
                            .profile_editor
                            .as_ref()
                            .map(|editor| editor.args.clone())
                            .unwrap_or_else(|| profile.args.clone());
                        (args, profile.app_ids.clone())
                    }
                    None => (self.vrchat_editor.args.clone(), Vec::new()),
                };
                self.config.vrchat_profiles.push(VrchatProfile {
                    name,
                    args,
                    app_ids,
                    is_default: false,
                });
                let idx = self.config.vrchat_profiles.len() - 1;
                self.select_profile(Some(idx));
                self.mark_config_dirty();
            }
            PendingProfileAction::SelectCustom => {
                self.select_profile(None);
            }
            PendingProfileAction::Select(idx) => {
                self.select_profile(Some(idx));
            }
            PendingProfileAction::Launch(idx) => {
                self.launch_profile(idx);
            }
            PendingProfileAction::Duplicate(idx) => {
                if let Some(mut copy) = self.config.vrchat_profiles.get(idx).cloned() {
                    // The editor holds the selected profile's live args.
                    if self.selected_profile == Some(idx) {
                        if let Some(editor) = &self.profile_editor {
                            copy.args = editor.args.clone();
                        }
                    }
                    copy.name = i18n::tf("preset.copy_suffix", &[("name", &copy.name)]);
                    copy.is_default = false;
                    self.config.vrchat_profiles.push(copy);
                    let new_idx = self.config.vrchat_profiles.len() - 1;
                    self.select_profile(Some(new_idx));
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::Delete(idx) => {
                // The click only stages the deletion; the
                // confirmation dialog runs it (see delete_preset_now).
                if let Some(profile) = self.config.vrchat_profiles.get(idx) {
                    self.pending_delete = Some(PendingDelete::Preset(idx, profile.name.clone()));
                }
            }
            PendingProfileAction::SetDefault(idx) => {
                if set_default_profile(&mut self.config.vrchat_profiles, Some(idx)) {
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::ClearDefault(idx) => {
                // Only the preset that currently holds the flag
                // can give it up: a stale action must not wipe a
                // default another preset took in the meantime.
                // With no flag set anywhere, launches fall back
                // to the saved default settings, as they did
                // before any default was chosen.
                if self
                    .config
                    .vrchat_profiles
                    .get(idx)
                    .is_some_and(|p| p.is_default)
                    && set_default_profile(&mut self.config.vrchat_profiles, None)
                {
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::RenameStart(idx) => {
                if let Some(profile) = self.config.vrchat_profiles.get(idx) {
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
                } else if let Some(profile) = self.config.vrchat_profiles.get_mut(idx) {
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
            if let Some(profile) = self.config.vrchat_profiles.get_mut(old) {
                profile.args = editor.args.clone();
            }
        }
        self.selected_profile = idx;
        self.profile_editor = idx
            .and_then(|i| self.config.vrchat_profiles.get(i))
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
        move_up_swap: &mut Option<(u64, u64)>,
        move_down_swap: &mut Option<(u64, u64)>,
        test_idx: &mut Option<usize>,
        row_rects: &mut Vec<(u64, egui::Rect)>,
    ) {
        for (pos, &idx) in idxs.iter().enumerate() {
            let entry_id = self.destinations[idx].id;
            let is_proc_running = self.launcher.is_running(entry_id);
            let is_proc_elevated = is_proc_running && self.launcher.is_elevated(entry_id);
            // Reorder acts within the visible section: with folders,
            // a section's neighbors are not the flat list's neighbors,
            // and swapping those changed nothing on screen.
            let can_move_up = pos > 0;
            let can_move_down = pos + 1 < idxs.len();
            let owner_hwnd = self.tray_channel.main_hwnd.load(Ordering::SeqCst);
            let details_open = self.expanded_destinations.contains(&entry_id);
            let entry = &mut self.destinations[idx];
            let actions = show_destination(
                ui,
                entry,
                &self.config.folders,
                is_proc_running,
                is_proc_elevated,
                can_move_up,
                can_move_down,
                owner_hwnd,
                details_open,
            );
            row_rects.push((entry_id, actions.rect));
            if actions.details_toggled {
                // Each row's Details toggles on its own; other
                // rows stay as they are.
                if !self.expanded_destinations.remove(&entry_id) {
                    self.expanded_destinations.insert(entry_id);
                }
            }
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
                *move_up_swap = Some((entry_id, self.destinations[idxs[pos - 1]].id));
            }
            if actions.move_down {
                *move_down_swap = Some((entry_id, self.destinations[idxs[pos + 1]].id));
            }
            if actions.test_packet {
                *test_idx = Some(idx);
            }
            ui.add_space(4.0);
        }
    }

    /// The label for the deletion undo button, or None while
    /// nothing is restorable. With more than one deletion
    /// stacked, the label carries the count still restorable.
    /// Runs an app deletion the confirmation dialog approved.
    fn delete_app_now(&mut self, entry_id: u64, config_dirty: &mut bool) {
        let Some(idx) = self.destinations.iter().position(|d| d.id == entry_id) else {
            return;
        };
        let entry = self.destinations.remove(idx);
        self.expanded_destinations.remove(&entry.id);
        self.trigger_scheduler.cancel_app(entry.id);
        if self.launcher.is_running(entry.id) {
            self.launcher
                .stop(entry.id, &entry.config.name, &self.logger);
        }
        // Keep the deleted app on the undo stack so "Undo delete"
        // can restore it. The stack is capped; when a push drops
        // the oldest entry, that app can no longer be restored,
        // so its profile references end here, in the runtime
        // lists too. Without this they would linger until the
        // next save pruned them, and a new app handed the freed
        // id in between would silently join the dropped app's
        // presets.
        if let Some(DeletedItem::App(evicted, _)) = push_deleted(
            &mut self.deleted_stack,
            DeletedItem::App(entry.config.clone(), idx),
        ) {
            prune_profile_app_id(&mut self.config.vrchat_profiles, &evicted.id);
        }
        *config_dirty = true;
    }

    /// Runs a launch-preset deletion the confirmation dialog
    /// approved.
    fn delete_preset_now(&mut self, idx: usize) {
        if idx < self.config.vrchat_profiles.len() {
            // Sync the editor into the selected profile while
            // the indexes are still valid, then remove and
            // rebuild the selection without another write-back
            // (indexes shift in the removal).
            if let (Some(sel), Some(editor)) = (self.selected_profile, &self.profile_editor) {
                if let Some(profile) = self.config.vrchat_profiles.get_mut(sel) {
                    profile.args = editor.args.clone();
                }
            }
            let removed = self.config.vrchat_profiles.remove(idx);
            self.logger.push(i18n::tf(
                "log.app.preset_deleted",
                &[("name", &removed.name)],
            ));
            // The deletion joins the shared undo stack; an
            // eviction here prunes nothing (only an evicted
            // app loses its profile references, in the app
            // delete path).
            let _ = push_deleted(&mut self.deleted_stack, DeletedItem::Preset(removed, idx));
            self.selected_profile = index_after_removal(self.selected_profile, idx);
            // The rename target shifts with the list too:
            // without this, deleting an earlier preset while
            // renaming a later one renames the wrong preset.
            self.renaming_profile = index_after_removal(self.renaming_profile, idx);
            self.profile_editor = self
                .selected_profile
                .and_then(|i| self.config.vrchat_profiles.get(i))
                .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
            self.mark_config_dirty();
        }
    }

    /// Runs a folder deletion the confirmation dialog approved.
    fn delete_folder_now(&mut self, name: String, config_dirty: &mut bool) {
        // Snapshot the folder's position and members
        // before the removal clears them, for the undo
        // stack.
        let folder_index = self.config.folders.iter().position(|f| f == &name);
        let member_ids: Vec<String> = self
            .destinations
            .iter()
            .filter(|d| d.config.folder == name)
            .map(|d| d.config.id.clone())
            .collect();
        if self.apply_folder_op(|cfg| cfg.remove_folder(&name)) {
            if self.renaming_folder.as_deref() == Some(name.as_str()) {
                self.renaming_folder = None;
            }
            if let Some(index) = folder_index {
                let _ = push_deleted(
                    &mut self.deleted_stack,
                    DeletedItem::Folder(name, index, member_ids),
                );
            }
            *config_dirty = true;
        }
    }

    /// Runs the staged deletion the confirmation dialog approved.
    fn run_pending_delete(&mut self, pending: PendingDelete, config_dirty: &mut bool) {
        match pending {
            PendingDelete::App(id) => self.delete_app_now(id, config_dirty),
            PendingDelete::Preset(idx, name) => {
                // The list may have shifted since the click: the
                // staged index counts only while the name there
                // still matches, otherwise the name decides.
                let idx = if self
                    .config
                    .vrchat_profiles
                    .get(idx)
                    .is_some_and(|p| p.name == name)
                {
                    Some(idx)
                } else {
                    self.config
                        .vrchat_profiles
                        .iter()
                        .position(|p| p.name == name)
                };
                if let Some(idx) = idx {
                    self.delete_preset_now(idx);
                }
            }
            PendingDelete::Folder(name) => self.delete_folder_now(name, config_dirty),
        }
    }

    /// Whether the Undo button can act: a committed step back
    /// exists, or a change is still waiting to commit (an undo
    /// captures it first, then steps over it).
    fn can_undo(&self) -> bool {
        self.history_pending_since.is_some() || self.history.as_ref().is_some_and(|h| h.can_undo())
    }

    fn can_redo(&self) -> bool {
        self.history.as_ref().is_some_and(|h| h.can_redo())
    }

    /// Ctrl+Z and the Undo button: capture a change that has not
    /// committed yet as the newest history entry, then step back
    /// over it.
    fn perform_undo(&mut self) {
        let current = self.config_snapshot();
        let restored = match &mut self.history {
            Some(history) => {
                history.commit(current.clone());
                history.undo(current)
            }
            None => None,
        };
        if let Some(restored) = restored {
            self.history_pending_since = None;
            self.apply_history_config(restored);
            self.logger.push(i18n::t("log.history.undo"));
        }
    }

    /// Ctrl+Y / Ctrl+Shift+Z and the Redo button, the mirror of
    /// perform_undo.
    fn perform_redo(&mut self) {
        let current = self.config_snapshot();
        let restored = match &mut self.history {
            Some(history) => {
                history.commit(current.clone());
                history.redo(current)
            }
            None => None,
        };
        if let Some(restored) = restored {
            self.history_pending_since = None;
            self.apply_history_config(restored);
            self.logger.push(i18n::t("log.history.redo"));
        }
    }

    /// Makes a restored config the live state: the entries are
    /// rebuilt from it, the editors follow it, and the outside
    /// effects a setting carries (the logon task, the UI
    /// language) are re-applied. Bookkeeping fields are not part
    /// of the history and keep their live values.
    fn apply_history_config(&mut self, mut cfg: AppConfig) {
        cfg.last_update_check_unix = self.config.last_update_check_unix;
        cfg.last_update_check_failed_unix = self.config.last_update_check_failed_unix;
        cfg.dismissed_update_version = self.config.dismissed_update_version.clone();
        cfg.remind_update_next_launch = self.config.remind_update_next_launch;
        cfg.tray_notice_shown = self.config.tray_notice_shown;
        cfg.tray_close_default_migrated = self.config.tray_close_default_migrated;
        let language_before = self.config.ui_language.clone();
        let login_before = (
            self.config.start_on_login,
            self.config.start_headless_on_login,
        );
        let restored_destinations = std::mem::take(&mut cfg.destinations);
        self.config = cfg;
        self.rebuild_destinations(restored_destinations);
        self.vrchat_editor = VrchatArgsEditor::from_args(self.config.vrchat.args.clone());
        if self
            .selected_profile
            .is_some_and(|i| i >= self.config.vrchat_profiles.len())
        {
            self.selected_profile = None;
        }
        if self
            .renaming_profile
            .is_some_and(|i| i >= self.config.vrchat_profiles.len())
        {
            self.renaming_profile = None;
        }
        if self
            .renaming_folder
            .as_ref()
            .is_some_and(|name| !self.config.folders.contains(name))
        {
            self.renaming_folder = None;
        }
        self.profile_editor = self
            .selected_profile
            .and_then(|i| self.config.vrchat_profiles.get(i))
            .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
        if self.config.ui_language != language_before {
            let stored = self.config.ui_language.as_str();
            let resolved = i18n::resolve_language(
                if stored.is_empty() {
                    None
                } else {
                    Some(stored)
                },
                None,
                platform::os_is_japanese(),
            );
            i18n::set_language(resolved);
        }
        if (
            self.config.start_on_login,
            self.config.start_headless_on_login,
        ) != login_before
        {
            platform::reconcile_start_on_login(
                self.config.start_on_login,
                self.config.start_headless_on_login,
                &self.logger,
            );
        }
        self.refresh_cached_app_ports();
        self.sync_relay_targets();
        self.mark_config_dirty();
    }

    /// Rebuilds the app entries from a restored config's
    /// destination list. An app that is still there keeps its
    /// runtime id (and with it its running-process tracking, its
    /// selection and its open Details); a restored app gets a
    /// fresh id; an app the restore removes is stopped first,
    /// the way a deletion stops it.
    fn rebuild_destinations(&mut self, restored: Vec<DestinationConfig>) {
        let mut old: Vec<DestinationEntry> = std::mem::take(&mut self.destinations);
        let mut rebuilt = Vec::with_capacity(restored.len());
        for cfg in restored {
            if let Some(pos) = old.iter().position(|d| d.config.id == cfg.id) {
                let old_entry = old.remove(pos);
                let mut entry = DestinationEntry::from_config(old_entry.id, cfg);
                entry.selected = old_entry.selected;
                rebuilt.push(entry);
            } else {
                let id = self.alloc_id();
                rebuilt.push(DestinationEntry::from_config(id, cfg));
            }
        }
        for entry in old {
            self.expanded_destinations.remove(&entry.id);
            self.trigger_scheduler.cancel_app(entry.id);
            if self.launcher.is_running(entry.id) {
                self.launcher
                    .stop(entry.id, &entry.config.name, &self.logger);
            }
        }
        self.destinations = rebuilt;
    }

    /// Paint the drop overlay over the apps pane while OS files are
    /// dragged over it: the whole pane darkened edge to edge, a
    /// dashed rounded rectangle inset from the pane edges, a plus
    /// in the center. Paint only, on a foreground layer, so it
    /// never takes input. hovered_files holds OS file drags only,
    /// so internal row drags (reorder, folder move) never show it.
    /// The dashed frame drawn inside the apps pane: inset
    /// 12 px from the sides and bottom, and starting below
    /// the pane header so the top edge does not cross the
    /// header text. When the header is scrolled out of view
    /// the plain 12 px top inset applies again.
    fn drop_frame_rect(pane: egui::Rect, list_top: f32) -> egui::Rect {
        let mut rect = pane.shrink(12.0);
        rect.min.y = rect.min.y.max(list_top + 4.0);
        rect
    }

    fn paint_drop_overlay(ctx: &egui::Context, pane: egui::Rect, list_top: f32) {
        if !pane.is_positive() {
            return;
        }
        let rect = Self::drop_frame_rect(pane, list_top);
        if !rect.is_positive() {
            return;
        }
        let radius = 16.0_f32.min(rect.width() / 2.0).min(rect.height() / 2.0);
        let accent = Status::Accent.color(ctx.theme() == egui::Theme::Dark);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop_overlay"),
        ));
        painter.rect_filled(pane, 0.0, egui::Color32::from_black_alpha(120));
        // Rounded-rectangle outline as a point path for the dashes:
        // straight runs joined by quarter arcs.
        let mut path = Vec::with_capacity(72);
        let corners = [
            (rect.right() - radius, rect.top() + radius, -90.0_f32),
            (rect.right() - radius, rect.bottom() - radius, 0.0),
            (rect.left() + radius, rect.bottom() - radius, 90.0),
            (rect.left() + radius, rect.top() + radius, 180.0),
        ];
        for (cx, cy, start) in corners {
            for i in 0..=8 {
                let a = (start + i as f32 * 11.25).to_radians();
                path.push(egui::pos2(cx + radius * a.cos(), cy + radius * a.sin()));
            }
        }
        path.push(path[0]);
        painter.extend(egui::Shape::dashed_line(
            &path,
            egui::Stroke::new(2.5_f32, accent),
            16.0,
            10.0,
        ));
        // Plus sign: two filled bars with fully rounded ends, so
        // the edges stay crisp without looking squared off.
        let c = rect.center();
        let arm = 44.0_f32.min(rect.width() / 4.0).min(rect.height() / 4.0);
        let half = 4.0_f32;
        let corner = half;
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(c.x - arm, c.y - half),
                egui::pos2(c.x + arm, c.y + half),
            ),
            corner,
            accent,
        );
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(c.x - half, c.y - arm),
                egui::pos2(c.x + half, c.y + arm),
            ),
            corner,
            accent,
        );
    }

    /// The apps list with its header controls: the title row,
    /// the folder creation row, the selection buttons, the
    /// folder sections and rows, and the drag follow-up. Drawn
    /// in the main area on the right of the two-column layout;
    /// the requested actions are collected in `acts` and
    /// applied by `ui` after the panels close.
    #[allow(clippy::too_many_arguments)]
    fn show_apps_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        pointer_pos: Option<egui::Pos2>,
        is_hovering_files: bool,
        config_dirty: &mut bool,
        acts: &mut AppsActions,
    ) {
        ui.horizontal(|ui| {
            ui.strong(i18n::t("apps.title"));
            if ui.button(i18n::t("apps.add")).clicked() {
                self.add_app_from_dialog();
            }
            let undo_button = ui
                .add_enabled(self.can_undo(), egui::Button::new(i18n::t("apps.undo")))
                .on_hover_text(i18n::t("apps.undo_hover"))
                .on_disabled_hover_text(i18n::t("apps.undo_none"));
            if undo_button.clicked() {
                acts.undo = true;
            }
            let redo_button = ui
                .add_enabled(self.can_redo(), egui::Button::new(i18n::t("apps.redo")))
                .on_hover_text(i18n::t("apps.redo_hover"))
                .on_disabled_hover_text(i18n::t("apps.redo_none"));
            if redo_button.clicked() {
                acts.redo = true;
            }
        });
        // The drop hint is a full sentence; it gets its own line
        // under the title row instead of stretching that row.
        if is_hovering_files {
            ui.colored_label(status_color(ui, Status::Accent), i18n::t("apps.drop_hint"));
        } else {
            ui.label(egui::RichText::new(i18n::t("apps.drop_hint")).weak());
        }
        // With no apps registered, the folder and selection
        // controls have nothing to act on; only the title row
        // (Add) and the drop hint above stay.
        if !self.destinations.is_empty() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_folder_text)
                        .desired_width(120.0)
                        .hint_text(i18n::t("apps.folder_name_hint")),
                );
                if ui.button(i18n::t("apps.create_folder")).clicked() {
                    let name = self.new_folder_text.trim().to_string();
                    if self.apply_folder_op(|cfg| cfg.add_folder(&name)) {
                        self.new_folder_text.clear();
                        *config_dirty = true;
                    } else {
                        self.logger.push(i18n::t("log.app.folder_not_added"));
                    }
                }
            });
            ui.horizontal(|ui| {
                // The bulk buttons act on the selection; with
                // nothing selected they used to run and log
                // "started 0 apps", so they are disabled at zero
                // and the row states how many are selected.
                let selected_count = selected_entry_ids(&self.destinations).len();
                if ui
                    .add_enabled(
                        selected_count > 0,
                        egui::Button::new(i18n::t("apps.start_selected")),
                    )
                    .on_disabled_hover_text(i18n::t("apps.no_selection_hover"))
                    .clicked()
                {
                    acts.start_selected = true;
                }
                if ui
                    .add_enabled(
                        selected_count > 0,
                        egui::Button::new(i18n::t("apps.stop_selected")),
                    )
                    .on_disabled_hover_text(i18n::t("apps.no_selection_hover"))
                    .clicked()
                {
                    acts.stop_selected = true;
                }
                if selected_count > 0 {
                    ui.label(i18n::tf(
                        "apps.selected_count",
                        &[("count", &selected_count.to_string())],
                    ));
                }
            });
            ui.horizontal(|ui| {
                if ui.button(i18n::t("apps.select_all")).clicked() {
                    acts.select_all = true;
                }
                if ui.button(i18n::t("apps.clear_selection")).clicked() {
                    acts.clear_selection = true;
                }
            });
        }
        ui.separator();
        self.apps_list_top = ui.cursor().top();

        ui.push_id("dest_scroll", |ui| {
            // The first-run guide: the steps to a working relay,
            // in order, with a check mark on the steps this
            // state can already see done. It stays above the
            // list until the relay receives its first packet,
            // so steps 2 and 3 can still be checked after the
            // first app is registered.
            if self.guide_active && self.relay.stats().rx() > 0 {
                self.guide_active = false;
            }
            if self.destinations.is_empty() || self.guide_active {
                ui.add_space(12.0);
                if self.destinations.is_empty() {
                    ui.label(egui::RichText::new(i18n::t("apps.empty")).weak());
                    ui.add_space(6.0);
                }
                for (done, key) in [
                    (!self.destinations.is_empty(), "apps.guide_step1"),
                    (self.relay.is_running(), "apps.guide_step2"),
                    (self.relay.stats().rx() > 0, "apps.guide_step3"),
                ] {
                    let text = i18n::t(key);
                    if done {
                        ui.label(format!("✓ {text}"));
                    } else {
                        ui.label(text);
                    }
                }
                if self.destinations.is_empty() {
                    return;
                }
                ui.add_space(6.0);
            }

            // Sections in display order: each folder in
            // config order, then ungrouped destinations.
            // With no folders, one flat section keeps the
            // previous layout.
            let mut sections: Vec<(Option<String>, Vec<usize>)> = Vec::new();
            if self.config.folders.is_empty() {
                sections.push((None, (0..self.destinations.len()).collect()));
            } else {
                for folder in &self.config.folders {
                    let idxs: Vec<usize> = self
                        .destinations
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| {
                            effective_folder(&self.config.folders, &d.config)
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
                    .filter(|(_, d)| effective_folder(&self.config.folders, &d.config).is_none())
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
                                    if self.renaming_folder.as_deref() == Some(name.as_str()) {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.rename_buffer)
                                                .desired_width(120.0),
                                        );
                                        if ui.button(i18n::t("common.ok")).clicked() {
                                            acts.folder_actions.push(PendingFolderAction::Rename {
                                                old: name.clone(),
                                                new: self.rename_buffer.clone(),
                                            });
                                        }
                                        if ui.button(i18n::t("common.cancel")).clicked() {
                                            acts.cancel_rename = true;
                                        }
                                    } else {
                                        if ui.button(i18n::t("folder.rename")).clicked() {
                                            self.renaming_folder = Some(name.clone());
                                            self.rename_buffer = name.clone();
                                        }
                                        if ui.button(i18n::t("folder.delete")).clicked() {
                                            acts.folder_actions
                                                .push(PendingFolderAction::Delete(name.clone()));
                                        }
                                    }
                                });
                                if self.renaming_folder.as_deref() != Some(name.as_str()) {
                                    ui.horizontal(|ui| {
                                        if ui.button(i18n::t("folder.start_all")).clicked() {
                                            acts.folder_actions
                                                .push(PendingFolderAction::StartAll(name.clone()));
                                        }
                                        if ui.button(i18n::t("folder.stop_all")).clicked() {
                                            acts.folder_actions
                                                .push(PendingFolderAction::StopAll(name.clone()));
                                        }
                                    });
                                }
                                ui.separator();
                                self.show_destination_entries(
                                    ui,
                                    idxs,
                                    config_dirty,
                                    &mut acts.start_idx,
                                    &mut acts.stop_idx,
                                    &mut acts.remove_idx,
                                    &mut acts.move_up_swap,
                                    &mut acts.move_down_swap,
                                    &mut acts.test_idx,
                                    &mut acts.row_rects,
                                );
                            });
                        let mut rect = section.header_response.rect;
                        if let Some(body) = &section.body_response {
                            rect = rect.union(body.rect);
                        }
                        if let Some(dragged_id) = section_drop(ui, rect, pointer_pos) {
                            acts.pending_drop = Some((dragged_id, Some(name.clone())));
                        }
                    }
                    None => {
                        if self.config.folders.is_empty() {
                            self.show_destination_entries(
                                ui,
                                idxs,
                                config_dirty,
                                &mut acts.start_idx,
                                &mut acts.stop_idx,
                                &mut acts.remove_idx,
                                &mut acts.move_up_swap,
                                &mut acts.move_down_swap,
                                &mut acts.test_idx,
                                &mut acts.row_rects,
                            );
                        } else {
                            let section = egui::CollapsingHeader::new(i18n::t("apps.ungrouped"))
                                .id_salt("ungrouped_section")
                                .default_open(true)
                                .show(ui, |ui| {
                                    self.show_destination_entries(
                                        ui,
                                        idxs,
                                        config_dirty,
                                        &mut acts.start_idx,
                                        &mut acts.stop_idx,
                                        &mut acts.remove_idx,
                                        &mut acts.move_up_swap,
                                        &mut acts.move_down_swap,
                                        &mut acts.test_idx,
                                        &mut acts.row_rects,
                                    );
                                });
                            let mut rect = section.header_response.rect;
                            if let Some(body) = &section.body_response {
                                rect = rect.union(body.rect);
                            }
                            if let Some(dragged_id) = section_drop(ui, rect, pointer_pos) {
                                acts.pending_drop = Some((dragged_id, None));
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
            if egui::DragAndDrop::payload::<u64>(ctx).is_none() {
                ctx.data_mut(|d| d.remove_temp::<(u64, egui::Vec2, f32)>(tile_anchor_id));
            }
            if let Some(payload) = egui::DragAndDrop::payload::<u64>(ctx) {
                let dragged_id = *payload;
                if let Some(pos) = pointer_pos {
                    let painter = ui.painter();
                    let source_rect = acts
                        .row_rects
                        .iter()
                        .find(|(id, _)| *id == dragged_id)
                        .map(|(_, rect)| *rect);
                    if let Some(entry) = self.destinations.iter().find(|d| d.id == dragged_id) {
                        // The grab offset — where inside
                        // the source row the pointer took
                        // hold — is captured on the first
                        // drag frame and kept in temp data,
                        // so the tile stays on the pointer
                        // at that same spot for the whole
                        // drag, grip included.
                        let stored =
                            ctx.data_mut(|d| d.get_temp::<(u64, egui::Vec2, f32)>(tile_anchor_id));
                        let (grab_offset, tile_width) = match (stored, source_rect) {
                            (Some((id, offset, width)), rect) if id == dragged_id => {
                                (offset, rect.map_or(width, |r| r.width()))
                            }
                            (_, Some(rect)) => {
                                let offset = pos - rect.min;
                                let width = rect.width();
                                ctx.data_mut(|d| {
                                    d.insert_temp(tile_anchor_id, (dragged_id, offset, width));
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
                            egui::Stroke::new(group_stroke.width, fade(group_stroke.color)),
                            egui::StrokeKind::Inside,
                        );
                        let text_painter = tile_painter.with_clip_rect(tile);
                        let text_min = tile.min + egui::vec2(margin, margin);
                        text_painter.galley(text_min, name_galley, fade(visuals.text_color()));
                        text_painter.galley(
                            text_min + egui::vec2(0.0, name_height + 2.0),
                            path_galley,
                            fade(visuals.weak_text_color()),
                        );
                    }
                    let row_target = acts
                        .row_rects
                        .iter()
                        .find(|(_, rect)| rect.contains(pos))
                        .map(|(id, rect)| (*id, *rect));
                    if let Some((target_id, rect)) = row_target {
                        if target_id != dragged_id {
                            let before = pos.y < rect.center().y;
                            let line_y = if before { rect.top() } else { rect.bottom() };
                            painter.hline(
                                rect.x_range(),
                                line_y,
                                egui::Stroke::new(2.0_f32, status_color(ui, Status::Accent)),
                            );
                            if ctx.input(|i| i.pointer.any_released()) {
                                acts.pending_reorder = Some((dragged_id, target_id, before));
                                acts.pending_drop = None;
                            }
                        }
                    }
                }
            }
        });
    }

    /// Applies a Start/Stop to one app, through the automation
    /// execution shared with the background loop.
    fn apply_trigger_action(
        &mut self,
        entry_id: u64,
        action: TriggerAction,
        context: Option<&str>,
    ) {
        let entries: Vec<(u64, &DestinationConfig)> = self
            .destinations
            .iter()
            .map(|d| (d.id, &d.config))
            .collect();
        let mut env = crate::automation::AutomationEnv {
            scheduler: &mut self.trigger_scheduler,
            launcher: &mut self.launcher,
            logger: &self.logger,
            listen_port: self.config.listen_port,
            entries: &entries,
        };
        crate::automation::apply_trigger_action(&mut env, entry_id, action, context);
    }

    /// The scheduler's clock: time since this app started, passed
    /// into the pure scheduling functions.
    fn trigger_now(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// One pass of automation against a watcher snapshot: the
    /// three source transitions, the condition rules, and the
    /// delayed actions that came due (SPEC 2.4), through the
    /// automation execution shared with the background loop. The
    /// (id, config) entry list is built at most once here, and
    /// only when this pass can use it: a source changed state,
    /// an app has a condition rule, or a delayed action is due.
    /// Returns the delay until the next deadline, for the caller
    /// to arm its next wake with (a repaint for the window, a
    /// sleep for the background loop). Both callers run this
    /// while no window is painted — logic() also runs while the
    /// window is hidden in the tray, throttled by eframe — so
    /// transitions, rules and due actions are handled in every
    /// phase, at most the caller's cadence late.
    fn run_automation_frame(&mut self, status: &HmdStatus) -> Option<Duration> {
        let was_hmd = self.last_hmd_connected;
        let was_steamvr = self.last_steamvr_running;
        let was_vrchat = self.last_vrchat_running;
        self.last_hmd_connected = status.hmd_connected;
        self.last_steamvr_running = status.steamvr_running;
        self.last_vrchat_running = status.vrchat_running;
        let any_transition = was_hmd != status.hmd_connected
            || was_steamvr != status.steamvr_running
            || was_vrchat != status.vrchat_running;
        let has_rules = self
            .destinations
            .iter()
            .any(|d| !d.config.conditions.is_empty());
        let now = self.trigger_now();
        let due_exists = self
            .trigger_scheduler
            .next_deadline()
            .is_some_and(|deadline| deadline <= now);
        if !any_transition && !has_rules && !due_exists {
            return self.trigger_scheduler.next_delay(now);
        }
        let entries: Vec<(u64, &DestinationConfig)> = self
            .destinations
            .iter()
            .map(|d| (d.id, &d.config))
            .collect();
        let mut env = crate::automation::AutomationEnv {
            scheduler: &mut self.trigger_scheduler,
            launcher: &mut self.launcher,
            logger: &self.logger,
            listen_port: self.config.listen_port,
            entries: &entries,
        };
        if any_transition {
            crate::automation::handle_trigger_transition(
                &mut env,
                TriggerSource::Hmd,
                was_hmd,
                status.hmd_connected,
                i18n::t("sum.hmd_connect"),
                i18n::t("sum.hmd_disconnect"),
                now,
            );
            crate::automation::handle_trigger_transition(
                &mut env,
                TriggerSource::SteamVr,
                was_steamvr,
                status.steamvr_running,
                i18n::t("sum.steamvr_start"),
                i18n::t("sum.steamvr_stop"),
                now,
            );
            crate::automation::handle_trigger_transition(
                &mut env,
                TriggerSource::VrChat,
                was_vrchat,
                status.vrchat_running,
                i18n::t("sum.vrchat_start"),
                i18n::t("sum.vrchat_stop"),
                now,
            );
        }
        if has_rules {
            crate::automation::evaluate_condition_rules(&mut env, status.source_states(), now);
        }
        if env.scheduler.has_pending_actions() {
            crate::automation::fire_due(&mut env, now);
        }
        env.scheduler.next_delay(now)
    }

    /// One hint per relay run when nothing arrives for a while:
    /// the usual cause is OSC being off in VRChat, which otherwise
    /// looks like a relay that silently does nothing. Returns the
    /// time until the 30-second check comes due, for the window
    /// caller to arm a frame with; the background loop ignores it
    /// (its own cadence passes far more often).
    fn update_relay_no_packet_hint(&mut self) -> Option<Duration> {
        if !self.relay.is_running() {
            self.relay_start_mark = None;
            return None;
        }
        match self.relay_start_mark {
            None => {
                self.relay_start_mark = Some((Instant::now(), self.relay.stats().rx()));
                self.relay_rx_hint_done = false;
                None
            }
            Some((started, rx_at_start)) => {
                if self.relay_rx_hint_done {
                    return None;
                }
                let elapsed = started.elapsed();
                if elapsed >= Duration::from_secs(30) {
                    if self.relay.stats().rx() == rx_at_start {
                        self.logger.push(i18n::t("log.app.no_packets"));
                    }
                    self.relay_rx_hint_done = true;
                    None
                } else {
                    Some(Duration::from_secs(30) - elapsed)
                }
            }
        }
    }

    /// Runs one background phase: the window is gone (closed into
    /// the background), or was never created (a --headless
    /// start), and this same process keeps the runtime — relay,
    /// watcher, automation, tray — until the tray or a second
    /// launch asks for the window, or an exit is requested. The
    /// loop takes the exit/show decision first (an installer exit
    /// wins over a show request; see exit_lifecycle), then runs
    /// one automation pass over a watcher snapshot, the process
    /// poll on the window's 250 ms cadence, and the config save
    /// debounce, and sleeps until whichever of those comes due
    /// first (10 ms floor, 250 ms cap, so the tray's flags are
    /// noticed within a quarter second). Every wait is bounded;
    /// the automation pass shares the window's execution, whose
    /// stop waits carry the freeze fix's bound.
    pub fn run_background(&mut self) -> BackgroundExit {
        self.enter_background();
        // A second launch while backgrounded signals this event
        // to ask for the window (see instance.rs); it exists only
        // for the background phase, as it did under the headless
        // process.
        let open_gui_event = crate::instance::create_open_gui_request_event();
        // The settled memory reading: taken once, a few seconds
        // in, after the release at entry has had its effect, so
        // the log shows the background phase's real footprint
        // next to the at-close reading.
        let entered_at = Instant::now();
        let mut settled_memory_logged = false;
        let mut last_memory_release_at = Instant::now();
        loop {
            let exit_requested = crate::instance::exit_request_is_signaled()
                || self.tray_channel.exit_requested.load(Ordering::SeqCst);
            let show_requested = open_gui_event.as_ref().is_some_and(|event| event.poll())
                || self
                    .tray_channel
                    .show_requested
                    .swap(false, Ordering::SeqCst);
            match decide_background_flow(exit_requested, show_requested) {
                BackgroundFlow::Exit => return BackgroundExit::Quit,
                BackgroundFlow::ShowWindow => return BackgroundExit::ShowWindow,
                BackgroundFlow::Stay => {}
            }
            if !settled_memory_logged && entered_at.elapsed() >= Duration::from_secs(5) {
                settled_memory_logged = true;
                platform::release_unused_memory();
                self.log_memory("log.app.memory_when_background_settled");
            }
            // The loop's own work faults pages back in over time
            // (the watcher snapshot, the automation frame, the
            // exit poll touch live objects scattered across the
            // window phase's heap), so the working set regrows
            // from the settled reading toward the GUI footprint
            // while the process sits in the tray. Hand the pages
            // back periodically: the diagnostic line logs the
            // regrown size first, so the log shows both numbers.
            if last_memory_release_at.elapsed() >= Duration::from_secs(30) {
                last_memory_release_at = Instant::now();
                self.log_memory("log.app.memory_background_periodic");
                platform::release_unused_memory();
            }

            let status = self.watcher.status();
            if self
                .last_poll_exits_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(250))
            {
                self.last_poll_exits_at = Some(Instant::now());
                self.refresh_cached_app_ports();
                self.launcher.poll_exits(
                    &self.logger,
                    &status.vrchat_pids,
                    status.vrchat_launch_busy(),
                    self.config.listen_port,
                    &self.cached_app_ports,
                );
            }
            let next_delay = self.run_automation_frame(&status);
            self.update_relay_no_packet_hint();

            let mut sleep_for = Duration::from_millis(250);
            if let Some(delay) = next_delay {
                sleep_for = sleep_for.min(delay);
            }
            if let Some(deadline) = self.save_deadline {
                if Instant::now() >= deadline {
                    self.flush_config_save();
                } else {
                    sleep_for = sleep_for.min(deadline.saturating_duration_since(Instant::now()));
                }
            }
            std::thread::sleep(sleep_for.max(Duration::from_millis(10)));
        }
    }

    /// Prepares a background phase: logs the switch, makes sure
    /// the tray exists when minimize-to-tray is on (spawned
    /// without a window context; the tray's Show/Exit reach this
    /// loop through the channel flags), shows a still-owed
    /// first-run tray notice on it, and runs the launch actions
    /// a fresh start owes — relay auto-start and the
    /// start-on-launch queue, drained at once here (the window's
    /// one-per-frame staggering exists only to let its first
    /// frame paint). The startup update check is not run: its
    /// events are polled by window frames, so it stays pending
    /// for the first window (see update_check_pending).
    fn enter_background(&mut self) {
        // The GUI logic pass syncs the diagnostic-log flag from
        // the config every frame; a --headless start never runs
        // it, so sync here too or the background phase's
        // diagnostic lines stay off for the whole run.
        self.logger.set_debug_enabled(self.config.show_debug_log);
        self.logger.push(i18n::t("log.app.background_started"));
        // The window's resources are dropped by now (a close
        // released the retained contexts in on_window_exit, and
        // eframe's own teardown ran when its loop returned):
        // hand the freed memory back to the OS, so the background
        // phase does not sit on the window phase's peak for the
        // process's whole life. For a --headless start there is
        // nothing to hand back and the call is a no-op in effect.
        platform::release_unused_memory();
        if self.config.minimize_to_tray && self.tray.is_none() {
            self.tray = TrayIcon::spawn(None, Arc::clone(&self.tray_channel), self.logger.clone());
            if self.tray.is_none() {
                self.logger.push(i18n::t("log.app.tray_icon_failed"));
            }
        }
        match tray_notice_action(self.tray_notice_pending, self.tray.is_some()) {
            TrayNoticeAction::Fire => {
                self.tray_notice_pending = false;
                self.config.tray_notice_shown = true;
                self.mark_config_dirty();
                if let Some(tray) = &self.tray {
                    tray.show_balloon(i18n::t("tray.notice_title"), i18n::t("tray.notice_text"));
                }
                self.logger.push_debug(i18n::t("log.app.tray_notice"));
            }
            TrayNoticeAction::SkipNoTray => {
                self.logger
                    .push_debug(i18n::t("log.app.tray_notice_skipped"));
            }
            TrayNoticeAction::NotPending => {}
        }
        if self.launch_actions_pending {
            self.launch_actions_pending = false;
            if self.config.auto_start_relay {
                self.start_relay_on_launch();
            }
            self.queue_launch_apps();
            while self.start_next_launch_app() {}
        }
    }

    /// What the end of the current window means (see
    /// CloseIntent): main() reads this once the window is gone,
    /// to choose between exiting and a background phase.
    pub fn close_intent(&self) -> CloseIntent {
        self.close_intent
    }

    /// The window is gone. A background transition keeps the
    /// runtime running but drops everything only the window
    /// needed (see release_window_resources), flushes a pending
    /// config save, and clears the tray channel's window handle,
    /// so the tray thread's wake paths see no window (their
    /// no-window branches leave the request flags set for the
    /// background loop to poll). A real exit runs the full
    /// shutdown.
    fn on_window_exit(&mut self) {
        match self.close_intent {
            CloseIntent::Background => {
                // Read before the release: this is the footprint
                // the window phase leaves behind, the baseline
                // the settled reading in run_background compares
                // against.
                self.log_memory("log.app.memory_when_background");
                self.release_window_resources();
                self.flush_config_save();
                self.tray_channel.main_hwnd.store(0, Ordering::SeqCst);
            }
            CloseIntent::Exit => self.shutdown_runtime(),
        }
    }

    /// Drops every reference to the dead window's egui context
    /// the runtime still holds, so the context — its font atlas,
    /// texture registry and widget state — is freed with the
    /// window instead of being kept for the whole background
    /// phase: the logger's repaint target, the relay controller's
    /// and worker's shared slot (and the fallback discovery's),
    /// the watcher's slot, the installer exit watcher's slot,
    /// and the tray's retained context. Everything the background
    /// phase runs on — relay, watcher, automation, tray — works
    /// without a context; a recreated window re-attaches its own
    /// at attach_window.
    fn release_window_resources(&mut self) {
        self.logger.clear_egui_ctx();
        self.relay.set_repaint_ctx(None);
        self.watcher.set_repaint_ctx(None);
        if let Ok(mut guard) = self.exit_watcher_ctx.lock() {
            *guard = None;
        }
        if let Some(tray) = &self.tray {
            tray.release_ctx();
        }
    }

    /// Logs the process's memory counters under the given
    /// "when" label, so a close's effect is readable in the log
    /// panel instead of Task Manager. Readings that the platform
    /// does not provide are left out of the line.
    fn log_memory(&self, when_key: &'static str) {
        let Some(memory) = platform::process_memory() else {
            return;
        };
        let mb = |bytes: Option<u64>| -> String {
            bytes
                .map(|b| format!("{:.1}", b as f64 / 1_048_576.0))
                .unwrap_or_else(|| "-".to_string())
        };
        self.logger.push_debug(i18n::tf(
            "log.app.memory",
            &[
                ("when", i18n::t(when_key)),
                ("pws", &mb(memory.private_working_set)),
                ("ws", &mb(memory.working_set)),
                ("pb", &mb(memory.private_bytes)),
                ("live", &mb(Some(platform::live_allocated_bytes()))),
                (
                    "faults",
                    &memory
                        .page_fault_count
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                ),
            ],
        ));
    }

    /// Stops the runtime for good: the relay explicitly (so the
    /// OSCQuery goodbye goes out here, not only when the
    /// controller drops), the managed apps when the setting says
    /// so, the tray, and any config change still waiting out the
    /// save debounce. Runs once, whichever phase ends the
    /// process.
    pub fn shutdown_runtime(&mut self) {
        if self.runtime_stopped {
            return;
        }
        self.runtime_stopped = true;
        self.relay.stop();
        if self.config.stop_apps_on_exit {
            self.launcher.stop_all(&self.logger);
        }
        // No exit hand-off is waited for here: a tray Exit out
        // of the hidden state runs its foreground sequence
        // entirely on the tray thread, before the wake that
        // produced this exit (see tray.rs). Waiting here for
        // the tray thread to confirm would deadlock against the
        // tray thread's own wake, so nothing is waited for.
        if let Some(tray) = self.tray.take() {
            tray.shutdown();
        }
        // Do not lose changes still waiting out the save debounce.
        self.flush_config_save();
    }
}

/// Whether a close request now reaching the app keeps the
/// process running (a tray hide, or a background phase) instead
/// of exiting: only while minimize-to-tray is on, a live tray
/// icon exists to bring the window back, and no exit has been
/// latched (by the tray Exit poll or the self-update hand-off).
/// Minimum content width the apps list keeps in the
/// two-column layout (see PROTOTYPE.md); the side column's
/// clamp leaves at least this much for the list before the
/// column is given anything. It started at 600 px; the
/// owner then asked for both columns to squeeze extremely
/// thin instead, so it is 100 px now.
const APPS_COLUMN_MIN_WIDTH: f32 = 100.0;

/// The side card column's width on the first frame, before
/// the owner drags the divider: half of the width inside
/// the central panel's frame (the root width less its
/// 8 px-a-side margins). Halving that width rather than
/// the root width itself puts the divider at the window's
/// center, and both columns end up with the same drawn
/// width once their own inner margins come off (the cards
/// lose COLUMN_INNER_MARGIN a side to their panel frame,
/// the list loses the same to its frame). It replaced a
/// fixed 380 px start, which left the cards narrow enough
/// at the then 960 px starting window that parts of a card
/// (the launcher path row's Browse button, for one) were
/// cut off. At the 1280 px starting window this gives
/// 632 px.
fn even_split_side_width(available_width: f32) -> f32 {
    (available_width - 16.0) / 2.0
}

/// Narrowest the side column's divider lets it be dragged:
/// 100 px, so the column can be squeezed extremely thin at
/// the owner's instruction (it started at 320 px).
const SIDE_COLUMN_MIN_WIDTH: f32 = 100.0;

/// Widest the side column can be at this root available
/// width: everything except the slack and the apps list's
/// minimum, so the divider can always travel until the list
/// is squeezed to exactly its minimum. There is no fixed
/// cap: a fixed cap (900 px at one point) became the binding
/// limit on narrowing the list at wide windows, because the
/// panel can never outgrow its drag range. Never below the
/// divider's own minimum, so the range it feeds is never
/// empty.
fn side_column_max_width(available_width: f32) -> f32 {
    (available_width - TWO_COLUMN_SLACK - APPS_COLUMN_MIN_WIDTH).max(SIDE_COLUMN_MIN_WIDTH)
}

/// Inner margin on the left and right inside each of the
/// two columns, one value shared by both: the card column
/// takes it from its panel frame and the apps list from a
/// frame around its scroll area, so content in either
/// column sits the same distance from the divider and from
/// the column's outer edge. The card column's panel frame
/// already had 8 px; the list had none, so its heading and
/// buttons sat against the divider.
const COLUMN_INNER_MARGIN: i8 = 8;

/// Width the side column's clamp reserves on top of the
/// two columns themselves: the central panel's frame
/// margins (8 px a side) come off the root width before
/// either column is laid out, the list's own inner margins
/// (COLUMN_INNER_MARGIN a side) come off the list's share,
/// and the side panel's separator takes a little more.
/// Reserving it in the clamp keeps the apps minimum a
/// guarantee about the width the list is actually drawn
/// in, not about the wider root width the clamp is
/// computed at.
const TWO_COLUMN_SLACK: f32 = 40.0;

/// Clamp a side column width to the range its divider can
/// be dragged over at this root available width. The width
/// read back from the panel goes through this, so the
/// stored width can never leave the range the panel was
/// given.
fn clamp_side_column_width(width: f32, available_width: f32) -> f32 {
    width.clamp(
        SIDE_COLUMN_MIN_WIDTH,
        side_column_max_width(available_width),
    )
}

fn close_goes_to_background(minimize_to_tray: bool, tray_alive: bool, allow_exit: bool) -> bool {
    minimize_to_tray && tray_alive && !allow_exit
}

/// Whether the first-run tray notice is still owed for a config:
/// only a genuinely fresh one (no apps registered when it was
/// loaded) that has not had the notice yet. An existing config is
/// classified at startup instead (see prepare_startup_config),
/// which sets the stored flag, so this stays false for it.
fn tray_notice_pending(notice_shown: bool, had_apps_at_load: bool) -> bool {
    !notice_shown && !had_apps_at_load
}

/// What a background phase does with a first-run tray notice
/// that is still owed: show it on its tray icon, skip it when
/// there is no tray icon to show it on (the notice stays owed),
/// or nothing when no notice is owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayNoticeAction {
    Fire,
    SkipNoTray,
    NotPending,
}

fn tray_notice_action(notice_pending: bool, tray_available: bool) -> TrayNoticeAction {
    match (notice_pending, tray_available) {
        (true, true) => TrayNoticeAction::Fire,
        (true, false) => TrayNoticeAction::SkipNoTray,
        (false, _) => TrayNoticeAction::NotPending,
    }
}

/// Keeps one previous background log: when headless.log has
/// grown past the logger's cap it is renamed to headless.log.old
/// (replacing the older one) before this run opens the file, so
/// the pair stays bounded however many runs accumulate.
fn rotate_background_log_if_oversized(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= crate::logger::LOG_FILE_CAP_BYTES {
        return;
    }
    let _ = std::fs::rename(path, path.with_extension("log.old"));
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

impl OscRelayApp {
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
    // for frames that are actually painted. GuiSession forwards
    // the eframe::App calls here.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        cap_ui_texture_side(raw_input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.logger.set_debug_enabled(self.config.show_debug_log);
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
            self.allow_exit,
        ) {
            self.allow_exit = true;
            // The tray thread runs the whole exit foreground
            // sequence itself when the Exit is picked from the
            // hidden state (see tray.rs): it activates the
            // hand-off target and wakes this window with a
            // no-flash wake, then verifies the wake landed by
            // watching for this flag. Setting it here — in the
            // frame that latches the exit — is the whole of the
            // app's part in that sequence. Nothing here waits on
            // the tray thread in return: waiting for a tray
            // confirmation would deadlock against the tray
            // thread's own wake (see tray.rs).
            self.tray_channel.exit_latched.store(true, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self
            .tray_channel
            .show_requested
            .swap(false, Ordering::SeqCst)
        {
            self.logger.set_repaint_enabled(true);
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

        // If the tray was lost after a successful start — its
        // thread ended, or the thread survived an Explorer
        // restart but the icon's re-registration failed — the
        // icon is gone. Drop the handle so the close handling
        // below treats the tray as absent (closing exits as
        // usual) and log the loss. The window itself is never
        // hidden into the tray (a close destroys it into a
        // background phase), so there is nothing to bring
        // back. A thread that is still running is shut down
        // properly rather than left orphaned without its icon.
        // Runs once; the dropped handle keeps it from
        // repeating on later frames.
        if self.tray.is_some() && !self.tray_available() {
            if let Some(tray) = self.tray.take() {
                if tray.is_alive() {
                    tray.shutdown();
                }
            }
            self.logger.push(i18n::t("log.app.tray_lost"));
        }

        // The one watcher snapshot for this pass: the close
        // handling below, the process poll, the trigger decisions
        // and the frame ui() paints all work from it.
        let status = self.watcher.status();
        self.frame_hmd_status = Arc::clone(&status);

        // The close decision (see close_goes_to_background):
        // with minimize-to-tray on and a live tray, the close
        // destroys the window and this same process continues
        // in a background phase (run_background), which runs
        // the same automation frame, delayed actions included,
        // so nothing pending is interrupted and the window's
        // memory is released instead of sitting hidden in the
        // tray. A tray-menu Exit has allow_exit latched above
        // and remains a real exit; without a live tray there
        // is nothing to bring the window back or quit from,
        // so the close exits as usual.
        if ctx.input(|i| i.viewport().close_requested()) {
            let allow_exit = self.allow_exit;
            if close_goes_to_background(
                self.config.minimize_to_tray,
                self.tray_available(),
                allow_exit,
            ) {
                // The close path polls at once, not on the
                // periodic poll's 250 ms cadence, so process
                // exits are on record before the window goes.
                self.refresh_cached_app_ports();
                self.last_poll_exits_at = Some(Instant::now());
                self.launcher.poll_exits(
                    &self.logger,
                    &status.vrchat_pids,
                    status.vrchat_launch_busy(),
                    self.config.listen_port,
                    &self.cached_app_ports,
                );
                self.close_intent = CloseIntent::Background;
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
            if self.config.auto_start_relay {
                self.start_relay_on_launch();
            }
            self.queue_launch_apps();
        }
        if self.update_check_pending {
            self.update_check_pending = false;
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

        // The periodic process poll runs at most every 250 ms;
        // the window-close path above polls immediately instead.
        if self
            .last_poll_exits_at
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(250))
        {
            self.last_poll_exits_at = Some(Instant::now());
            self.refresh_cached_app_ports();
            self.launcher.poll_exits(
                &self.logger,
                &status.vrchat_pids,
                status.vrchat_launch_busy(),
                self.config.listen_port,
                &self.cached_app_ports,
            );
        }

        // Debounced config save: write once changes settle, and schedule
        // a frame so the write happens even when nothing else repaints.
        if let Some(deadline) = self.save_deadline {
            if Instant::now() >= deadline {
                self.flush_config_save();
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
            }
        }

        if let Some(delay) = self.run_automation_frame(&status) {
            ctx.request_repaint_after(delay);
        }

        if let Some(delay) = self.update_relay_no_packet_hint() {
            ctx.request_repaint_after(delay);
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
        // Track the cursor during a file drag from PointerMoved
        // events and, on Windows, from Win32 (see
        // drag_pointer_pos): pointer_pos above is stale or absent
        // then, so gating the drop overlay on it hid the overlay
        // entirely. The cached position survives the drop frame
        // itself (hovered_files clears as dropped_files fills)
        // and resets after.
        if is_hovering_files {
            let moved_pos = ctx.input(|i| {
                i.events.iter().rev().find_map(|event| match event {
                    egui::Event::PointerMoved(pos) => Some(*pos),
                    _ => None,
                })
            });
            if let Some(pos) = moved_pos {
                self.drag_pointer_pos = Some(pos);
            }
            // On Windows the drag reports no position to egui at
            // all, so read the cursor from Win32 instead: client
            // pixels over pixels-per-point are egui points, which
            // is what the pane rect is measured in. This is what
            // confines the overlay to the apps pane there.
            let hwnd = self.tray_channel.main_hwnd.load(Ordering::SeqCst);
            if let Some((x, y)) = platform::cursor_client_position(hwnd) {
                let scale = ctx.pixels_per_point();
                self.drag_pointer_pos = Some(egui::pos2(x as f32 / scale, y as f32 / scale));
            }
            // The cursor can cross the pane edge without egui
            // seeing any event, so keep frames coming for the
            // length of the drag; the overlay tracks the cursor.
            ctx.request_repaint();
        } else if ctx.input(|i| i.raw.dropped_files.is_empty()) {
            self.drag_pointer_pos = None;
        }
        // One clone of the frame snapshot, shared by both panels
        // (they take it by reference); the panels are &mut self
        // methods, so it cannot borrow frame_hmd_status directly.
        let hmd_status = self.frame_hmd_status.clone();
        // The two-column layout is the only layout: the card
        // column sits in a resizable panel on the left and the
        // apps list takes the rest of the window on the right.
        // A stacked single-column fallback used to be chosen
        // here by a width decision; with both columns' minimums
        // at 100 px the two columns engaged at any realistic
        // window width (the window minimum is 960 px), and the
        // owner had the fallback and the decision removed. The
        // width computations left are the side column's clamp
        // and, on the first frame only, its even-split
        // placement, both taken once from this root width: the
        // clamp's upper end is derived from the root width so
        // the apps list always keeps its 100 px minimum, and
        // the panel's range and the read-back clamp share that
        // one measurement. Nothing is re-measured inside the
        // panel: measuring the split again there is what
        // crashed an earlier round, when the panel's narrower
        // width disagreed with the root decision.
        let root_width = ui.available_width();
        let side_max = side_column_max_width(root_width);
        // The first frame places the divider at the even
        // split of this root width; from then on the stored
        // width is whatever the panel settled at (the
        // read-back below), including the owner's drags.
        if !self.side_column_placed {
            self.side_column_width =
                clamp_side_column_width(even_split_side_width(root_width), root_width);
            self.side_column_placed = true;
        }

        self.show_log_panel(ui);

        let mut config_dirty = false;
        let mut profile_actions: Vec<PendingProfileAction> = Vec::new();
        let mut launch_manual = false;
        let mut stop_vrchat = false;
        let mut stop_vrchat_instance: Option<u64> = None;
        let mut show_vrchat_instance: Option<u64> = None;
        let mut launch_default_profile = false;
        let mut apps = AppsActions::default();

        let mut apps_pane_rect = egui::Rect::NOTHING;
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
            // The card column is a resizable panel on the
            // left: dragging its right edge is the divider, and
            // the width it settles at is read back into
            // side_column_width for the next frame. The range's
            // upper end is the side_max derived from the root
            // width above: the divider travels until the list
            // is at its 100 px minimum, at any window width, so
            // the list's minimum is never given up to the
            // divider. The apps list takes what remains on the
            // right. Each column scrolls on its own in both
            // directions, and a bar shows only when the content
            // overflows in that direction: content wider than
            // its column is reached by scrolling sideways
            // instead of being clipped at the column's edge,
            // and a column whose content fits shows no bar.
            // Both columns share COLUMN_INNER_MARGIN inside
            // them: this panel's frame is the usual side
            // panel frame with its horizontal margin pinned
            // to the shared value, and the list below is
            // wrapped in a frame with the same margin.
            let mut side_frame = egui::Frame::side_top_panel(ui.style());
            side_frame.inner_margin.left = COLUMN_INNER_MARGIN;
            side_frame.inner_margin.right = COLUMN_INNER_MARGIN;
            let panel = egui::Panel::left("side_cards")
                .resizable(true)
                .frame(side_frame)
                .default_size(self.side_column_width)
                .size_range(egui::Rangef::new(SIDE_COLUMN_MIN_WIDTH, side_max))
                .show_inside(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("side_scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            self.show_side_cards(
                                ui,
                                &hmd_status,
                                &mut config_dirty,
                                &mut profile_actions,
                                &mut launch_manual,
                                &mut stop_vrchat,
                                &mut stop_vrchat_instance,
                                &mut show_vrchat_instance,
                                &mut launch_default_profile,
                            );
                        });
                });
            self.side_column_width =
                clamp_side_column_width(panel.response.rect.width(), root_width);
            let apps_frame = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: COLUMN_INNER_MARGIN,
                    right: COLUMN_INNER_MARGIN,
                    top: 0,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("apps_scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            self.show_apps_section(
                                ui,
                                &ctx,
                                pointer_pos,
                                is_hovering_files,
                                &mut config_dirty,
                                &mut apps,
                            );
                        });
                });
            apps_pane_rect = apps_frame.response.rect;
        });

        // The overlay shows while the pointer is over the apps
        // pane, the one place a drop adds apps. When no pointer
        // position is reported during the drag, it shows anyway:
        // hiding it then hid it for the whole drag.
        if is_hovering_files
            && self
                .drag_pointer_pos
                .is_none_or(|pos| apps_pane_rect.contains(pos))
        {
            Self::paint_drop_overlay(&ctx, apps_pane_rect, self.apps_list_top);
        }

        for action in profile_actions {
            self.apply_profile_action(action);
        }
        if launch_manual {
            let args = self.vrchat_editor.args.clone();
            let context = i18n::t("ctx.vrchat_launch").to_string();
            // The panel launch runs with the editor's options;
            // against the saved settings that is the default
            // launch, or a custom one while the editor holds
            // unsaved changes.
            let origin = vrchat_launch_origin(None, &args, &self.config.vrchat.args);
            self.launch_vrchat_with(&args, origin, &context);
        }
        if stop_vrchat {
            self.launcher.stop(VRCHAT_ENTRY_ID, "VRChat", &self.logger);
        }
        if let Some(id) = stop_vrchat_instance {
            self.launcher.stop_vrchat_instance(id, &self.logger);
        }
        if let Some(id) = show_vrchat_instance {
            self.launcher.show_vrchat_instance_window(id, &self.logger);
        }
        if launch_default_profile {
            match self
                .config
                .vrchat_profiles
                .iter()
                .position(|p| p.is_default)
            {
                Some(idx) => self.launch_profile(idx),
                None => self.logger.push(i18n::t("log.app.no_default_preset")),
            }
        }

        if let Some(idx) = apps.start_idx {
            let entry = &self.destinations[idx];
            self.trigger_scheduler.cancel_app(entry.id);
            self.launcher.start(
                entry.id,
                &entry.config,
                self.config.listen_port,
                &self.logger,
            );
        }
        if let Some(idx) = apps.stop_idx {
            let entry = &self.destinations[idx];
            self.trigger_scheduler.cancel_app(entry.id);
            self.launcher
                .stop(entry.id, &entry.config.name, &self.logger);
        }
        if let Some(idx) = apps.test_idx {
            let entry = &self.destinations[idx];
            crate::relay::send_test_packet(
                &entry.config.name,
                &entry.config.host,
                entry.config.port,
                &self.logger,
            );
        }
        if let Some(idx) = apps.remove_idx {
            // The click only stages the deletion; the confirmation
            // dialog runs it (see delete_app_now).
            self.pending_delete = Some(PendingDelete::App(self.destinations[idx].id));
        }

        if apps.undo {
            self.perform_undo();
        }
        if apps.redo {
            self.perform_redo();
        }

        // The swap pairs come from this frame's render; a delete
        // handled above may have removed an entry since, and the
        // swap then simply does not happen.
        if let Some((a, b)) = apps.move_up_swap {
            if swap_destinations(&mut self.destinations, a, b) {
                config_dirty = true;
            }
        }
        if let Some((a, b)) = apps.move_down_swap {
            if swap_destinations(&mut self.destinations, a, b) {
                config_dirty = true;
            }
        }

        if apps.cancel_rename {
            self.renaming_folder = None;
        }

        if apps.select_all {
            for entry in &mut self.destinations {
                entry.selected = true;
            }
        }
        if apps.clear_selection {
            for entry in &mut self.destinations {
                entry.selected = false;
            }
        }
        if apps.start_selected {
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
        if apps.stop_selected {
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

        for action in apps.folder_actions {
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
                    // The click only stages the deletion; the
                    // confirmation dialog runs it (see
                    // delete_folder_now).
                    self.pending_delete = Some(PendingDelete::Folder(name));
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

        if let Some((dragged_id, target)) = apps.pending_drop {
            let folders_snapshot = self.config.folders.clone();
            if move_destination_to_folder(
                &mut self.destinations,
                &folders_snapshot,
                dragged_id,
                target.as_deref(),
            ) {
                config_dirty = true;
            }
        }

        if let Some((dragged_id, target_id, before)) = apps.pending_reorder {
            let folders_snapshot = self.config.folders.clone();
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

        // A staged deletion waits for its confirmation dialog:
        // the dialog names what will be deleted, and only its
        // Delete button runs the removal. Escape or a click on
        // the backdrop cancels.
        if let Some(pending) = self.pending_delete.clone() {
            let message = match &pending {
                PendingDelete::App(id) => self
                    .destinations
                    .iter()
                    .find(|d| d.id == *id)
                    .map(|d| i18n::tf("confirm.delete_app", &[("name", &d.config.name)])),
                PendingDelete::Preset(_, name) => {
                    Some(i18n::tf("confirm.delete_preset", &[("name", name)]))
                }
                PendingDelete::Folder(name) => {
                    Some(i18n::tf("confirm.delete_folder", &[("name", name)]))
                }
            };
            match message {
                Some(message) => {
                    let mut answer: Option<bool> = None;
                    let modal =
                        egui::Modal::new(egui::Id::new("delete_confirm")).show(ui.ctx(), |ui| {
                            ui.set_width(340.0);
                            ui.label(message);
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.button(i18n::t("common.delete")).clicked() {
                                    answer = Some(true);
                                }
                                if ui.button(i18n::t("common.cancel")).clicked() {
                                    answer = Some(false);
                                }
                            });
                        });
                    if modal.should_close() {
                        answer = Some(false);
                    }
                    match answer {
                        Some(true) => {
                            self.pending_delete = None;
                            self.run_pending_delete(pending, &mut config_dirty);
                        }
                        Some(false) => {
                            self.pending_delete = None;
                        }
                        None => {}
                    }
                }
                None => {
                    // The staged target is already gone.
                    self.pending_delete = None;
                }
            }
        }

        // Undo shortcuts, checked late: a text field that used
        // the key for its own undo has already consumed it, so
        // the key never reaches here while an edit is in focus.
        if self.pending_delete.is_none() {
            let (undo_key, redo_key) = ui.ctx().input_mut(|i| {
                let redo = i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::Z,
                ) || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Y);
                let undo = !redo && i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z);
                (undo, redo)
            });
            if redo_key {
                self.perform_redo();
            } else if undo_key {
                self.perform_undo();
            }
        }

        // Config history: a change commits once it settles — it
        // has stopped changing for a second, or the field being
        // edited lost focus — so typing counts as one change,
        // not one per key. While a change waits, a repaint is
        // scheduled, so the settle does not depend on other
        // input arriving.
        let focused = ui.ctx().memory(|m| m.focused());
        let focus_lost = self.history_prev_focus.is_some() && focused.is_none();
        self.history_prev_focus = focused;
        let effective = self.config_snapshot();
        match &mut self.history {
            None => {
                self.history = Some(ConfigHistory::new(effective));
            }
            Some(history) => {
                if !history.differs(&effective) {
                    self.history_pending_since = None;
                } else {
                    let key = history_key(&effective);
                    if self.history_pending_key != key {
                        self.history_pending_key = key;
                        self.history_pending_since = Some(Instant::now());
                    }
                    let settled = self
                        .history_pending_since
                        .is_some_and(|since| since.elapsed() >= Duration::from_secs(1));
                    if focus_lost || settled {
                        history.commit(effective);
                        self.history_pending_since = None;
                    } else if let Some(since) = self.history_pending_since {
                        ui.ctx().request_repaint_after(
                            Duration::from_secs(1).saturating_sub(since.elapsed()),
                        );
                    }
                }
            }
        }

        if config_dirty {
            self.sync_relay_targets();
            self.mark_config_dirty();
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            // The apps pane is the drop area, nothing else. The
            // last position reported during the drag says where
            // the files landed; when none was reported, accept
            // rather than lose the drop.
            let inside_pane = self
                .drag_pointer_pos
                .is_none_or(|pos| apps_pane_rect.contains(pos));
            if inside_pane {
                self.handle_dropped_files(dropped);
            }
        }

        // If a change during this frame set the save deadline, make sure
        // a frame happens when it comes due.
        if let Some(deadline) = self.save_deadline {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }
}

/// One window's eframe session, borrowing the app: the app state
/// lives outside the window (it survives the window's destruction
/// into a background phase), so each window is a fresh session
/// over the same state. main() creates one per window.
pub struct GuiSession<'a> {
    app: &'a mut OscRelayApp,
}

impl<'a> GuiSession<'a> {
    pub fn new(app: &'a mut OscRelayApp) -> Self {
        Self { app }
    }
}

impl eframe::App for GuiSession<'_> {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, raw_input);
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app.logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.on_window_exit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_config_keeps_every_field_but_destinations() {
        // A fully populated config: every field set away from its
        // default. The startup split must carry all of it over
        // unchanged; only the destinations move out (the app owns
        // them as entries, and config_snapshot fills the saved list
        // back from the entries).
        let populated = AppConfig {
            listen_port: 9002,
            watch_interval_ms: 250,
            auto_oscquery_fallback: false,
            auto_start_relay: true,
            stop_apps_on_exit: true,
            start_on_login: true,
            start_headless_on_login: true,
            minimize_to_tray: false,
            tray_close_default_migrated: true,
            tray_notice_shown: true,
            show_debug_log: true,
            advertised_address_override: "192.168.1.50".to_string(),
            auto_update_check: false,
            last_update_check_unix: 1_700_000_000,
            last_update_check_failed_unix: 0,
            dismissed_update_version: "1.2.3".to_string(),
            remind_update_next_launch: true,
            ui_language: "ja".to_string(),
            folders: vec!["Tools".to_string()],
            destinations: vec![DestinationConfig {
                id: "app-1".to_string(),
                name: "Tool".to_string(),
                ..Default::default()
            }],
            vrchat: crate::config::VrchatSettings {
                exe_path_override: "C:/VRChat/VRChat.exe".to_string(),
                ..Default::default()
            },
            vrchat_profiles: vec![VrchatProfile {
                name: "Main".to_string(),
                app_ids: vec!["app-1".to_string()],
                is_default: true,
                ..Default::default()
            }],
        };
        let mut expected_kept = populated.clone();
        expected_kept.destinations = Vec::new();

        let (kept, destinations, changed) = prepare_startup_config(populated.clone());

        assert_eq!(kept, expected_kept);
        assert_eq!(destinations, populated.destinations);
        // The destination already has an id and only one profile is
        // default, so the startup fix-ups have nothing to change.
        assert!(!changed);
    }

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
    fn close_only_hides_with_minimize_a_live_tray_and_no_exit_latch() {
        // The full truth table of the close decision: hiding is the
        // one combination that keeps the app running, and a latched
        // exit must win over it from every state.
        assert!(close_goes_to_background(true, true, false));
        assert!(!close_goes_to_background(true, true, true)); // tray Exit latched
        assert!(!close_goes_to_background(true, false, false)); // tray gone: no way back
        assert!(!close_goes_to_background(false, true, false)); // minimize off
        assert!(!close_goes_to_background(false, false, false));
        assert!(!close_goes_to_background(false, false, true));
        assert!(!close_goes_to_background(false, true, true));
        assert!(!close_goes_to_background(true, false, true));
    }

    #[test]
    fn tray_notice_fires_only_when_owed_and_a_tray_icon_exists() {
        assert_eq!(tray_notice_action(true, true), TrayNoticeAction::Fire);
        assert_eq!(
            tray_notice_action(true, false),
            TrayNoticeAction::SkipNoTray
        );
        assert_eq!(
            tray_notice_action(false, true),
            TrayNoticeAction::NotPending
        );
        assert_eq!(
            tray_notice_action(false, false),
            TrayNoticeAction::NotPending
        );
    }

    #[test]
    fn tray_notice_is_owed_only_to_a_fresh_config_that_has_not_had_it() {
        // The full truth table of the first-run decision: the
        // notice belongs to a genuinely fresh config (no apps at
        // load) that has not had it yet, and to nothing else.
        assert!(tray_notice_pending(false, false));
        assert!(!tray_notice_pending(false, true)); // existing config
        assert!(!tray_notice_pending(true, false)); // already shown
        assert!(!tray_notice_pending(true, true));
    }

    #[test]
    fn startup_classifies_a_config_with_apps_as_not_a_first_run() {
        // An existing config (an app registered, the notice flag
        // still at its loaded default) is recorded as dealt with,
        // and that recording is the one change to save. The app
        // itself is handed over untouched.
        let config = AppConfig {
            destinations: vec![DestinationConfig {
                id: "app-1".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (kept, destinations, changed) = prepare_startup_config(config);
        assert!(kept.tray_notice_shown);
        assert!(changed);
        assert_eq!(destinations.len(), 1);
        assert!(!tray_notice_pending(
            kept.tray_notice_shown,
            !destinations.is_empty()
        ));
    }

    #[test]
    fn startup_leaves_a_fresh_config_owing_the_tray_notice() {
        // No apps at load and the flag unset: nothing is recorded,
        // nothing changes, and the notice stays owed.
        let (kept, destinations, changed) = prepare_startup_config(AppConfig::default());
        assert!(!kept.tray_notice_shown);
        assert!(!changed);
        assert!(destinations.is_empty());
        assert!(tray_notice_pending(
            kept.tray_notice_shown,
            !destinations.is_empty()
        ));
    }

    #[test]
    fn side_column_width_is_clamped_to_the_divider_range() {
        // The range's upper end is derived from the root
        // width: everything but the slack and the list's
        // minimum. At 1470 px that is 1330 px.
        let root = 1470.0;
        let max = side_column_max_width(root);
        assert_eq!(max, root - TWO_COLUMN_SLACK - APPS_COLUMN_MIN_WIDTH);
        assert_eq!(clamp_side_column_width(0.0, root), SIDE_COLUMN_MIN_WIDTH);
        assert_eq!(clamp_side_column_width(99.0, root), SIDE_COLUMN_MIN_WIDTH);
        assert_eq!(
            clamp_side_column_width(SIDE_COLUMN_MIN_WIDTH, root),
            SIDE_COLUMN_MIN_WIDTH
        );
        assert_eq!(
            clamp_side_column_width(even_split_side_width(root), root),
            even_split_side_width(root)
        );
        assert_eq!(clamp_side_column_width(max, root), max);
        assert_eq!(clamp_side_column_width(2000.0, root), max);
        // The derived maximum never drops below the divider's
        // minimum, so the range is never empty even at widths
        // where the two columns cannot engage at all.
        assert_eq!(side_column_max_width(0.0), SIDE_COLUMN_MIN_WIDTH);
        assert_eq!(clamp_side_column_width(500.0, 200.0), SIDE_COLUMN_MIN_WIDTH);
    }

    #[test]
    fn even_split_puts_the_divider_at_the_window_center() {
        // The first frame's placement: half of the width
        // inside the central panel's frame (root less its
        // 16 px of margins). The divider then sits at the
        // window's center (at the 1280 px starting width,
        // 632 + the frame's 8 px left inset = 640), and both
        // columns draw the same width once their inner
        // margins come off. The placement passes the clamp
        // unchanged at any realistic window width.
        assert_eq!(even_split_side_width(1280.0), 632.0);
        for root in [960.0, 1240.0, 1280.0, 1470.0, 2400.0] {
            let side = even_split_side_width(root);
            assert_eq!(clamp_side_column_width(side, root), side, "root {root}");
            let cards = side - 2.0 * f32::from(COLUMN_INNER_MARGIN);
            let apps = root - 16.0 - side - 2.0 * f32::from(COLUMN_INNER_MARGIN);
            assert_eq!(cards, apps, "root {root}");
        }
    }

    #[test]
    fn side_column_can_take_everything_but_the_apps_minimum() {
        // At the divider's widest the list keeps exactly its
        // protected minimum, at any window width: this is the
        // travel the fixed 900 px cap used to cut short. A
        // stored width past the end (from a wider window,
        // say) is clamped at the end: same result.
        for root in [960.0, 1470.0, 2400.0] {
            let max = side_column_max_width(root);
            assert_eq!(
                root - TWO_COLUMN_SLACK - clamp_side_column_width(max, root),
                APPS_COLUMN_MIN_WIDTH,
                "root {root}"
            );
            assert_eq!(
                root - TWO_COLUMN_SLACK - clamp_side_column_width(max + 500.0, root),
                APPS_COLUMN_MIN_WIDTH,
                "root {root}"
            );
        }
    }

    #[test]
    fn side_clamp_holds_across_the_panel_frame_margins() {
        // Regression: the clamp is computed at the root
        // width, but the columns are drawn inside the central
        // panel, whose frame margins make its width 16 px
        // smaller, and the list is drawn inside its own
        // frame, COLUMN_INNER_MARGIN narrower again on each
        // side. An earlier round measured the split again
        // at the panel's width and trusted the two
        // measurements to agree; they did not, and widening
        // the window crashed the app. The clamp now reserves
        // more than the margins as slack, and the panel
        // divides its own width, so nothing is re-measured
        // inside the panel: at any realistic window width the
        // panel's narrower width still leaves the list its
        // protected minimum, wherever the divider sits.
        assert!(TWO_COLUMN_SLACK > 16.0 + 2.0 * f32::from(COLUMN_INNER_MARGIN));
        for root in [960.0, 1240.0, 1470.0, 2400.0] {
            for side in [
                SIDE_COLUMN_MIN_WIDTH,
                even_split_side_width(root),
                900.0,
                1500.0,
            ] {
                let panel_apps = root
                    - 16.0
                    - clamp_side_column_width(side, root)
                    - 2.0 * f32::from(COLUMN_INNER_MARGIN);
                assert!(
                    panel_apps >= APPS_COLUMN_MIN_WIDTH,
                    "root {root}, side {side}"
                );
            }
        }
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
        assert!(!cfg.enabled);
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
        draft.event_mut(TriggerSource::SteamVr, false).action = TriggerAction::Start;
        assert!(draft.differs_from(&cfg));
        assert_eq!(cfg.on_steamvr_stop, TriggerAction::None);
        draft.conditions.clear();
        draft.apply_to(&mut cfg);
        assert_eq!(cfg.on_steamvr_stop, TriggerAction::Start);
        assert!(cfg.conditions.is_empty());
        assert!(!draft.differs_from(&cfg));

        // Discarding is rebuilding the draft from the config: the
        // applied values come back and nothing differs.
        let vrchat_start = draft.event_mut(TriggerSource::VrChat, true);
        vrchat_start.action = TriggerAction::Stop;
        vrchat_start.delay_secs = 5;
        assert!(draft.differs_from(&cfg));
        let draft = AutomationDraft::from_config(&cfg);
        assert!(!draft.differs_from(&cfg));
        assert_eq!(
            draft.events[crate::config::event_slot(TriggerSource::VrChat, true)],
            EventSetting::default()
        );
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
/// other platforms and when the user cancels. `owner_hwnd` is the main
/// window handle, so the dialog stays in front of it and the main
/// window is disabled while it is open; 0 (not known yet) leaves the
/// dialog unowned.
#[cfg(windows)]
fn pick_file_dialog(owner_hwnd: usize) -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    let mut buffer = vec![0u16; 32768];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner_hwnd as windows_sys::Win32::Foundation::HWND;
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
fn pick_file_dialog(_owner_hwnd: usize) -> Option<PathBuf> {
    None
}
