# VRC Tool Switcher

A lightweight launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR events.

A launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR startup. Designed with minimal overhead as the primary goal.

## Status

In development. Initial draft for Phase 1 (core launcher, OSC routing, and launch arguments).
See [SPEC.md](SPEC.md) for the specification.

If the OSC listen port is already in use, the app logs the name of the process holding it and falls back to OSCQuery reception on an ephemeral port. This automatic fallback is on by default (the "Auto OSCQuery fallback" setting); turn it off and the app asks for confirmation before falling back instead.

The relay can also start by itself on launch: turn on "Start relay automatically on launch". If the port is in use and the fallback would need confirmation, the auto-start is skipped instead of asking at startup.

Individual apps can start on launch too: tick "Start on launch" in an app's Automation subsection. The relay auto-start runs first, so the relay is listening before those apps start.

Closing the launcher leaves launched apps running by default. To stop them when the launcher exits, turn on "Stop launched apps when VRC Tool Switcher exits".

The settings area shows where the config file lives, with an "Open folder" button that opens that folder in Explorer.

Two Windows-only options sit next to it. "Start on Windows login" registers the app in the per-user Run key (and unregisters it when turned off); if the exe moves, the entry is updated on the next start. "Minimize to tray on close" puts an icon in the notification area: closing the window hides it there, double-clicking the icon brings it back, and the icon's menu has Show and Exit.

OSC is optional per app: turn off "Use OSC" for apps that only need launching, and they are excluded from OSC relaying. Each HMD and SteamVR event (connect, disconnect, start, stop) has its own action per app: None, Start, or Stop.

Registered files do not have to be executables. Files such as .py scripts are opened through their Windows default association and tracked like directly started programs. Stopping an app stops its whole process tree, including programs a script launch started under it. An app with no working directory set starts in the folder its file is in.

Use "Add App" to register a file from a file-open dialog; the new entry is named after the picked file. Drag and drop onto the list works too. To replace the file of an existing entry, use the "Browse" button next to its path (dropping a file onto the row does the same). If the entry still has the name it got from its old file, it is renamed after the new file; a name you typed yourself is kept.

Apps with "Use OSC" on have a "Send test packet" button next to their port. It sends a single OSC "/ping" packet to the app's host and port, so an address can be checked without starting VRChat. The log names the address the packet was sent to; UDP is fire-and-forget, so sending is all that can be confirmed.

If the OSCQuery fallback advertises the wrong address — for example on a machine with several network adapters or a VPN — set "Advertised address override" under "Advanced settings" in the top panel to the IPv4 address VRChat should be told about. Leave it blank for automatic detection, and note that a wrong value means VRChat will not find the app at all.

Registered apps can be grouped into folders, created with the "Create Folder" button. Each folder is a collapsible section with Rename, Delete, and Start all / Stop all; apps without a folder stay under "Ungrouped". To move an app, drag it by the grip handle (six dots) at the right end of its row onto a folder section, or use the folder dropdown in the row. Folders only organize the list and do not change OSC relaying or trigger actions.

Apps can also be started or stopped in bulk by selection: tick the checkbox at the start of a row, then use Start selected / Stop selected in the list header (Select all and Clear selection sit next to them). Per-app HMD and SteamVR trigger actions live in the collapsible "Automation" subsection of each row, which shows the set actions in its header. The same subsection has Up and Down buttons that change the app's position in the list.

Deleting an app can be undone: after a delete, "Undo delete" appears next to "Add App" and restores the app where it was. Only the last deleted app can be restored.

The relay listens on UDP port 9001 by default, the port VRChat sends OSC to. If a config saved by an early version still has 9000, the app keeps the value but logs a hint about the two ports.

## Build

```
cargo build --release
```

Produces a single exe. Settings are saved to config.json in the same folder as the exe. If config.json cannot be parsed, it is renamed to config.json.bak and the app starts with default settings, so the broken file is kept instead of being overwritten by the next save.

## References

The design and behavior of this tool were based on the works below.

- OscRaw (//if, "Osushiro") — the relay and launcher behavior was designed with OscRaw's behavior as a reference; nothing from OscRaw itself is used. https://commentedout-if.booth.pm/items/5108127
- "Connection detection methods for PCVR software" by en129 (Zenn article) — the source of the HMD connection detection methods in use: process presence for Oculus and SteamVR, the Virtual Desktop streamer TCP connection, and the PICO Connect log tailing. https://zenn.dev/en129/articles/a53e02b89de487
- VRChat OSC documentation — the port layout this tool follows (VRChat sends OSC on UDP 9001 and receives on 9000) and the OSC enable setting in VRChat that the relay hints point at. (No URL recorded in this repository.)
- OSCQuery protocol — the discovery protocol behind the fallback receive mode: mDNS advertisement plus a small HTTP tree that VRChat reads to find the app. (No URL recorded in this repository.)
- OSC 1.0 specification — the wire format of the test packet the app can send (address pattern, type tag string, 4-byte alignment). (No URL recorded in this repository.)
