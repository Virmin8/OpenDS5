#!/usr/bin/env bash
# Builds vdsd.exe and vdsctl.exe, and collects what the Windows app needs
# beside it into resources/. Takes the Rust target, by default MSVC's.
set -euo pipefail
cd "$(dirname "$0")/.."
target="${1:-x86_64-pc-windows-msvc}"
out=resources
folder="$(cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/; s/\\\\/\//g')"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' app/src-tauri/Cargo.toml | head -n 1)"

VDS_VERSION="$version" cargo build --release --locked --target "$target" -p vdsd

rm -rf "$out"
mkdir -p "$out/installer/windows" "$out/vds-win"
cp installer/windows/opends5-setup.ps1 "$out/installer/windows/"
cp "$folder/$target/release/vdsd.exe" "$folder/$target/release/vdsctl.exe" \
  vds/windows/install_dependencies.ps1 "$out/vds-win/"
cp app/src/renderer/assets/test-speaker-tone-silence-tail.mp3 "$out/test-speaker-tone.mp3"
echo "Collected in $out/"
