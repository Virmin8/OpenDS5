#!/usr/bin/env bash
# Builds vdsd and vdsctl, and collects what the app needs beside it into
# resources/: the system installer and the files it installs.
set -euo pipefail
cd "$(dirname "$0")/.."
out=resources
target="$(cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' app/src-tauri/Cargo.toml | head -n 1)"

VDS_VERSION="$version" cargo build --release --locked -p vdsd

rm -rf "$out"
mkdir -p "$out/installer" "$out/vds-bin"
install -m 0755 installer/opends5-install "$out/installer/"
install -m 0755 "$target/release/vdsd" "$target/release/vdsctl" vds/override-bluetoothd.sh "$out/vds-bin/"
install -m 0644 vds/vdsd.service.in vds/99-vds-dualsense-udev.rules \
  vds/99-vds-dualsense-wireplumber.conf "$out/vds-bin/"
install -m 0644 app/src-tauri/icons/256x256.png "$out/icon.png"
install -m 0644 app/src/renderer/assets/test-speaker-tone-silence-tail.mp3 "$out/test-speaker-tone.mp3"

# The app reinstalls the driver only when this changes. The vdsd binary carries
# the version, so hashing that would ask for a password at every release.
find crates/vds-protocol crates/vds-core crates/vds-usbip crates/vdsd vds -type f -not -path '*/tests/*' -not -path '*/windows/*' -print0 |
  LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1 > "$out/vds-bin/SOURCE_HASH"
echo "Collected in $out/"
