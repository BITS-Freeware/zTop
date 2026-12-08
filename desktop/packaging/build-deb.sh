#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Builds zTop for Linux, the desktop app, as a Debian package for this machine's architecture
# (decision 0083).
#
#   desktop/packaging/build-deb.sh [--build N] [--out DIR] [--skip-build]
#
# Writes DIR/ztop-desktop_<version>-<build>_<arch>.deb (default DIR: dist) and a .sha256 beside
# it. The version is the release's, from the root Cargo.toml, as the Arch package uses; the
# build number defaults to the commit count. With --skip-build it packages the release binary
# already in desktop/target/.
#
# Build on Ubuntu 24.04: the app needs libadwaita 1.5, so the package runs on Ubuntu 24.04 and
# later and Debian 13 and later, not Debian 12. CI builds each architecture natively, so
# dpkg-shlibdeps can read the binary.
#
# The package carries no apt source of its own. It recommends `ztop`, whose package installs
# the apt repository, so a machine that installs both gets both through `apt upgrade`.
set -euo pipefail
cd "$(dirname "$0")/../.."

usage() { sed -n '4,19p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
BUILD=""; OUT="dist"; SKIP_BUILD=0
while [ $# -gt 0 ]; do
  case "$1" in
    --build) BUILD="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    -h|--help) usage ;;
    *) echo "Unknown option $1" >&2; usage ;;
  esac
done
[ "$(uname)" = "Linux" ] || { echo "build-deb.sh runs on Linux." >&2; exit 1; }
for tool in dpkg-deb dpkg-shlibdeps rsvg-convert; do
  command -v "$tool" >/dev/null || { echo "$tool is missing: apt install dpkg-dev librsvg2-bin" >&2; exit 1; }
done

VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
[ -n "$VERSION" ] || { echo "No version in Cargo.toml's [workspace.package]" >&2; exit 1; }
if [ -z "$BUILD" ]; then
  BUILD="$(git rev-list --count HEAD 2>/dev/null)" || { echo "Not a git checkout; give --build N" >&2; exit 1; }
fi
case "$BUILD" in ''|*[!0-9]*) echo "--build must be a number" >&2; exit 2 ;; esac
ARCH="$(dpkg --print-architecture)"
PACKAGE_VERSION="$VERSION-$BUILD"

if [ "$SKIP_BUILD" -eq 0 ]; then
  cargo build --release --locked --manifest-path desktop/Cargo.toml -p ztop-desktop
fi
BIN="desktop/target/release/ztop-desktop"
[ -x "$BIN" ] || { echo "No release ztop-desktop at $BIN" >&2; exit 1; }

P=desktop/packaging
ID=dev.ztop.Desktop
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"
install -d "$ROOT/DEBIAN" "$ROOT/usr/bin" "$ROOT/usr/share/applications" "$ROOT/usr/share/metainfo" \
  "$ROOT/usr/share/icons/hicolor/scalable/apps" "$ROOT/usr/share/doc/ztop-desktop"
install -m 755 "$BIN" "$ROOT/usr/bin/ztop-desktop"
strip --strip-unneeded "$ROOT/usr/bin/ztop-desktop"
install -m 644 "$P/$ID.desktop" "$ROOT/usr/share/applications/$ID.desktop"
install -m 644 "$P/$ID.metainfo.xml" "$ROOT/usr/share/metainfo/$ID.metainfo.xml"
install -m 644 "$P/icons/$ID.svg" "$ROOT/usr/share/icons/hicolor/scalable/apps/$ID.svg"
# Fixed sizes as well, for menus and docks that don't draw SVG.
for size in 48 128 256; do
  install -d "$ROOT/usr/share/icons/hicolor/${size}x${size}/apps"
  rsvg-convert -w "$size" -h "$size" "$P/icons/$ID.svg" -o "$ROOT/usr/share/icons/hicolor/${size}x${size}/apps/$ID.png"
  chmod 644 "$ROOT/usr/share/icons/hicolor/${size}x${size}/apps/$ID.png"
done
install -m 644 packaging/linux/copyright "$ROOT/usr/share/doc/ztop-desktop/copyright"
install -m 644 desktop/README.md "$ROOT/usr/share/doc/ztop-desktop/README.md"

# The shared libraries ztop-desktop links, as package names and versions.
mkdir -p "$WORK/shlibs/debian"
printf 'Source: ztop-desktop\n\nPackage: ztop-desktop\nArchitecture: any\n' > "$WORK/shlibs/debian/control"
SHLIBS="$(cd "$WORK/shlibs" && dpkg-shlibdeps -O "$ROOT/usr/bin/ztop-desktop" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"
[ -n "$SHLIBS" ] || { echo "dpkg-shlibdeps found no libraries for ztop-desktop" >&2; exit 1; }
case "$SHLIBS" in *libadwaita-1-0*) ;; *) echo "dpkg-shlibdeps didn't list libadwaita: $SHLIBS" >&2; exit 1 ;; esac

SIZE="$(du -sk --exclude=DEBIAN "$ROOT" | cut -f1)"
cat > "$ROOT/DEBIAN/control" <<CONTROL
Package: ztop-desktop
Version: $PACKAGE_VERSION
Architecture: $ARCH
Maintainer: Bristlecone IT Services
Installed-Size: $SIZE
Depends: $SHLIBS
Recommends: ztop
Suggests: gnome-keyring
Section: utils
Priority: optional
Homepage: https://github.com/BITS-Freeware/zTop
Description: desktop app that watches a fleet of Macs and Linux machines
 zTop for Linux shows the machines that run a zTop agent or hub: CPU,
 memory, load, disks, network, temperatures, fans and processes, live and
 with history. It finds agents nearby with Bonjour, pairs once and then
 reads them over pinned TLS, reads a whole fleet through one hub, and
 raises alerts. Pairing tokens go to the desktop keyring when one runs.
CONTROL

mkdir -p "$OUT"
DEB="$OUT/ztop-desktop_${PACKAGE_VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "$DEB" >/dev/null
(cd "$OUT" && sha256sum "$(basename "$DEB")" > "$(basename "$DEB").sha256")
echo "$DEB"
