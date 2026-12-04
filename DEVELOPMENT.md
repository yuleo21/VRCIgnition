# Development

For maintainers: building VRC Ignition from source, installing a source build, building the Setup installer locally, and cutting releases. Installing from a Release is covered in [README.md](README.md).

## Prerequisites

- To build the app: Rust (install with rustup; the stable MSVC toolchain) and Visual Studio Build Tools with the C++ workload, which provides the MSVC linker and libraries the MSVC target needs.
- To build the installer exe as well: NSIS (makensis). On Windows it can be installed with winget: `winget install NSIS.NSIS`.

## Building the app

```
cargo build --release
```

Produces a single exe, VRCIgnition.exe, which can be run as-is. Settings are saved to config.json in the same folder as the exe.

Run `VRCIgnition.exe --headless` to start the runtime without creating a window. It uses the same config file and appends logs to `headless.log` beside it. Ctrl+C requests a graceful exit when the process is attached to a console. If the config enables minimize-to-tray, the lightweight native tray icon remains available; Show hands the runtime back to a GUI process, and Exit follows the normal shutdown settings.

## Installing a source build

A source build produces the same exe directly, with two ways to run it:

- **Run it as-is**: the built exe runs from any folder. Nothing is installed; settings are saved to config.json in the same folder as the exe. This standalone exe is not published on the Releases page — building from source is how it is obtained.
- **Install script**: with VRCIgnition.exe next to it, or from the repository root after a build, run `powershell -ExecutionPolicy Bypass -File .\Install-VRCIgnition.ps1`. It copies the exe into %LOCALAPPDATA%\Programs\VRC Ignition, adds the Start Menu shortcut, and registers the app in Apps & Features with Uninstall-VRCIgnition.ps1 as the uninstaller. Existing config.json in the install folder is kept.

The PowerShell install scripts in the repository root are the install route for builds from source.

## Building the Setup installer locally

For a local Setup build, one command does all of the above: run `.\build-setup.ps1` from the repository root. It reads the version from Cargo.toml, runs the release build (skip that step with `-SkipBuild` when the exe is already fresh), finds makensis (on the PATH or in the standard NSIS install folders) and writes `VRCIgnition-Setup-<version>.exe` in the repository root.

Manually, the installer exe is built from the same tree with makensis: `makensis -DPRODUCT_VERSION=<the Cargo package version> -DINPUT_EXE=target\x86_64-pc-windows-msvc\release\VRCIgnition.exe -DOUTFILE=VRCIgnition-Setup.exe installer\VRCIgnition.nsi`. The INPUT_EXE path in that example is the cross-build output path; after a plain `cargo build --release` on Windows the exe is at `target\release\VRCIgnition.exe` instead — pass whichever path the build produced.

## Releasing

Releases are automated: pushing a version tag (for example `v1.0.0`) runs the release workflow (`.github/workflows/release.yml`) on a Windows runner, which sets the version from the tag, builds the exe and the installer, and publishes the Release with the Setup exe and notes generated from the commits since the previous tag. A tag with a prerelease suffix (for example `v1.0.0-beta.1`) is published as a prerelease. A Release publishes the Setup exe only; the plain exe is not published.

The workflow file lives at `.github/workflows/release.yml`. It cannot be changed through the automated push route used for the rest of the tree (GitHub requires the workflow scope for workflow files), so edits to it are committed from a regular clone.

From a clean checkout on `main`, run one command with an exact version or a bump word:

```
.\release.ps1 1.0.0
.\release.ps1 patch
```

The script sets the Cargo package version, refreshes Cargo.lock, commits as `chore: release v<version>`, tags `v<version>` and pushes both. The tag push does the rest: the release workflow builds the exe and the installer and publishes the Release with notes generated from the commits since the previous tag. Add `-Yes` to skip the confirmation. This script is the only supported way to cut a release, so the tag and the Cargo version cannot drift.
