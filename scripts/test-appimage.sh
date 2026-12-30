#!/usr/bin/env bash
# Runs an AppImage on a virtual screen with an empty home folder: its installer,
# its first start (the setup wizard) and its main window. Saves screenshots.
set -euo pipefail
image="$(realpath "$1")"
chmod +x "$image"

offset="$("$image" --appimage-offset)"
head -c "$offset" "$image" > "${TMPDIR:-/tmp}/opends5-runtime"
if readelf -d "${TMPDIR:-/tmp}/opends5-runtime" | grep -q NEEDED; then echo "its runtime needs libraries"; exit 1; fi
rm "${TMPDIR:-/tmp}/opends5-runtime"
echo "ok: static runtime"

HOME="$(mktemp -d)"
export HOME APPIMAGE_EXTRACT_AND_RUN="${APPIMAGE_EXTRACT_AND_RUN:-1}"
export XDG_RUNTIME_DIR="$HOME/run" XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
mkdir -m 700 "$XDG_RUNTIME_DIR"

"$image" --install-system --dry-run --yes > "$HOME/plan"
grep -q 'vdsd' "$HOME/plan" || { cat "$HOME/plan"; echo "no plan"; exit 1; }
echo "ok: the installer's plan"

# Never the vdsd of this computer.
export VDSD_SOCKET="$HOME/no-vdsd.sock" IMAGE="$image" LIBGL_ALWAYS_SOFTWARE=1
window() { # screenshot
  SHOT="$PWD/$1" timeout 100 dbus-run-session -- xvfb-run -a -s '-screen 0 1400x900x24' bash -c '
    "$IMAGE" & app=$!
    colors=0
    for _ in $(seq 30); do
      sleep 2
      kill -0 $app || { echo "it quit"; exit 1; }
      import -window root "$SHOT"
      colors="$(identify -format %k "$SHOT")"
      [ "$colors" -gt 200 ] && break
    done
    sleep 3; import -window root "$SHOT"
    pkill -P $app; kill $app 2>/dev/null
    echo "$colors colors on screen"
    [ "$colors" -gt 200 ]'
}
window linux-setup.png
echo "ok: setup wizard"
mkdir -p "$XDG_CONFIG_HOME/OpenDS5"
echo '{"setupSkipped":true}' > "$XDG_CONFIG_HOME/OpenDS5/settings.json"
window linux-main.png
echo "ok: main window"
