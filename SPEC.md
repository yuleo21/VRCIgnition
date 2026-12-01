# VRC Tool Switcher Specification v14

Created: 2026-12-01 (v1 created the same day covering OscRaw-equivalent scope; v2 revised to match the full design; v3 adds the OSCQuery fallback in section 2.6; v4 adds per-event trigger actions, per-app OSC opt-in, and shell-association launching; v5 adds folders for grouping registered apps in section 2.7; v6 makes the OSCQuery fallback automatic by default and cleans up the advertised OSCQuery name; v7 adds grip-handle drag-and-drop into folders, renames the folder button to "Create Folder", switches the entry wording to "Apps" with an "Add App" file dialog, makes folder rename an edit mode, and makes app boxes fill the window width, 2026-12-01; v8 is a review-and-fix pass, 2026-12-02: relay host-name resolution is cached instead of done per packet, the relay runs on a current-thread tokio runtime, the OSCQuery HTTP server uses a blocking accept, config saves are debounced and atomic, log timestamps use local time, and argument splitting follows the Windows convention. Relay auto-start on launch was considered in v8 and not included; v9 implements it, adds Up/Down reordering and delete undo, and corrects the argument splitter's backslash handling, 2026-12-02; v10 is a cold first-time-user review pass, 2026-12-02: a saved listen port of 9000 now produces a log hint instead of failing silently, starting the relay with no OSC-receiving app logs a hint, an empty app list logs how to register the first app, the fallback duplicate-delivery warnings name exactly the apps the relay will skip, and confirming an unchanged folder name just leaves rename edit mode; v11 adds the four features proposed in the v10 pass, 2026-12-02: opt-in stop of launched apps on exit, per-app start on launch, the config file location shown in the settings area with an "Open folder" button, and opt-in start on Windows login plus minimize-to-tray. All four default to off. The tray icon is hand-rolled on windows-sys (no new crates); the exe grew by 33,792 bytes over v10 (6,437,888 to 6,471,680), of which the tray thread, menu, and generated icon account for about 16,384); v12 is a verification pass over an external (Gemini) review of v11, 2026-12-02: host-name resolution moved off the packet path entirely (a resolver thread fills cached addresses when targets are built; the relay loop only sends to cached addresses), stopping the relay now waits briefly for the worker thread to release the listen socket, the unconditional 250 ms idle repaint is gone (running apps are polled at 1 s, discovery stage changes request their own repaints), relay auto-start and start-on-launch run on the first frame instead of before it, the tray window is a hidden top-level window with its shared-state pointer cleared on shutdown, a GDI bitmap leak in the tray icon builder is fixed, the port-owner lookup refreshes only the one PID it needs, trigger actions that are skipped now log the event and the reason, and the fallback start log names the advertised address; v13 is a verification pass over an external (Gemini) audit of v12, 2026-12-02: the tray icon is re-registered when Explorer restarts (the TaskbarCreated broadcast), start-on-launch apps start one per frame so a slow launch cannot stall the UI for the remaining apps, the listen port field and each app's port field carry hover text explaining which port is whose, and the first two steps of the staged app.rs refactoring in section 7 are done (both moves behavior-identical). Steps 3 and 4 of that refactoring remain; v14 implements the three proposals collected in the v13 pass, 2026-12-02: a per-app OSC test packet, a per-row Browse button to replace an app's file, and an advertised address override for the OSCQuery fallback.
Implementation led by agy; Muse handles specification, design, and verification. The v4, v5, v6, v7, and v8 changes were implemented by Muse directly because agy's quota was exhausted.

## Naming (derived from naming conventions, finalized on 2026-12-01 after AI verification)

- Display name: VRC Tool Switcher
- GitHub repository: VRCToolSwitcher (github.com/yuleo21/VRCToolSwitcher)
- Crate name: vrc_tool_switcher
- Description: A lightweight launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR events.
- Rationale: Although the initial candidate VRC Tool Launcher had no exact collision, we changed it because the official VRC Quick Launcher already occupies the "VRC <X> Launcher" slot, other "Launcher" tools in this space launch VRChat itself (suggesting the opposite direction), and the short name VRCLauncher already had two existing repositories. "Switch" reflects the core behavior: toggleable start/stop and linked auto on/off. Per user instruction, lightness is omitted from the name and highlighted in the description instead.

## 1. What to Build

A launcher for VRChat-related tools. The primary requirement is minimal overhead (ultra-lightweight).
OscRaw (//if, "Osushiro") equivalent functionality is included as part of the whole.
https://commentedout-if.booth.pm/items/5108127

Concrete lightweight targets:
- Single exe, no installer. Target near-zero idle CPU usage while resident
- Prefer event-driven monitoring; where polling is required, use a long interval (default 2s, configurable)
- Repaint egui only when needed (no continuous repainting)

## 2. Features

### 2.1 Launcher (Core)

- Assign a button per registered app to toggle start and stop
- Bulk start/stop: each app row starts with a selection checkbox (runtime state only, never saved). The apps list header has "Select all", "Clear selection", "Start selected", and "Stop selected" buttons. Start/Stop selected act on the checked apps across all folders with the same rules as trigger actions (start only apps that are not running, stop only apps this launcher started), and log how many apps were started or stopped. When a trigger (HMD/SteamVR event) action is skipped — Start on an app that is already running, or Stop on an app that is not running — the log names the event and the reason, so a misconfigured trigger is visible; manual actions do not log skips
- Registered fields: display name, file path, launch argument template, working directory (optional)
- Supports registering a file via drag and drop; registration is not limited to .exe files
- The "Add App" button opens a native file-open dialog (all files) on Windows and registers the picked file, named after the file stem (the full file name when the stem is empty). On other platforms it adds a blank entry. Drag-and-drop registration names new entries the same way
- Each app row has a "Browse" button next to its file path field that opens the same dialog to replace the file of an existing entry. Replacing an entry's file — by Browse, or by dropping a file onto its row — renames the entry after the new file only when the current name is untouched: empty, a default name ("App", or "Destination" from before v7), or still the stem of the file the entry pointed at. A name the user typed is kept
- Files with an .exe or .com extension are spawned directly. Any other file (for example .py or .bat) is opened through its Windows default association (ShellExecuteEx, verb "open") and the returned process is tracked the same way: its exit is polled and it can be stopped. On non-Windows platforms the direct spawn is used for every file
- On launch failure, log a message identifying which app and file failed
- Only stop processes started by this launcher; do not terminate instances of the same app started manually by the user
- App order: the "Automation" subsection of each app has "Up" and "Down" buttons that swap the app with its neighbor in the list (disabled at the ends). The order is saved in the config and is the order apps render in, in the flat list and within each folder section
- Delete undo: deleting an app keeps a snapshot of it (runtime state only, one app deep; a second delete replaces it). While a snapshot exists, an "Undo delete" button next to "Add App" restores the app at its original index (or at the end when the list has shrunk), with its folder and settings. If the deleted app was running, deleting stops it as usual and undo does not restart it
- Start on launch: each app has a "Start on launch" flag (`start_on_launch`, default off; config files without the field and new entries load as off), shown as a checkbox in the app's Automation subsection and named in the subsection's summary line. On startup, after the relay auto-start (so the relay is already listening when apps that read the OSC ports from their arguments start), every flagged app that is not already running is started through the normal start path, and each outcome is logged. The apps start one per frame, in list order, so one slow launch does not stall the UI for the others
- Stop on exit: the setting `stop_apps_on_exit` (default off; the default behavior stays "closing the launcher leaves launched apps running") adds a checkbox "Stop launched apps when VRC Tool Switcher exits". When on, exiting stops every app this instance launched and still tracks as running, through the normal stop path. Exiting from the tray menu counts as exiting; hiding the window to the tray does not

### 2.2 OSC Routing (OscRaw Equivalent)

- Forward UDP packets received on the listen port (default 9001, configurable) as-is to all enabled destinations without parsing them as OSC
- A destination host name is resolved once and the address is cached. Resolution never happens on the packet path: when the target list is built (config change, or relay start), a short-lived resolver thread resolves host names with std resolution and publishes the filled-in list, guarded so a slow result cannot overwrite a newer list. The relay loop sends only to cached addresses and skips targets that have none yet. A send error keeps the cached address (it is logged, throttled to one line per 5 seconds per destination, so one failing destination does not suppress the others' messages); the address is refreshed at the next target rebuild or relay start. Resolve errors are logged when resolution runs
- The relay task runs on a current-thread tokio runtime on a dedicated thread. By default the user presses "Start Relay". With the setting `auto_start_relay` on (the "Start relay automatically on launch" checkbox; default off, and config files without the field load as off), the relay starts on launch through the same start path as a manual start, and the outcome is logged. Launch actions (relay auto-start and per-app start on launch) run from the first frame after the window appears, not during startup, and the start-on-launch apps then start one per frame, so a slow app launch can neither delay the first paint nor stall the UI for the remaining apps. Stopping the relay waits up to 1 second for the worker thread to exit and release the listen socket, so an immediate restart does not collide with the old worker; after the deadline the stop continues without the thread, as before. One difference from a manual start: when the listen port is in use and the OSCQuery fallback would need confirmation (auto-fallback off), the auto-start is skipped and logged instead of leaving a confirmation prompt at startup; with auto-fallback on it proceeds into the fallback as a manual start would
- Test packet: each app with Use OSC on has a "Send test packet" button next to its port field. It sends one OSC message (address "/ping", no arguments, padded per the OSC 1.0 wire format) to the app's host and port from an ephemeral port, resolving the host with the same std resolution as target building. It works whether or not the relay is running and never binds the listen port. The log names the app and the resolved address the packet was sent to, or the concrete failure (unresolvable host, send error). Because UDP is fire-and-forget, the log says the packet was sent, never that it arrived
- OSC is optional per app. Each registered app has a "Use OSC" flag (`use_osc`). Only apps with the flag on and enabled are relay destinations; apps with the flag off are launcher-only and never receive relayed packets. Config files written before this flag existed are read as on; newly created entries start with it off
- Associate destinations with registered apps (host + port, default 127.0.0.1). Each destination can be enabled/disabled with immediate effect without restarting
- If the listen port is already held by another app, show a clear error message when starting
- Reverse direction (app -> VRChat) is not relayed, as apps can send directly to VRChat's listen port (default 9000). Whether OscRaw relays the reverse direction is unconfirmed (kept in open questions)

### 2.3 Launch Arguments

- Placeholders can be used in the argument template, based on OscRaw-compatible ones
  - {RcvPort}: OSC destination port number
  - {RcvIp}: OSC destination IP
  - {SrcPort}: OSC source port number
  - {SrcIp}: OSC source IP
- Example: for //if apps, pass "/ReceivePort:{RcvPort}" as an argument
- The template is split following the Windows convention (CommandLineToArgvW): only double quotes group words containing spaces, and single quotes are literal characters passed through as-is. Behavior change in v8: templates that used single quotes to group words (for example 'a b') now split into separate arguments with the quote characters included; use double quotes instead
- Backslashes follow the CommandLineToArgvW rule (corrected in v9): a run of backslashes before a double quote yields half as many literal backslashes, and the quote is a literal character when the run is odd or a grouping toggle when it is even. Backslashes anywhere else are literal. Before this correction, a quoted path ending in a backslash (for example "C:\dir\") kept the quote open and swallowed the rest of the template; write such paths with a doubled trailing backslash ("C:\dir\\")

### 2.4 HMD Connection Detection (Phase 2)

Uses the methods from the Zenn article "Connection detection methods for PCVR software" (en129).
https://zenn.dev/en129/articles/a53e02b89de487
Full text: ~/workspace/your_files/x-reads/2026-12-01-zenn-en129-a53e02b89de487.md

Each streaming runtime uses a different proxy signal for "connected":

- Oculus (Air Link / Link): presence of process OculusDash. Cannot distinguish wireless from USB
- Steam Link: presence of process vrcompositor (since SteamVR itself starts upon connection)
- Virtual Desktop: presence of an Established TCP connection on local port 38840 owned by process VirtualDesktop.Streamer. Port 38810 appears to communicate continuously so it is not used. Blocking 38840 in a firewall prevents the connection from establishing
- PICO Connect: tail the newest pico_connect*.log in %APPDATA%\PICO Connect\logs; detect connect on lines containing "key: start_link," and disconnect on lines containing "type: DisconnectFromPeerDeviceRequest"

Implementation notes (Rust / Windows):
- Check process presence via process enumeration (sysinfo crate or Win32 Toolhelp APIs)
- Virtual Desktop detection uses iphlpapi TCP table lookup (matching owning PID, local port, and Established state)
- PICO detection reads appended log file data and matches strings
- Process and TCP monitoring default to 2-second polling as in the article. PICO log tailing is effectively event-driven
- The watcher thread waits out each interval in short slices so shutdown is prompt. When the PICO log directory or file disappears, the tailer resets fully; a log file that reappears is tailed from its end (as at startup), so an old start_link line is not read as a new connection

Per registered app, each HMD event (connect, disconnect) has an action: None, Start, or Stop. This allows any combination, including start on disconnect and stop on connect. Starting an already-running app and stopping an app that is not running are no-ops. As in 2.1, only apps launched by this tool are stopped.

Config migration: older config files stored four booleans (start on HMD connect, stop on HMD disconnect, start on SteamVR start, stop on SteamVR exit). On load, a true boolean becomes the matching action when that action is still None. The booleans are never written back, so an action the user later sets to None stays None.

### 2.5 SteamVR Start/Exit (Phase 3)

- Detect appearance and exit of process vrcompositor (and vrserver if needed)
- Per registered app, each SteamVR event (start, exit) has an action: None, Start, or Stop, same as the HMD events in 2.4. This allows stopping an app when SteamVR starts and starting an app when SteamVR exits
- HMD connection detection via Steam Link (2.4) and SteamVR detection overlap since both watch vrcompositor. Do not launch an already-running app twice

### 2.6 OSCQuery Fallback (on listen-port conflict)

- Trigger: only when binding the configured listen port fails with AddrInUse. The fixed-port path stays the normal path when the port is free.
- The fallback is automatic by default (user decision, 2026-12-01). The setting `auto_oscquery_fallback` defaults to on: fresh installs and config files that lack the field load as on, and an explicitly saved off stays off. With the setting on, a conflict is logged naming the process that owns the listen port (Windows UDP table lookup; if no process owns the port, possible with Windows excluded port ranges, the log says so instead of naming a process) and the fallback starts immediately. The in-app notification (log line and discovery status) is still shown; only the confirmation wait is skipped.
- With `auto_oscquery_fallback` off, the flow is notify-and-ask: the GUI names the owning process and asks for confirmation before the fallback starts. The "Auto OSCQuery fallback" checkbox in the GUI is where the setting is changed.
- Single-instance guard: a Windows named mutex keeps a second instance of this app from starting at all. If the listen port turns out to be held by this same app, the fallback is never offered; the user is only notified.
- In fallback mode the relay binds an ephemeral UDP port (port 0) and advertises it via OSCQuery: mDNS services `_osc._udp` and `_oscjson._tcp` with identical instance names, plus a small read-only HTTP server for the OSCQuery tree (`GET /`, `GET /?HOST_INFO`, `GET /avatar` with ACCESS 3). VRChat discovers the app and sends avatar OSC to the ephemeral port. The advertised instance name for both services is exactly "VRC Tool Switcher" (the same as the HOST_INFO NAME), so the name shown in VRChat's discovery notification reads cleanly. The single-instance guard prevents a second copy of this app; if the mDNS layer renames on a genuine conflict with another app, that is accepted and no extra disambiguation is added.
- The layer is thin on purpose: mDNS plus HTTP only. The raw-byte relay path is unchanged; packets are never parsed as OSC.
- The HTTP server thread blocks in accept (no polling); stopping the service wakes it with a throwaway connection to itself. Accept errors are logged (throttled) instead of being silently dropped
- mDNS hygiene: host records use a short TTL (120 s); stopping the relay unregisters the services, which sends goodbye (TTL=0) records.
- Duplicate-delivery guard: VRChat sends both to whoever holds the fixed port and to OSCQuery-discovered ports. While the fallback is active, apps that point at the configured listen port on a local host are skipped and warned about, because relaying to them would deliver every packet twice. "Local host" is one test shared by the relay loop and the GUI warnings: a loopback or unspecified address, "localhost", or this machine's LAN address, so the apps named in the warnings are exactly the apps that will be skipped
- No automatic switch-back: if the fixed port frees up mid-session, the relay stays in fallback mode. A manual "Retry fixed port" button stops the fallback and tries the fixed port again.
- Discovery status in the GUI (fallback mode): "Waiting for VRChat lookup", then "VRChat fetched the OSCQuery tree", then "Receiving packets", so a silent discovery failure (firewall, Public network profile, VPN) is visible instead of looking like a healthy relay.
- Advertised address override: the setting `advertised_address_override` (a string, empty by default and in config files without the field) pins the IPv4 address the fallback advertises, for multi-NIC or VPN setups where automatic detection picks the wrong interface. The value is applied when the fallback starts. A valid IPv4 address feeds every place the automatic address went: the mDNS registration, the HOST_INFO OSC_IP, the duplicate-delivery local-host test shared by the relay loop and the GUI warnings, and the fallback start log line. While an override is in effect it is the only address in the mDNS host records (the daemon's automatic insertion of every interface address is off); in automatic mode that insertion stays on, as before. Blank means automatic. Text that does not parse as an IPv4 address is never rewritten in the config; an error naming the text is logged at fallback start and the automatic address is used for that run

### 2.7 Folders (Grouping)

- Registered apps can be grouped into folders. Folders are purely organizational: they do not affect relay target selection, trigger actions, or the OSCQuery fallback
- The config stores an ordered list of folder names (`folders`) and a per-app `folder` field (empty means ungrouped). Config files written before this feature load with no folders and all apps ungrouped. An app whose folder name is not in the list (for example after a manual config edit) is shown as ungrouped
- In the GUI, each folder is a collapsible section in config order, followed by an "Ungrouped" section when ungrouped apps exist. When no folders exist, the list stays flat as before. Within a section, apps keep their config order
- Each app has a folder dropdown ("Ungrouped" plus every folder). Folders are created with a folder name field and a "Create Folder" button; empty and duplicate names are rejected with a log message
- An app can also be moved by dragging the grip handle at the right end of its row (six dots, 2 columns by 3 rows). Only the grip starts a drag; dragging from anywhere else in the row does nothing. While dragging, folder sections and the "Ungrouped" section are drop targets and the section under the pointer is highlighted; releasing over a section moves the app there, and releasing anywhere else changes nothing. Dropping onto the section the app already belongs to is a no-op, and dropping onto a collapsed folder header works without expanding it first. When no folders exist there are no drop targets
- Each folder section's management row normally shows buttons only: Rename, Delete folder, Start all, Stop all. Rename switches that folder's row into edit mode (a text field prefilled with the current name, plus OK and Cancel; runtime state only, one folder at a time, starting another folder's edit cancels the first). OK applies the rename, which updates every app that used the old name; empty and duplicate targets are rejected with a log message and the row stays in edit mode. Confirming the unchanged name is not a rejection: it just leaves edit mode. Cancel discards the edit. Delete removes the folder and makes its apps ungrouped; the apps themselves are not deleted
- Each folder section has "Start all" and "Stop all" buttons acting on every app in that folder, with the same rules as trigger actions (start only apps that are not running, stop only apps this launcher started)

## 3. GUI and Settings

- GUI uses egui. Shows the registered apps list grouped by folder (collapsible sections, flat when no folders exist; selection checkbox, button, name, "Relay" checkbox, Use OSC checkbox, OSC destination, folder dropdown, grip handle at the right end of the row for drag-and-drop into a folder section), Select all / Clear selection / Start selected / Stop selected buttons in the apps list header, folder create/rename/delete controls and per-folder Start all / Stop all buttons, listen port input, relay start/stop, RX/TX packet counts, and log view. Each app entry box fills the available width of the content area and resizes with the window; inside it, the name and file path fields expand to use the extra space while buttons, checkboxes, dropdowns, and the grip handle keep their natural sizes. The four per-event trigger actions (None/Start/Stop dropdowns) sit in a collapsible "Automation" subsection per app, laid out as a 2x2 grid (rows HMD and SteamVR, columns "On connect / start" and "On disconnect / stop"); the subsection is collapsed by default and its header shows a summary of the set actions, for example "Automation: HMD connect Start, SteamVR stop Start". The subsection also holds the app's Up and Down reorder buttons. While a deleted app can be restored, an "Undo delete" button sits next to "Add App". The top panel also has the "Start relay automatically on launch" checkbox next to "Auto OSCQuery fallback". Below them is an "Advertised address override" text field (blank placeholder "Automatic") whose hover text says it is for multi-NIC or VPN setups where the automatic address is wrong, and that a wrong value breaks discovery silently because VRChat will not find the app. Below them sit the "Stop launched apps when VRC Tool Switcher exits" checkbox, the Windows-only "Start on Windows login" and "Minimize to tray on close" checkboxes, and a row showing the config file path with an "Open folder" button. Each app row with Use OSC on has a "Send test packet" button next to its port field, and every app row has a "Browse" button next to its file path field. Each app's Automation subsection also holds its "Start on launch" checkbox. HMD and SteamVR status share the single status row in the top panel The "Relay" checkbox at the start of an app row is shown only when Use OSC is on for that app; when Use OSC is off, its host and port controls are disabled
- Settings are saved to a JSON file in the same folder as the exe. Loaded on startup and saved on change. Saves are debounced: the file is written once changes have settled for about half a second, and any pending save is flushed when the app exits. The write is atomic (write to a temp file in the same folder, then rename over the config), so a crash mid-write cannot truncate the config. If the config file is corrupted, start with default settings and report it (do not fail to start)
- Log timestamps use local time
- First-run surfacing: when the app starts with no registered apps, the log says how to register the first one and to press "Start Relay". When the relay starts (manually, by auto-start, or into the fallback) while no app has both "Use OSC" and "Relay" on, the log says so and names the two checkboxes, instead of forwarding to nobody silently. A listen port of 9000 (the earliest build's saved default, but also a value a user may set deliberately) is kept as saved; a log hint at load, and again when the port field is edited to 9000, notes that VRChat sends OSC on 9001 and receives on 9000
- Port roles are explained where they are entered: the listen port field's hover text says VRChat sends OSC to it (default 9001), that the relay listens there and forwards to the apps, and that VRChat itself receives OSC on port 9000. Each app's port field has hover text saying it is that app's own OSC receive port, where the relay sends forwarded packets — not a VRChat port
- The settings area shows the config file's full path in small muted text, with an "Open folder" button next to it that opens the containing folder in Explorer (Windows; the button is not shown on other platforms, the path still is)
- Start on Windows login: the setting `start_on_login` (default off) adds a "Start on Windows login" checkbox (Windows only). Turning it on writes the per-user Run value `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` named "VRC Tool Switcher" with the current exe path in double quotes; turning it off removes the value. If the registry write fails, the checkbox reverts and the failure is logged, so the UI never claims a state the registry does not have. On startup, when the setting is on, the value is reconciled: if it is missing or points at a different path (the exe was moved), it is rewritten and the update is logged. When the setting is off, startup does not touch the registry. The reconcile is a single registry read before the first frame and never blocks startup on failure
- Minimize to tray: the setting `minimize_to_tray` (default off) adds a "Minimize to tray on close" checkbox (Windows only). When on, a notification-area icon exists while the app runs; closing the window hides it instead of exiting, double-clicking the icon shows the window again, and the icon's menu has Show and Exit. Exit from the tray menu is a real exit (config flush and, when enabled, stop-on-exit both run). The icon and menu are hand-rolled on windows-sys with no new crates: a dedicated thread owns a hidden top-level window (never shown; a message-only window cannot become the foreground window, which the tray menu needs for reliable dismissal) and blocks in GetMessageW (no polling, no idle cost), and sends Show/Exit straight to the egui context as viewport commands, with a shared flag marking a tray Exit so the close handler does not hide the window instead. The shared-state pointer stored in the window's user data is cleared when shutdown begins and on WM_NCDESTROY, before the window is destroyed. The tray thread also registers the shell's TaskbarCreated broadcast message before the window is created; when Explorer restarts and the notification area loses the icon, the broadcast re-registers the icon with the same icon handle, so the icon does not silently disappear. The tray icon image is generated at runtime (a green square with six white dots, echoing the grip handle) because the exe has no icon resource; a real icon can replace it later. If the icon cannot be created, closing the window exits as usual and the failure is logged
- Config fields: listen port, watch interval, auto OSCQuery fallback (on/off, default on), relay auto-start (on/off, default off), stop launched apps on exit (on/off, default off), start on Windows login (on/off, default off), minimize to tray (on/off, default off), advertised address override (string, empty means automatic), array of folder names (in display order), array of registered apps (name, file path, args template, working directory, folder name or empty for ungrouped, use OSC on/off, OSC destination host/port/enabled, action on HMD connect, action on HMD disconnect, action on SteamVR start, action on SteamVR stop, start on launch on/off; each action is None, Start, or Stop)

## 4. Implementation Order

1. Phase 1: Core launcher + OSC routing + launch arguments (2.1-2.3). Draft implemented, under review
2. Phase 2: HMD connection detection and auto start/stop (2.4)
3. Phase 3: SteamVR start/exit detection and auto start/stop (2.5)
4. OSCQuery fallback on listen-port conflict (2.6)
5. Per-event trigger actions, per-app OSC opt-in, shell-association launching (v4)
6. Folders for grouping registered apps (v5)
7. OSCQuery fallback on by default, clean advertised instance name (v6)

## 5. Items to Check

Before implementation (download the free version of OscRaw and inspect its UI, since the lower section of the BOOTH description was not read):

1. Default listen port and whether it is configurable
2. Whether reverse direction (app -> VRChat) is relayed
3. How launched apps are handled when OscRaw exits (terminated or left running)

Phase 1 acceptance checks:

1. Run VRChat and two OSC apps simultaneously and confirm both receive OSC
2. Disable one app's relay and confirm only that app stops receiving
3. Confirm apps started from the launcher receive the right port number in arguments
4. Save settings, restart, and confirm entries and enabled/disabled states are restored
5. Confirm a clear error is shown when the listen port is already in use

Phase 2 and 3 acceptance checks can only be verified on real hardware (Quest 3 with streaming software, SteamVR). Test connect/disconnect and SteamVR start/exit directly in the user's environment.

## 6. References

- No Rust software with the same feature set was found in our search (as of 2026-12-01)
- Closest existing tool: osc-bridge (written in Go, config-file based, no GUI, no launcher). https://github.com/gizmo-ds/osc-bridge
- OscRaw is freeware but not open source. This project is a clean reimplementation of the functionality, not a reuse of OscRaw's code or binaries. Do not disassemble the binary or bundle its files

## 7. App.rs Refactoring (staged plan)

From the v12 review (S1): app.rs concentrates state management, trigger evaluation, folder operations, drag-and-drop, and most UI rendering. The staged plan below keeps behavior identical at each step:

1. Pure helpers out of app.rs (folder moves, reordering, delete/restore, id selection, and the effective-folder test) into src/app_state.rs, with their unit tests. Done in v13; the moved functions and tests are byte-identical apart from visibility. `apply_folder_op` stays in app.rs: it assembles an AppConfig from the app's fields and writes the results back, so it is not a pure helper and does not move mechanically.
2. Top panel and log panel rendering split into `show_top_panel` / `show_log_panel` methods on OscRelayApp. Done in v13; the panel code moved verbatim.
3. App-row layout: replace the fixed-pixel subtractions (tail_reserve, file_width) with measured widths or layout-driven sizing. Not done: it can change layout behavior at small window widths and high DPI scales, which needs real-machine resize checks this build environment cannot do.
4. Trigger evaluation and launch-action execution separated from the frame code. Not done: it touches the relay-before-apps start order and the trigger skip-log conditions, which need real-machine behavior checks.
