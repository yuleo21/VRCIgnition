# VRC Tool Switcher

A lightweight launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR events.

A launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR startup. Designed with minimal overhead as the primary goal.

## Status

In development. Initial draft for Phase 1 (core launcher, OSC routing, and launch arguments).
See [SPEC.md](SPEC.md) for the specification.

## Build

```
cargo build --release
```

Produces a single exe. Settings are saved to config.json in the same folder as the exe.
