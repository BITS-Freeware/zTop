# zTop services

Both service files run the agent as a **read-only** long-lived service:
TLS with pairing, no `--allow-control`, so nothing paired through them
can signal or renice. To allow control, add `--allow-control` to
`ProgramArguments` (launchd) or `ExecStart` (systemd) and restart the
service; tokens paired before the change keep their read-only rights —
pair again afterwards to hold the `control` right (decision 0042).

Both point at `/usr/local/bin/ztop`; change it to wherever your
package manager installed the binary. The `.deb` (below) ships its
own copy of the systemd unit, pointed at `/usr/bin/ztop`.

## macOS (signed download)

    curl -fsSLO https://downloads.bristleconeit.com/ztop/mac/cli/ztop-latest-macos.zip
    curl -fsSLO https://downloads.bristleconeit.com/ztop/mac/cli/ztop-latest-macos.zip.sha256
    shasum -a 256 -c ztop-latest-macos.zip.sha256
    unzip ztop-latest-macos.zip
    sudo mkdir -p /usr/local/bin
    sudo mv ztop-*-macos/ztop /usr/local/bin/

The command runs on Apple silicon and Intel, and is built from the
release's tag, signed, and notarized by Bristlecone IT Services. macOS
asks Apple about it the first time it runs, so that run needs a network
connection. Each version also stays at its own address, such as
`https://downloads.bristleconeit.com/ztop/mac/cli/0.3.0/ztop-0.3.0-macos.zip`.
It doesn't update itself: download it again after a release. The
Homebrew formula ([homebrew/ztop.rb](homebrew/ztop.rb)) builds the same
tag from source instead.

## macOS (launchd, per user)

    sed "s|/Users/YOU|$HOME|g" launchd/com.ztop.agent.plist \
        > ~/Library/LaunchAgents/com.ztop.agent.plist
    launchctl load ~/Library/LaunchAgents/com.ztop.agent.plist

The `sed` fills in your home directory: launchd needs absolute log
paths, and the log belongs in `~/Library/Logs`.

Stop: `launchctl unload ~/Library/LaunchAgents/com.ztop.agent.plist`.

## Linux (systemd, per user)

    mkdir -p ~/.config/systemd/user
    cp systemd/ztop-agent.service ~/.config/systemd/user/
    systemctl --user daemon-reload
    systemctl --user enable --now ztop-agent

Stop: `systemctl --user stop ztop-agent`.

The agent binds 127.0.0.1 only; TLS + pairing is what lets a client on
another machine talk to it. To pair a client, run `ztop pair` as the
user the service runs as: it asks the running agent for a pairing code
over a socket in the agent's private state directory and prints the
code and the TLS fingerprint (decision 0079). `ztop fingerprint` prints
the fingerprint alone. The services print no code, so none reaches a
log. Give the code to the client with `ztop connect --code -`, which
reads it from standard input (or asks for it on a terminal), so it
never shows in the process list.

The pairing code is a credential for its five minutes. Five wrong
guesses burn a code, and each client address waits a second between
guesses. An agent started by hand with `--pair` still prints a code at
start; before printing it into a log file it narrows that file to its
owner (mode 0600), and if the file is not private it writes the code
to `pairing-code` (mode 0600) in the agent's state directory instead
(decision 0061).

Token management (`GET /v1/tokens`, `DELETE /v1/tokens/{id}`) needs a
token paired with `--allow-manage`; the shipped services do not pass
it, so no client paired through them can list or revoke tokens. To
manage tokens, add `--allow-manage` to the service, restart it, and
pair your own client with a code from `ztop pair --manage`.

## Arch Linux and Omarchy

Build and install the `ztop-monitor` package with makepkg; see
[arch/README.md](arch/README.md), which also covers the signed pacman
repository (not open yet), serving the network, and Omarchy's firewall.

## Debian and Ubuntu (apt)

    curl -fsSL https://downloads.bristleconeit.com/ztop/install.sh | sh

