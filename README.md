# VRC Ignition

A lightweight VRChat launcher with launch presets, companion tools and OSC relay, plus automatic start/stop on HMD connection, SteamVR and VRChat events.

A launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR startup. Designed with minimal overhead as the primary goal.

## Status

In development. See [SPEC.md](SPEC.md) for the specification.

If the OSC listen port is already in use, the app logs the name of the process holding it and falls back to OSCQuery reception on an ephemeral port. This automatic fallback is on by default (the "Auto OSCQuery fallback" setting); turn it off and the app asks for confirmation before falling back instead.

The relay can also start by itself on launch: turn on "Start relay automatically on launch". If the port is in use and the fallback would need confirmation, the auto-start is skipped instead of asking at startup.

Individual apps can start on launch too: tick "Start on launch" in an app's Automation subsection. The relay auto-start runs first, so the relay is listening before those apps start.

The app can also launch VRChat itself. The VRChat section at the top of the window shows whether VRChat is running and has Launch VRChat and Stop VRChat buttons. The launch target is found automatically through the Steam install (launch.exe, the Easy Anti-Cheat bootstrapper Steam itself runs, is preferred; VRChat.exe started directly would run in offline testing mode); a path can also be set by hand. When no exe is found, VRChat is launched through Steam instead (that launch is not tracked). Launch options have dedicated controls — desktop mode, FPS cap, client profile, custom OSC ports, process and main thread priority, debug and logging toggles, MIDI device, watch worlds/avatars, screen size and fullscreen, a world to join, plus a free-text field for any other option. The option set follows VRChat's official Launch Options documentation.

Launch presets save a set of those options together with the apps to start alongside VRChat: launching a preset starts its apps, then VRChat with the preset's options. One preset can be marked as the default for a one-click launch. The panel's own controls are a separate "custom" setup that presets are copied from when created; later changes to either side do not affect the other.

VRChat starting and exiting are automation events too: each app can Start or Stop when VRChat starts or exits, next to the HMD and SteamVR events in its Automation subsection.

Closing the launcher leaves launched apps running by default. To stop them when the launcher exits, turn on "Stop launched apps when VRC Ignition exits".

