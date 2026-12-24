# zTop on Arch Linux

Two packages for Arch Linux and Arch-based systems such as Omarchy
(decision 0076):

- **ztop-monitor**: the `ztop` command, so the terminal monitor, `ztop
  agent` and `ztop hub`, with the agent's systemd user unit, the system
  agent for servers (as in the `.deb`; see
  `/usr/share/doc/ztop/README.server`) and the man page. The AUR's `ztop` is an unrelated ZFS I/O viewer that also
  installs `/usr/bin/ztop`, so this package has another name and
  conflicts with that one.
- **ztop-desktop**: zTop for Linux, the GTK4 desktop app in
  [desktop/](../../desktop).

Both build from source with makepkg and run on x86_64 and aarch64.

## Install from the signed repository

`ztop-monitor` for x86_64, from zTop's own pacman repository, so
`pacman -Syu` keeps it current (decision 0098). **It is not open yet:**
it opens with a release after 0.3.0, and until then
`https://downloads.bristleconeit.com/ztop/arch/` answers "not found".
Build from a checkout (below) in the meantime, and always for
`ztop-desktop` or aarch64.

Trust the signing key, once per machine:

    key="$(mktemp)"
    curl -fsSL https://downloads.bristleconeit.com/ztop/arch/ztop-archive-keyring.asc -o "$key"
    sudo pacman-key --add "$key"
    sudo pacman-key --lsign-key 95AC000B4F4D70F24276DA2A768EE42A6FCBED6D

The last line trusts the key with that fingerprint and no other, so it
fails if the download was some other key. It is the "Bristlecone IT
Services apt signing" key that also signs the apt repository;
[packaging/README.md](../README.md) gives the same fingerprint, and
`packaging/linux/ztop-archive-keyring.asc` in this repository is the
same key.

Then add the repository to the end of `/etc/pacman.conf` and install:

    sudo tee -a /etc/pacman.conf <<'EOF'

    [ztop]
    SigLevel = Required DatabaseRequired
    Server = https://downloads.bristleconeit.com/ztop/arch/$arch
    EOF
    sudo pacman -Syu ztop-monitor

`SigLevel` makes pacman refuse a package or a package list that the key
did not sign. A `ztop-monitor` you built yourself is replaced by the
next newer version from the repository; your settings and paired clients
stay. After an upgrade, restart the user agent if you run it:
`systemctl --user restart ztop-agent`.

On Omarchy, `omarchy-refresh-pacman` puts Omarchy's own
`/etc/pacman.conf` back, without this section. Add the section again
afterwards; the key stays trusted.

To stop using the repository, delete the section and run
`sudo pacman-key --delete 95AC000B4F4D70F24276DA2A768EE42A6FCBED6D`.

## Install from a checkout

Build either package from this repository:

    sudo pacman -S --needed base-devel git rust
    git clone https://github.com/BITS-Freeware/zTop && cd zTop
    packaging/arch/makepkg-local.sh ztop-monitor -si

`makepkg-local.sh` packs the checkout's last commit as the release
tarball the PKGBUILD expects and runs makepkg on it. Options after the
package name go to makepkg: `-si` installs the package and its
dependencies, `--nocheck` skips the tests. The package lands in
`dist/arch/`. Run it as yourself, not with sudo; makepkg asks for sudo
when it installs.

## Serve this machine to another one

The agent is a user service that stays off until you turn it on:

    systemctl --user enable --now ztop-agent
    ztop pair    # a pairing code and the TLS fingerprint, for one client

The shipped unit listens on 127.0.0.1 only, so on its own it serves this
machine and nothing else. To serve the network, override its command
line with a drop-in (`systemctl --user edit ztop-agent`):

    [Service]
    ExecStart=
    ExecStart=/usr/bin/ztop agent --tls --bind 0.0.0.0

then `systemctl --user restart ztop-agent`. TLS and pairing guard every
connection either way; a client needs a pairing code from `ztop pair`,
valid for five minutes, and should check the fingerprint.

The agent keeps running only while you are logged in. To keep it
running after you log out, and from boot, run
`sudo loginctl enable-linger $USER` once.

### Firewall

Omarchy turns on ufw and denies incoming connections, so another
machine cannot reach the agent until you allow its port, and nothing
nearby sees it over Bonjour until you allow mDNS:

    sudo ufw allow 7100/tcp comment 'zTop agent'
    sudo ufw allow 5353/udp comment 'mDNS'

A hub listens on 7101 (`sudo ufw allow 7101/tcp`). Other Arch systems
have no firewall unless you set one up.

## Publish to the AUR

This waits until the AUR accepts new accounts again. The signed
repository stays either way.

For a release that is tagged on GitHub, with an AUR account that has
your SSH key:

    sudo pacman -S --needed pacman-contrib
    git clone ssh://aur@aur.archlinux.org/ztop-monitor.git ~/aur/ztop-monitor
    packaging/arch/prepare-aur.sh ztop-monitor ~/aur/ztop-monitor

The script copies the PKGBUILD over, fills in the release tarball's
SHA-256 and writes `.SRCINFO`. It commits and pushes nothing: review
the diff, then commit and push from `~/aur/ztop-monitor`. For each new
release, set `pkgver` in the PKGBUILD here first and reset `pkgrel` to
1.

## Check

`packaging/arch/check-arch.sh ztop-monitor`, as root on a disposable
Arch machine or container, builds the package from the checkout with
its tests, lints it with namcap, installs it, pairs a client with the
installed agent and removes it. Then it keeps the package in
`dist/arch/`, with a `.sha256` beside it. The Packaging workflow's Arch
job runs it in an `archlinux` container on a GitHub-hosted runner, and
uploads both files as the `ztop-arch-x86_64` artifact.