The installer ([linux/install.sh](linux/install.sh)) downloads the
package for this machine (amd64 or arm64), checks its SHA-256, and
installs it with apt. The package adds zTop's signed apt repository
(`/etc/apt/sources.list.d/ztop.sources`, signed by the key in
[linux/ztop-archive-keyring.asc](linux/ztop-archive-keyring.asc)), so
`sudo apt upgrade` installs later versions. It runs on Debian 12 and 13,
Raspberry Pi OS (64-bit, bookworm and later) and Ubuntu 24.04 and later.

The package installs `/usr/bin/ztop`, the man page, and the agent as a
user service and a system service (below), both off until you turn one
on. On a desktop:

    systemctl --user enable --now ztop-agent

### Servers (systemd, system-wide)

A server with nobody logged in uses the system service instead, also
installed by the package and off until you turn it on. It runs as the
unprivileged `ztop` user, keeps its certificate and tokens in
`/var/lib/ztop`, and never pairs, signals or renices (decision 0066):

    # 1. The address to serve: a private network's address on this machine.
    echo 'ZTOP_AGENT_ARGS="--bind 100.64.0.10"' | sudo tee /etc/default/ztop-agent
    # 2. Pair a client; prints {"pin":"SHA256:...","token":"..."}.
    sudo /usr/lib/ztop/pair-system-agent
    # 3. Start it, now and at boot.
    sudo systemctl enable --now ztop-agent

The pairing helper trades the code over loopback, so it never reaches
the journal or the network. Give the pin and token to the client, such
as one entry in a hub's agents file. The unit starts after
`tailscaled` when Tailscale is installed, and retries every five
seconds until the address it binds exists.
[linux/README.server](linux/README.server), installed as
`/usr/share/doc/ztop/README.server`, has the rest.

To add the repository by hand instead:

    curl -fsSL https://downloads.bristleconeit.com/ztop/apt/ztop-archive-keyring.asc \
        | sudo gpg --dearmor -o /usr/share/keyrings/ztop-archive-keyring.gpg
    sudo cp packaging/linux/ztop.sources /etc/apt/sources.list.d/
    sudo apt update && sudo apt install ztop

The repository is signed with the "Bristlecone IT Services apt signing"
key (Ed25519, fingerprint `95AC 000B 4F4D 70F2 4276  DA2A 768E E42A 6FCB
ED6D`, expires 2029-11-08).

### Building and releasing

- A release is the merge of a pull request that adds its version to
  `CHANGELOG.md` and moves the workspace and the packages to it. When CI
  has passed on `main`, the Release workflow tags that commit and
  publishes the release, with the changelog's section as its notes
  (decision 0096). Nobody tags by hand. The Homebrew formula names the
  tag's commit, so it moves in a pull request afterwards.
- `packaging/build-deb.sh` builds `dist/ztop_<version>-<build>_<arch>.deb`
  for this machine's architecture, on Linux. The build number is the
  commit count.
- `packaging/check-deb.sh dist/ztop_*.deb` (as root, on a disposable
  machine) checks the package's contents, installs it with the one-line
  installer from a local copy of the downloads site, and upgrades it
  through a repository signed with a throwaway key. The Packaging
  workflow runs both on Debian 12 for amd64 and arm64 and keeps the
  packages as the `ztop-linux-amd64` and `ztop-linux-arm64` artifacts.
- `packaging/arch/check-arch.sh ztop-monitor` does the same for the Arch
  package, and the workflow keeps it as the `ztop-arch-x86_64` artifact.
  Its version is the PKGBUILD's, with no build number, so every build
  between two releases has the last release's version. Publish only the
  Packaging run of the commit that a release tagged (decision 0098).
- Publishing happens outside this repository, which holds no signing
  key and no credentials for the downloads site (decision 0074). The
  publishing job takes a Packaging run's two artifacts, signs the
  repository with `packaging/build-apt-repo.sh` and uploads it, the
  latest links and the installer. Never add publishing secrets or
  environments to this repository.
