# VRC Tool Switcher

A lightweight launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR events.

A launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR startup. Designed with minimal overhead as the primary goal.

## Status

In development. Initial draft for Phase 1 (core launcher, OSC routing, and launch arguments).
See [SPEC.md](SPEC.md) for the specification.

If the OSC listen port is already in use, the app names the process holding it and can fall back to OSCQuery reception on an ephemeral port after confirmation. Automatic fallback is an opt-in setting and is off by default.

OSC is optional per app: turn off "Use OSC" for apps that only need launching, and they are excluded from OSC relaying. Each HMD and SteamVR event (connect, disconnect, start, stop) has its own action per app: None, Start, or Stop.

Registered files do not have to be executables. Files such as .py scripts are opened through their Windows default association and tracked like directly started programs.

## Build

```
cargo build --release
```

Produces a single exe. Settings are saved to config.json in the same folder as the exe.
