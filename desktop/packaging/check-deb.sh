#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Checks a ztop-desktop package the way people get it (decision 0083): its contents and
# metadata, an install with apt on a clean machine, the app starting from its installed desktop
# entry under a virtual display and drawing its window, then a purge that leaves nothing behind.
#
# Run as root on a clean, disposable Ubuntu 24.04 or later machine or container (CI uses the
# ubuntu:24.04 image), with xvfb, x11-utils, imagemagick, dbus, desktop-file-utils and
# appstream installed. The window's picture goes to SHOT (default dist/ztop-desktop-started.png).
#
#   desktop/packaging/check-deb.sh dist/ztop-desktop_<version>-<build>_<arch>.deb
set -euo pipefail
DEB="$(realpath "$1")"
SHOT="$(realpath -m "${SHOT:-dist/ztop-desktop-started.png}")"
[ "$(id -u)" -eq 0 ] || { echo "Run it as root." >&2; exit 1; }
fail() { echo "::error::$*"; exit 1; }
step() { echo "== $*"; }
export DEBIAN_FRONTEND=noninteractive
ID=dev.ztop.Desktop
dpkg -s ztop-desktop >/dev/null 2>&1 && fail "ztop-desktop is already installed; run this on a clean machine"

step "The package installs the app, its desktop entry, metadata and icons into /usr"
CONTENTS="$(dpkg-deb -c "$DEB")"
for f in ./usr/bin/ztop-desktop ./usr/share/applications/$ID.desktop ./usr/share/metainfo/$ID.metainfo.xml \
         ./usr/share/icons/hicolor/scalable/apps/$ID.svg ./usr/share/icons/hicolor/48x48/apps/$ID.png \
         ./usr/share/icons/hicolor/128x128/apps/$ID.png ./usr/share/icons/hicolor/256x256/apps/$ID.png \
         ./usr/share/doc/ztop-desktop/copyright; do
  grep -q " $f\$" <<<"$CONTENTS" || fail "the package is missing $f"
done
grep -E '^[^ ]+ [^ ]+ ' <<<"$CONTENTS" | grep -v ' root/root ' && fail "a file isn't owned by root"
grep -q 'etc/apt' <<<"$CONTENTS" && fail "the desktop package must not carry an apt source; ztop's does"
DEPENDS="$(dpkg-deb -f "$DEB" Depends)"
for lib in libgtk-4-1 libadwaita-1-0 libsecret-1-0; do
  grep -q "$lib" <<<"$DEPENDS" || fail "Depends doesn't name $lib: $DEPENDS"
done

step "apt installs it on a clean machine, with what it recommends, as people install it"
# GTK's recommended packages include the SVG loader that draws its symbolic icons. `ztop` is
# recommended too but isn't in this machine's sources, so apt leaves it out.
# Fresh package lists first, as on any machine: an old list can name versions the mirror has
# already replaced.
apt-get update -qq
apt-get install -y -qq "$DEB" >/dev/null
command -v ztop-desktop >/dev/null || fail "ztop-desktop isn't on PATH"
desktop-file-validate /usr/share/applications/$ID.desktop
appstreamcli validate --no-net --explain /usr/share/metainfo/$ID.metainfo.xml
EXEC="$(sed -n 's/^Exec=//p' /usr/share/applications/$ID.desktop)"
[ "$EXEC" = ztop-desktop ] || fail "the desktop entry starts '$EXEC'"
ICON="$(sed -n 's/^Icon=//p' /usr/share/applications/$ID.desktop)"
[ "$ICON" = "$ID" ] || fail "the desktop entry's icon is '$ICON'"

step "The app starts under a virtual display and draws its window"
# A fresh HOME, so the app starts with no saved hosts, as on first launch.
APPHOME="$(mktemp -d)"
LOG="$APPHOME/app.log"
trap 'rm -rf "$APPHOME"' EXIT
export HOME="$APPHOME" XDG_CONFIG_HOME="$APPHOME/.config" XDG_DATA_HOME="$APPHOME/.local/share"
mkdir -p "$(dirname "$SHOT")"
# The app runs exactly as its desktop entry says, in its own D-Bus session. The window must
# appear within 30 seconds and the app must still be running 5 seconds later.
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- sh -c '
  "$1" >"$2" 2>&1 &
  app=$!
  for _ in $(seq 60); do
    if xwininfo -root -tree | grep -q "\"zTop\""; then break; fi
    kill -0 "$app" 2>/dev/null || { echo "the app exited before drawing a window"; exit 1; }
    sleep 0.5
  done
  xwininfo -root -tree | grep -q "\"zTop\"" || { echo "no zTop window after 30 seconds"; exit 1; }
  sleep 5
  kill -0 "$app" 2>/dev/null || { echo "the app exited after drawing its window"; exit 1; }
  import -window root "$3"
  kill "$app"; wait "$app" 2>/dev/null || true
' sh "$EXEC" "$LOG" "$SHOT" || { cat "$LOG"; fail "ztop-desktop didn't start"; }
grep -i -E 'critical|panicked' "$LOG" && fail "the app logged a critical error or a panic"
[ -s "$SHOT" ] || fail "no picture of the window"
echo "window drawn: $SHOT"

step "Purge removes every file it installed"
apt-get purge -y -qq ztop-desktop >/dev/null
command -v ztop-desktop >/dev/null && fail "ztop-desktop is still on PATH after purge"
for f in /usr/share/applications/$ID.desktop /usr/share/metainfo/$ID.metainfo.xml \
         /usr/share/icons/hicolor/scalable/apps/$ID.svg /usr/share/doc/ztop-desktop; do
  [ -e "$f" ] && fail "$f is left after purge"
done
echo "ztop-desktop package checks passed"
