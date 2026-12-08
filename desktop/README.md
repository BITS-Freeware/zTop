# zTop for Linux

A GTK4 and libadwaita desktop app that watches the fleet: add an agent
or hub by address, fingerprint and pairing code, and see every host's
state, CPU, memory and uptime at a glance. Decision 0065 explains the
design.

## Build and run

Needs Rust stable and, on Ubuntu 24.04 or Debian 13:

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev libsecret-1-dev
cargo run --manifest-path desktop/Cargo.toml
```

On Arch Linux and Omarchy, `sudo pacman -S --needed rust gtk4 libadwaita
libsecret` instead, or build and install the `ztop-desktop` package with
`packaging/arch/makepkg-local.sh ztop-desktop -si` (see
[packaging/arch](../packaging/arch/README.md)). It runs natively on
Wayland compositors such as Hyprland. Tokens go to the keyring through
the Secret Service, so a keyring daemon such as gnome-keyring must be
running and unlocked; without one they go to files.

Hosts are saved in `~/.config/ztop-desktop/hosts.json` (or
`$XDG_CONFIG_HOME/ztop-desktop`); pairing tokens go to the desktop
keyring, or to 0600 files beside `hosts.json` when no keyring runs.

## Packages

Decision 0083. Everything lives in `desktop/packaging/`:

- **.deb** for amd64 and arm64: `desktop/packaging/build-deb.sh` builds
  `ztop-desktop_<version>-<build>_<arch>.deb` on Ubuntu 24.04 or later
  (the app needs libadwaita 1.5, so the package runs on Ubuntu 24.04 and
  later and Debian 13 and later). It installs the app, its desktop entry,
  AppStream metadata and icon, and recommends `ztop`, whose package adds
  the apt repository. `desktop/packaging/check-deb.sh` installs it on a
  clean machine, starts the app under Xvfb and purges it; CI does both
  for each architecture.
- **Flatpak**: `desktop/packaging/flatpak/dev.ztop.Desktop.yml`, on the
  GNOME runtime, built without the network from
  `cargo-sources.json`. After any change to `desktop/Cargo.lock`, run
  `desktop/packaging/flatpak/cargo-sources.py` to rewrite it; `check.sh`
  fails until it matches. `desktop/packaging/flatpak/check-flatpak.sh`
  builds, installs and starts it, as CI does.
- **Arch**: `ztop-desktop` in [packaging/arch](../packaging/arch/README.md).

## Check

`desktop/scripts/check.sh` runs what CI's Desktop job runs. It also needs
`libsecret-1-dev`, `cargo-deny`, `xvfb`, `xauth`, `dbus-x11`, `gnome-keyring`, `libsecret-tools`,
`desktop-file-utils`, `appstream` and Python 3.11 or later:
the tests start a throwaway keyring in their own D-Bus session, and the
recorded run (`desktop/scripts/recorded-run.sh`) draws the window under
Xvfb with two paired agents, once on the fleet and once (`DETAIL=host-a`)
on a host's detail page.

## Layout

- `crates/desktop-core`: saved hosts, token store, live state, card
  figures, a host's recent history and the series its charts draw, the
  process table's search, sort and signal menu, Bonjour discovery, alert
  rules and their engine, and agent and hub calls, through this repository's `ztop-core` client.
- `crates/desktop`: the window, the dialogs, the detail page and the
  keyring store.