The settings area shows where the config file lives, with an "Open folder" button that opens that folder in Explorer. It also shows the current version with a "Check for updates" button: the app checks the GitHub Releases of this repository for a newer version (at startup when the last successful check is over 24 hours old, and on demand from that button), and when one exists it says so with a tray balloon tip and a banner in the window. "Update now" in the banner downloads the release installer, verifies it, and hands over to it — the app closes, the installer updates the installed copy and relaunches it, with no manual download step. (The checks read the Releases through the anonymous GitHub API, so they only return results once the repository's releases are public.) The interface is in Japanese; its strings live in locales/ja.json in the repository.

Two Windows-only options sit next to it. "Start on Windows login" registers the app in the per-user Run key (and unregisters it when turned off); if the exe moves, the entry is updated on the next start. "Minimize to tray on close" puts an icon in the notification area: closing the window hides it there, double-clicking the icon brings it back, and the icon's menu has Show and Exit.

OSC is optional per app: turn off "Use OSC" for apps that only need launching, and they are excluded from OSC relaying. Each HMD, SteamVR, and VRChat event has its own action per app: None, Start, or Stop.

Registered files do not have to be executables. Files such as .py scripts are opened through their Windows default association and tracked like directly started programs. Stopping an app stops its whole process tree, including programs a script launch started under it. An app with no working directory set starts in the folder its file is in.

Use "Add App" to register a file from a file-open dialog; the new entry is named after the picked file. Drag and drop onto the list works too. To replace the file of an existing entry, use the "Browse" button next to its path (dropping a file onto the row does the same). If the entry still has the name it got from its old file, it is renamed after the new file; a name you typed yourself is kept.

Apps with "Use OSC" on have a "Send test packet" button next to their port. It sends a single OSC "/ping" packet to the app's host and port, so an address can be checked without starting VRChat. The log names the address the packet was sent to; UDP is fire-and-forget, so sending is all that can be confirmed.

If the OSCQuery fallback advertises the wrong address — for example on a machine with several network adapters or a VPN — set "Advertised address override" under "Advanced settings" in the top panel to the IPv4 address VRChat should be told about. Leave it blank for automatic detection, and note that a wrong value means VRChat will not find the app at all.

Registered apps can be grouped into folders, created with the "Create Folder" button. Each folder is a collapsible section with Rename, Delete, and Start all / Stop all; apps without a folder stay under "Ungrouped". To move an app, drag it by the grip handle (six dots) at the right end of its row onto a folder section, or use the folder dropdown in the row. Folders only organize the list and do not change OSC relaying or trigger actions.

Apps can also be started or stopped in bulk by selection: tick the checkbox at the start of a row, then use Start selected / Stop selected in the list header (Select all and Clear selection sit next to them). Per-app HMD, SteamVR, and VRChat trigger actions live in the collapsible "Automation" subsection of each row, which shows the set actions in its header. Each action can carry a delay in seconds: the action then runs that long after the event, and a waiting action is cancelled if the opposite event comes first or the app is started or stopped by hand. The same subsection has Up and Down buttons that change the app's position in the list.

Deleting an app can be undone: after a delete, "Undo delete" appears next to "Add App" and restores the app where it was. Only the last deleted app can be restored.

The relay listens on UDP port 9001 by default, the port VRChat sends OSC to. If a config saved by an early version still has 9000, the app keeps the value but logs a hint about the two ports.

## Install

The installer is the published form: download VRCIgnition-Setup from the Releases page and run it. It first offers a language choice (English or Japanese, remembered for later runs and for the uninstaller). It installs per-user (no administrator rights) into %LOCALAPPDATA%\Programs\VRC Ignition, adds a Start Menu shortcut (a desktop shortcut is optional), and registers an uninstaller in Apps & Features. config.json lives next to the exe in the install folder. Running the installer when the app is already installed offers Repair (reinstalls the program files; settings are preserved) or Uninstall. Uninstalling removes the program files and asks whether to remove the settings as well (default: keep them).

A source build (see Build) produces the same exe directly, with two more ways to run it:

- **Run it as-is**: the built exe runs from any folder. Nothing is installed; settings are saved to config.json in the same folder as the exe. This standalone exe is not published on the Releases page — building from source is how it is obtained.
- **Install script**: with VRCIgnition.exe next to it, or from the repository root after a build, run `powershell -ExecutionPolicy Bypass -File .\Install-VRCIgnition.ps1`. It copies the exe into %LOCALAPPDATA%\Programs\VRC Ignition, adds the Start Menu shortcut, and registers the app in Apps & Features with Uninstall-VRCIgnition.ps1 as the uninstaller. Existing config.json in the install folder is kept.

## Build

Requirements:

- To build the app: Rust (install with rustup; the stable MSVC toolchain) and Visual Studio Build Tools with the C++ workload, which provides the MSVC linker and libraries the MSVC target needs.
- To build the installer exe as well: NSIS (makensis). On Windows it can be installed with winget: `winget install NSIS.NSIS`.

```
cargo build --release
```

Produces a single exe, VRCIgnition.exe, which can be run as-is. Manually, the installer exe is built from the same tree with makensis: `makensis -DPRODUCT_VERSION=<the Cargo package version> -DINPUT_EXE=target\x86_64-pc-windows-msvc\release\VRCIgnition.exe -DOUTFILE=VRCIgnition-Setup.exe installer\VRCIgnition.nsi`. The INPUT_EXE path in that example is the cross-build output path; after a plain `cargo build --release` on Windows the exe is at `target\release\VRCIgnition.exe` instead — pass whichever path the build produced. A Release publishes the Setup exe only; the plain exe is not published. The PowerShell install scripts in the repository root are the install route for builds from source. Settings are saved to config.json in the same folder as the exe. If config.json cannot be parsed, it is renamed to config.json.bak and the app starts with default settings, so the broken file is kept instead of being overwritten by the next save.

For a local Setup build, one command does all of the above: run `.\build-setup.ps1` from the repository root. It reads the version from Cargo.toml, runs the release build (skip that step with `-SkipBuild` when the exe is already fresh), finds makensis (on the PATH or in the standard NSIS install folders) and writes `VRCIgnition-Setup-<version>.exe` in the repository root.

Releases are automated: pushing a version tag (for example `v1.0.0`) runs the release workflow (`.github/workflows/release.yml`) on a Windows runner, which sets the version from the tag, builds the exe and the installer, and publishes the Release with the Setup exe and notes generated from the commits since the previous tag. A tag with a prerelease suffix (for example `v1.0.0-beta.1`) is published as a prerelease. Maintainers create tags with release.ps1 — see Releasing below.

## Releasing

For maintainers. From a clean checkout on `main`, run one command with an exact version or a bump word:

```
.\release.ps1 1.0.0
.\release.ps1 patch
```

The script sets the Cargo package version, refreshes Cargo.lock, commits as `chore: release v<version>`, tags `v<version>` and pushes both. The tag push does the rest: the release workflow builds the exe and the installer and publishes the Release with notes generated from the commits since the previous tag. Add `-Yes` to skip the confirmation. This script is the only supported way to cut a release, so the tag and the Cargo version cannot drift.

## References

The design and behavior of this tool were based on the works below.

- "Connection detection methods for PCVR software" by en129 (Zenn article) — the source of the HMD connection detection methods in use: process presence for Oculus and SteamVR, the Virtual Desktop streamer TCP connection, and the PICO Connect log tailing. https://zenn.dev/en129/articles/a53e02b89de487
- VRChat Launch Options documentation (docs.vrchat.com/docs/launch-options, and the official VRChat wiki page of the same name) — the launch option set and semantics behind the VRChat panel's controls.
- VRChat OSC documentation — the port layout this tool follows (VRChat sends OSC on UDP 9001 and receives on 9000) and the OSC enable setting in VRChat that the relay hints point at. (No URL recorded in this repository.)
- OSCQuery protocol — the discovery protocol behind the fallback receive mode: mDNS advertisement plus a small HTTP tree that VRChat reads to find the app. (No URL recorded in this repository.)
- OSC 1.0 specification — the wire format of the test packet the app can send (address pattern, type tag string, 4-byte alignment). (No URL recorded in this repository.)
