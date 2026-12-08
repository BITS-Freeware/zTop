# 0083 — The desktop app as a .deb and a Flatpak (L5)

Date: 2026-12-08
Status: accepted

## Context

zTop for Linux (decision 0065) reached people only as the Arch package
`ztop-desktop` (decision 0076) or by building from source. L5 asks for a
.deb for amd64 and arm64 and a Flatpak manifest, with a desktop file and
an icon, and is done when a clean Ubuntu 24.04 container installs the
.deb and the app starts under a test display.

The app links GTK 4.14 and libadwaita 1.5. Ubuntu 24.04 is the oldest
Ubuntu with libadwaita 1.5; Debian 12 has 1.2, so the `ztop` package's
rule of building on Debian 12 can't hold for the app. The desktop entry
named a stock icon, and there was no AppStream metadata.

## Decision

- **An icon of its own.** `desktop/packaging/icons/dev.ztop.Desktop.svg`,
  named for the application id, which the desktop entry now uses. The
  .deb also installs 48, 128 and 256 pixel PNGs drawn from it.
- **AppStream metadata.** `dev.ztop.Desktop.metainfo.xml`, valid under
  `appstreamcli validate`, so software centers can list the app.
- **A separate `ztop-desktop` .deb**, built by
  `desktop/packaging/build-deb.sh` natively for each architecture on
  Ubuntu 24.04. Its version is the release's (the root `Cargo.toml`, as
  the Arch package uses), with the commit count as the build number.
  `dpkg-shlibdeps` writes its dependencies. It carries no apt source:
  it recommends `ztop`, whose package adds the repository, so a machine
  with both upgrades both, and two packages never own one file.
- **A Flatpak manifest** on the GNOME runtime with the Rust SDK
  extension. The build has no network: `cargo-sources.json` lists every
  crate in `desktop/Cargo.lock` as a crates.io download with the
  checksum the lockfile pins, written by a small script in the same
  folder rather than a downloaded generator. `check.sh` fails when the
  file and the lockfile disagree. The sandbox gets the network (agents,
  hubs and Bonjour), Wayland with X11 as a fallback, and the GPU. Tokens
  reach the desktop keyring through libsecret's Secret portal, and
  alerts through the notification portal, so no D-Bus name is opened.
- **CI proves each one** in the Desktop workflow: the .deb is built for
  amd64 and arm64, then installed with apt in a clean `ubuntu:24.04`
  container that never built it, started from its desktop entry under
  Xvfb until it draws its window, and purged. The Flatpak is built
  offline, installed and started the same way.

## Consequences

- L5 is done: the .deb for both architectures, the Flatpak manifest, the
  desktop file and the icon, each checked in CI.
- The .deb is a CI artifact (`ztop-desktop-linux-<arch>`), not yet in
  the apt repository; publishing it there is a separate change to how
  releases are published. Debian 12 users keep the Arch-style route:
  build from source, or use the Flatpak.
- The Flatpak isn't on Flathub. Flathub would need the application id's
  domain verified; until then the manifest is for building locally.
- A change to `desktop/Cargo.lock` must come with a rewritten
  `cargo-sources.json`.
- The Arch package still installs the 0.2.0 tag's desktop entry, which
  names the stock icon. It moves to the new icon and metadata with the
  next release, when its PKGBUILD moves to that tag.
