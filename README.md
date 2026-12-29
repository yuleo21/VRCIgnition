<div align="center">

<img src="assets/icon.svg" width="96" alt="VRC Ignition icon">

# VRC Ignition

**An ultra-lightweight launcher for VRChat, its companion tools, and OSC.**

[![Release](https://img.shields.io/github/v/release/yuleo21/VRCIgnition?include_prereleases&style=flat-square&color=5aaaFF&label=release)](https://github.com/yuleo21/VRCIgnition/releases)
[![License](https://img.shields.io/github/license/yuleo21/VRCIgnition?style=flat-square&color=5aaaFF)](LICENSE)

[Download](https://github.com/yuleo21/VRCIgnition/releases) · [Usage](#usage) · [Issues](https://github.com/yuleo21/VRCIgnition/issues)

</div>

VRC Ignition launches VRChat with saved presets, starts and stops companion tools, and relays OSC to them. Apps can also start and stop automatically on HMD connection, SteamVR events, and VRChat events. Closing the window leaves it running in the tray as a background process of a few MB, still monitoring and relaying.

> **Status:** Beta. The specification is [SPEC.md](SPEC.md).

## Features

- **Launch presets** — save launch options together with the apps to start alongside VRChat, and launch either a preset or a custom setup in one click
- **Multiple instances** — per-instance OSC port allocation, with every documented VRChat launch option reachable from dedicated controls
- **Companion apps** — register any file, organize it in folders, start and stop in bulk, and undo any settings change
- **Automation** — start or stop apps on HMD, SteamVR, and VRChat events, with delays and condition rules
- **OSC relay** — forwards VRChat's OSC to each app, with an OSCQuery fallback when the listen port is taken
- **Background mode** — close the window and keep monitoring and relaying from the tray, or run with no window at all

## Install

Download the Setup file, `VRCIgnition-Setup-<version>.exe`, from the Releases page and run it. Setup first asks for a language, English or Japanese. It remembers the choice for later runs and for the uninstaller. The Setup file is not code-signed, so Windows SmartScreen may warn when it is first run; choose "More info" and then "Run anyway" to continue.

| Item | What Setup does |
| --- | --- |
| Rights | Installs per-user, with no administrator rights |
| Install folder | `%LOCALAPPDATA%\Programs\VRC Ignition` |
| Shortcuts | Adds a Start Menu shortcut. A desktop shortcut is optional |
| Uninstaller | Registers one in Apps & Features |
| Config file | `config.json` lives next to the exe in the install folder |

If the app is already installed, running Setup again offers two choices:

| Choice | Effect |
| --- | --- |
| Repair | Reinstalls the program files. Settings are preserved |
| Uninstall | Removes the program files, then asks whether to remove the settings as well. The default is to keep them |

To build from source instead, run the built exe as-is, or install it with the PowerShell install script, see [DEVELOPMENT.md](DEVELOPMENT.md).

## Usage

### Launching VRChat

The status row at the top of the left column shows whether VRChat, SteamVR and the HMD are running or connected. The VRChat card below it has "Launch VRChat" and "Stop VRChat" buttons.

The launch target is found automatically through the Steam install. `launch.exe` is preferred. It is the Easy Anti-Cheat bootstrapper that Steam itself runs. `VRChat.exe` started directly would run in offline testing mode. You can also set a path by hand. When no exe is found, VRChat is launched through Steam. That launch is not tracked.

Launch options have dedicated controls:

- desktop mode
- FPS cap
- client profile
- custom OSC ports
- process and main thread priority
- debug and logging toggles
- MIDI device
- watch worlds and avatars
- screen size and fullscreen
- a world to join
- a free-text field for any other option

The option set follows VRChat's official Launch Options documentation.

### Launch presets

A launch preset saves launch options together with the apps to start alongside VRChat. Launching a preset starts its apps, then VRChat with the preset's options. One preset can be marked as the default for a one-click launch.

The "Launch setup" selector above the launch button chooses what a launch uses: the custom setup, or one of the presets. The launch-options editor below it edits whichever is selected, and its heading names that setup. A new preset copies the selected setup when it is created. Later changes to either side do not affect the other. The launch-presets card lists the presets and manages the selected one (duplicate, rename, delete, default); selection itself happens only in the "Launch setup" selector.

### Managing apps

**Adding and replacing.** Use "Add app" to register a file from a file-open dialog. The new entry is named after the picked file. Drag and drop works too: while files are dragged over the apps list, it darkens and shows a dashed frame with a plus in the center, and a file dropped there is added as a new entry. Dropping anywhere else adds nothing. To replace the file of an existing entry, use the "Browse" button next to its path. If the entry still has the name it got from its old file, it is renamed after the new file. A name you typed yourself is kept.

**File types.** Registered files do not have to be executables. Files such as `.py` scripts are opened through their Windows default association and tracked like directly started programs. Stopping an app stops its whole process tree, including programs that a script started under it. An app with no working directory set starts in the folder its file is in.

**Folders.** Create folders with the "Create folder" button. Each folder is a collapsible section with "Rename", "Delete" and "Start all" / "Stop all". Apps without a folder stay under "Ungrouped". To move an app, drag it by the grip handle (six dots) at the right end of its row onto a folder section, or use the folder dropdown in the row. Folders only organize the list. They do not change OSC relaying or trigger actions.

**Bulk start and stop.** Tick the checkbox at the start of a row, then use "Start selected" or "Stop selected" in the list header. "Select all" and "Clear selection" are next to them.

**Order.** Each row has ▲ and ▼ buttons next to "Order", beside its "Start when VRC Ignition launches" checkbox. They change the app's position in the list. Dragging a row by its grip handle reorders it too.

**Undo and redo.** Every change to the settings (adding, editing or deleting apps, folders and launch presets, and the settings themselves) can be undone with Ctrl+Z and redone with Ctrl+Y. The "Undo" and "Redo" buttons next to "Add app" do the same. Starting and stopping apps or the relay is not undone.

### OSC relay

The relay listens on UDP port 9001 by default. This is the port VRChat sends OSC to. If a config saved by an early version still has 9000, the app keeps that value and logs a hint about the two ports.

OSC relaying is optional per app. Each app has one "Relay" switch in its Details; turn it off for apps that only need launching. They are excluded from OSC relaying, and their host and port fields are hidden.

**Port already in use.** The app logs the name of the process holding the listen port. What happens next depends on the "Use OSCQuery fallback automatically" setting, which is on by default:

| "Use OSCQuery fallback automatically" | Result |
| --- | --- |
| On | The app falls back to OSCQuery reception on an ephemeral port |
| Off | The app asks for confirmation before falling back |

**Starting the relay on launch.** Turn on "Start relay when VRC Ignition launches" in the Settings card. If the port is in use and the fallback would need confirmation, the auto-start is skipped. The app does not ask at startup.

**Advertised address.** The OSCQuery fallback can advertise the wrong address, for example on a machine with several network adapters or a VPN. In that case, set "Advertised address override" under "Advanced" in the Settings card to the IPv4 address VRChat should be told about. Leave it blank for automatic detection. A wrong value means VRChat will not find the app at all.

**Test packet.** Apps with "Relay" on have a "Send test packet" button in their Details, next to the "Relay" switch. A "Sent" label shows next to the button for a few seconds. It sends a single OSC `/ping` packet to the app's host and port without starting VRChat. The log names the address the packet was sent to. UDP is fire-and-forget, so whether it arrived can only be checked on the receiving side.

### Automation

Each app has an action for each HMD, SteamVR and VRChat event: None, Start or Stop. VRChat starting and exiting are events too, next to the HMD and SteamVR events. The actions are set in the collapsible "Automation" subsection of each row. Its header shows the actions that are set.

Each action can carry a delay in seconds. The action then runs that long after the event. A waiting action is cancelled if the opposite event comes first, or if the app is started or stopped by hand.

**Condition rules.** The same subsection also holds condition rules, under "Conditions". Each rule sets one requirement per source (HMD, SteamVR, VRChat): Any, or the state the source must be in (Connected or Not connected for the HMD, Running or Not running for SteamVR and VRChat). When all of a rule's requirements hold at the same time, the rule runs its action (Start or Stop) once. A rule can carry a delay like the event actions; if a requirement stops holding first, the waiting action is cancelled.

To start an app when VRC Ignition launches, tick "Start when VRC Ignition launches" in the app's row, next to the order buttons. The relay auto-start runs first, so the relay is listening before those apps start.

### Background mode (--headless)

For a run with no window, start:

```powershell
VRCIgnition.exe --headless
```

Closing the window with "Close to tray" on also enters background mode: the window is destroyed and the same process keeps running. The tray icon reopens the window.

Background mode reads the same `config.json`. It runs process monitoring, automation triggers, OSC relay auto-start, and apps marked "Start when VRC Ignition launches". Runtime logs are appended to `headless.log` beside the config file; at startup, a log past 1 MiB is rotated to `headless.log.old`.

- To stop it when it was launched from a console, press Ctrl+C. The "Stop launched apps when VRC Ignition exits" setting is respected.
- It has no settings window and no update UI.
- When "Close to tray" is enabled, its tray icon remains available. "Show" hands the runtime back to a GUI window. "Exit" stops the service normally.

### Settings

**Launched apps on exit.** Closing the launcher leaves launched apps running by default. To stop them when the launcher exits, turn on "Stop launched apps when VRC Ignition exits".

**Windows options.** The settings area has these Windows-only options:

- "Start on Windows login" registers the app as a per-user logon task in Task Scheduler. It removes the task when turned off. If the exe moves, the task is updated on the next start.
- "Start in background mode" is available while "Start on Windows login" is on. With it on, the login start runs in background mode (no window) instead of opening the window. The window can be opened from the tray icon.
- "Close to tray" is on by default. Closing the window destroys it and the app keeps running in background mode (below), with its icon in the notification area. Double-click the icon to reopen the window. The icon's menu has "Show" and "Exit". Turn the option off if the X button should exit the app instead.

**Updates.** The settings area shows the current version and a "Check for updates" button. The app checks the GitHub Releases of this repository for a newer version. It checks at startup when the last successful check is more than 24 hours old, and on demand from the button. Choosing "Remind me next launch" on the update banner forces a check at the next startup, even inside that interval and with automatic checks off. When a newer version exists, the app says so with a tray balloon tip and a banner in the window. "Update now" in the banner downloads the release's Setup, verifies it and hands over to it. The app closes, Setup updates the installed copy and relaunches it. No manual download is needed. The checks read Releases through the anonymous GitHub API, so they only return results once the repository's releases are public.

**Language.** The interface is available in English and Japanese. It follows the Windows display language by default. The settings area can fix it to one language.

**Config file.** The settings area shows where the config file lives. Its "Open folder" button opens that folder in Explorer. If `config.json` cannot be parsed, it is renamed to `config.json.bak` and the app starts with default settings. The broken file is kept instead of being overwritten by the next save.

## For developers

- Building from source, building Setup locally and cutting a release: [DEVELOPMENT.md](DEVELOPMENT.md)
- Reporting bugs and sending pull requests: [CONTRIBUTING.md](CONTRIBUTING.md)

## References

The design and behavior of this tool are based on the works below.

- "Connection detection methods for PCVR software" by en129 (Zenn article): the source of the HMD connection detection methods in use. These are process presence for Oculus and SteamVR, the Virtual Desktop streamer TCP connection, and the PICO Connect log tailing. <https://zenn.dev/en129/articles/a53e02b89de487>
- VRChat Launch Options documentation (docs.vrchat.com/docs/launch-options, and the official VRChat wiki page of the same name): the launch option set and semantics behind the VRChat panel's controls.
- [VRChat OSC documentation](https://docs.vrchat.com/docs/osc-overview): the port layout this tool follows (VRChat sends OSC on UDP 9001 and receives on 9000) and the OSC enable setting in VRChat that the relay hints point at.
- [OSCQuery protocol](https://github.com/Vidvox/OSCQueryProposal): the discovery protocol behind the fallback receive mode. It uses an mDNS advertisement plus a small HTTP tree that VRChat reads to find the app.
- [OSC 1.0 specification](https://opensoundcontrol.stanford.edu/spec-1_0.html): the wire format of the test packet the app can send (address pattern, type tag string, 4-byte alignment).

## License

MIT. See [LICENSE](LICENSE).
