#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Builds zTop for Linux as a Flatpak from this checkout without the network (decision 0083),
# installs it for this user, and checks that it starts under a virtual display and draws its
# window. Needs flatpak and flatpak-builder, with elfutils (it strips with eu-strip) and
# librsvg2-common (its AppStream compose reads the SVG icon), plus xvfb, x11-utils, imagemagick
# and dbus-run-session; the GNOME runtime and SDK and the Rust extension come from Flathub.
# The window's picture goes to SHOT (default dist/ztop-desktop-flatpak.png).
#
#   desktop/packaging/flatpak/check-flatpak.sh
set -euo pipefail
cd "$(dirname "$0")/../../.."
SHOT="$(realpath -m "${SHOT:-dist/ztop-desktop-flatpak.png}")"
fail() { echo "::error::$*"; exit 1; }
step() { echo "== $*"; }
M=desktop/packaging/flatpak/dev.ztop.Desktop.yml
ID=dev.ztop.Desktop

step "cargo-sources.json matches desktop/Cargo.lock"
python3 -I desktop/packaging/flatpak/cargo-sources.py --check

step "The runtime, SDK and Rust extension the manifest names"
RUNTIME="$(sed -n "s/^runtime-version: '\(.*\)'$/\1/p" "$M")"
[ -n "$RUNTIME" ] || fail "no runtime-version in $M"
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y --noninteractive flathub "org.gnome.Platform//$RUNTIME" "org.gnome.Sdk//$RUNTIME"
# The Rust extension's branch follows the freedesktop SDK the GNOME SDK is built on.
BASE="$(flatpak info --user -m "org.gnome.Sdk//$RUNTIME" \
  | sed -n '/^\[Extension org.freedesktop.Sdk.Extension\]/,/^\[/s/^version *= *\(.*\)$/\1/p' | head -n1)"
[ -n "$BASE" ] || fail "can't tell which freedesktop SDK org.gnome.Sdk//$RUNTIME is built on"
flatpak install --user -y --noninteractive flathub "org.freedesktop.Sdk.Extension.rust-stable//$BASE"

step "flatpak-builder builds it offline and installs it"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
# rofiles-fuse needs FUSE, which containers and CI runners often lack; the build doesn't need it.
flatpak-builder --user --disable-rofiles-fuse --force-clean --install \
  --state-dir="$WORK/state" "$WORK/build" "$M"
flatpak info --user "$ID" >/dev/null || fail "$ID isn't installed"

step "The app starts under a virtual display and draws its window"
mkdir -p "$(dirname "$SHOT")"
LOG="$WORK/app.log"
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- sh -c '
  flatpak run --user "$1" >"$2" 2>&1 &
  app=$!
  for _ in $(seq 120); do
    if xwininfo -root -tree | grep -q "\"zTop\""; then break; fi
    kill -0 "$app" 2>/dev/null || { echo "the app exited before drawing a window"; exit 1; }
    sleep 0.5
  done
  xwininfo -root -tree | grep -q "\"zTop\"" || { echo "no zTop window after 60 seconds"; exit 1; }
  sleep 5
  kill -0 "$app" 2>/dev/null || { echo "the app exited after drawing its window"; exit 1; }
  import -window root "$3"
  kill "$app"; wait "$app" 2>/dev/null || true
' sh "$ID" "$LOG" "$SHOT" || { cat "$LOG"; fail "the Flatpak didn't start"; }
grep -E '\(ztop-desktop:[0-9]+\): .*CRITICAL|panicked' "$LOG" && fail "the app logged a critical error or a panic"
[ -s "$SHOT" ] || fail "no picture of the window"
echo "window drawn: $SHOT"
flatpak uninstall --user -y --noninteractive "$ID" >/dev/null
echo "ztop-desktop Flatpak checks passed"
