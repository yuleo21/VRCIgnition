# Contributing

Bug reports and pull requests are welcome.

## Before you start

- The specification is [SPEC.md](SPEC.md). If a change alters documented behavior, update SPEC.md in the same pull request.
- Building from source, installing a source build, building the Setup installer, and cutting a release are covered in [DEVELOPMENT.md](DEVELOPMENT.md).

## Building and testing

Prerequisites are listed in DEVELOPMENT.md: Rust (stable, MSVC toolchain) and Visual Studio Build Tools; NSIS is only needed to build the installer.

```
cargo build --release
cargo test
```

## Pull requests

- Keep each pull request to one topic.
- Make sure `cargo test` passes and the build produces no warnings.
- Commit messages follow Conventional Commits, for example `feat:`, `fix:`, `docs:`.
- Config handling must keep loading config.json files written by older versions; the existing tests in src/config.rs cover this.
- Keep code comments minimal: state what the code does and why, not how it got there.
