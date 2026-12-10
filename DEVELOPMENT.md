# Development

This file is for maintainers. It covers building VRC Ignition from source, installing a source build, building Setup locally, and cutting releases. To install from a Release, see [README.md](README.md#install). To contribute, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Prerequisites

| To do this | You need |
| --- | --- |
| Build the app | Rust (the stable MSVC toolchain, installed with [rustup](https://rustup.rs/)) and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the C++ workload. The workload provides the MSVC linker and libraries that the MSVC target needs |
| Also build Setup | [NSIS](https://nsis.sourceforge.io/Download) (`makensis`). On Windows, install it with `winget install NSIS.NSIS` |

## Building the app

```powershell
cargo build --release
```

This produces a single exe, `VRCIgnition.exe`, which can be run as-is. Settings are saved to `config.json` in the same folder as the exe.

To run the app without a window, see [Headless mode](README.md#headless-mode) in README.md.

## Installing a source build

A source build gives you `VRCIgnition.exe`. You can use it in two ways.

### Run it as-is

The built exe runs from any folder. Nothing is installed. Settings are saved to `config.json` in the same folder as the exe. This standalone exe is not published on the Releases page. Building from source is how you get it.

### Use the install script

Run the script with `VRCIgnition.exe` next to it, or from the repository root after a build:

```powershell
powershell -ExecutionPolicy Bypass -File .\Install-VRCIgnition.ps1
```

The script copies the exe into `%LOCALAPPDATA%\Programs\VRC Ignition`, adds the Start Menu shortcut, and registers the app in Apps & Features with `Uninstall-VRCIgnition.ps1` as the uninstaller. An existing `config.json` in the install folder is kept.

## Building Setup locally

### With the script

Run `.\build-setup.ps1` from the repository root. It does the following:

1. Reads the version from `Cargo.toml`.
2. Runs the release build. Skip this step with `-SkipBuild` when the exe is already fresh.
3. Finds `makensis`, on the PATH or in the standard NSIS install folders.
4. Writes `VRCIgnition-Setup-<version>.exe` in the repository root.

### With makensis directly

Setup is built from the same tree with `makensis`:

```powershell
makensis -DPRODUCT_VERSION=<version> -DINPUT_EXE=target\x86_64-pc-windows-msvc\release\VRCIgnition.exe -DOUTFILE=VRCIgnition-Setup.exe installer\VRCIgnition.nsi
```

`<version>` is the Cargo package version. The `INPUT_EXE` path in this example is the cross-build output path. After a plain `cargo build --release` on Windows, the exe is at `target\release\VRCIgnition.exe` instead. Pass whichever path the build produced.

## Releasing

Releases are automated. Pushing a version tag, for example `v1.0.0`, runs the release workflow (`.github/workflows/release.yml`) on a Windows runner. The workflow does the following:

1. Sets the version from the tag.
2. Builds the exe and Setup.
3. Publishes the Release with Setup and notes generated from the commits since the previous tag.

A tag with a prerelease suffix, for example `v1.0.0-beta.1`, is published as a prerelease. A Release publishes Setup only. The plain exe is not published.

### Cutting a release

From a clean checkout on `main`, run one command with an exact version or a bump word (`patch`, `minor`, or `major`):

```powershell
.\release.ps1 1.0.0
.\release.ps1 patch
```

The script sets the Cargo package version, refreshes `Cargo.lock`, commits as `chore: release v<version>`, tags `v<version>` and pushes both. The tag push starts the release workflow. Add `-Yes` to skip the confirmation.

This script is the only supported way to cut a release, so the tag and the Cargo version cannot drift.



### Editing the workflow file

`.github/workflows/release.yml` cannot be changed through the automated push route used for the rest of the tree, because GitHub requires the workflow scope for workflow files. Commit edits to it from a regular clone.
