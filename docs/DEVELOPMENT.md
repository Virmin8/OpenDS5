# Developing OpenDS5

OpenDS5 2.0: the same app and look as 1.11, with Rust in place of Electron,
the C++ `vdsd` and the C# audio helper. The interface is still React, shown by
the system's own web view through [Tauri](https://tauri.app).

## What is where

| Folder | What it is | Replaces |
| --- | --- | --- |
| `app/src` | The interface | `ds5-bridge/companion/src/renderer` |
| `app/src-tauri` | Window, tray, notifications, calls from the interface | `companion/src/main/main.ts` |
| `crates/app-core` | Settings, profiles, controller logic, games, updates, sound, pairing | the rest of `companion/src/main`, `native/AudioHelper` |
| `crates/vdsd` | The service and `vdsctl`, for Linux and Windows | `vds/src`, `vds/src/platform` |
| `crates/vds-core` | Its config, control protocol and companion commands | |
| `crates/vds-protocol` | The controller's reports and audio | |
| `crates/vds-usbip` | The virtual USB controller | |
| `crates/parity` | Compares all of that with the C++ original | |
| `installer` | Sets up `vdsd`, on both systems | |
| `packaging/arch` | The pacman package | |

## Building

Linux needs Rust, Node, `dbus`, `opus`, `gtk3` and `webkit2gtk-4.1`.

```bash
(cd app && npm ci)

# Arch package
(cd packaging/arch && makepkg -si)

# AppImage; NO_STRIP is for Arch, whose libraries linuxdeploy cannot strip
scripts/collect-resources.sh
(cd app && NO_STRIP=true npx tauri build --config src-tauri/tauri.bundle.json)

# Windows installer, in Git Bash
scripts/collect-resources-windows.sh
(cd app && npx tauri build --target x86_64-pc-windows-msvc --config src-tauri/tauri.windows-installer.json)
```

Settings stay where 1.x has them (`~/.config/OpenDS5`, `%APPDATA%\OpenDS5`),
so both can use them, but not at the same time. `OPENDS5_USER_DATA` names
another folder; such a copy also runs beside an installed one.

## Testing

```bash
cargo test --profile checks       # everything, including the comparisons
cargo clippy --all-targets
(cd app && npm test && npm run typecheck)
bash installer/tests/run-tests.sh
```

The comparisons run the same random input through this code and the original.
They need the 1.11 source (tag `v1.11.0`, with its submodule) in `../OpenDS5`; `VDS_CPP_DIR` names another folder
for the C++ part.

`app/dev/mock-vdsd.py` stands in for `vdsd` and a controller, to try the app
without either.

## Releasing

1. Set the version in `app/src-tauri/Cargo.toml`, `app/package.json` and
   `packaging/arch/PKGBUILD`, and add a section to `CHANGELOG.md`.
2. Push to `main`: GitHub builds, tests and starts the app on Linux and Windows.
3. Tag it `vX.Y.Z`. The same build runs again and publishes the release.

The names of the release's files must stay: the updaters of all versions look
for them, and `opends5.db` makes every release a pacman repository.
