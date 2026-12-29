# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.1] - 2026-12-28

### Added

- A signed and notarized `ztop` for Mac, from 0.3.0 on, as a [download](https://downloads.bristleconeit.com/ztop/mac/cli/ztop-latest-macos.zip) for Apple silicon and Intel. [packaging/README.md](packaging/README.md) has the steps.

### Changed

- On Linux, temperatures, fans, and the battery are read every 5 seconds, or every 30 while nobody watches, instead of every second (decision 0103). A machine can have a hundred or more of these files, and some drivers wait for the hardware on each one.
- The Homebrew formula builds v0.3.0.
- A core that is switched off reads `off` in the terminal, and has no bar in zTop for Linux. Both drew it as an idle core.

### Fixed

- An idle agent that advertises itself over Bonjour could take more CPU time and memory day after day, up to a full core and 566 MB. It now starts the advertisement afresh when the Bonjour library has piled up records (decision 0104).
- An agent that listens only on IPv4 (`--bind 0.0.0.0`) no longer advertises the machine's IPv6 addresses over Bonjour. A client that tried one could wait until it timed out.
- The agent could advertise its machine over Bonjour under a wrong name, `host-2.local`, after the machine gained an address, as on Wi-Fi with IPv6 (decision 0099).
- Read-only disk images no longer count as full disks: the snaps on Ubuntu, and the simulator and system images on a Mac (decision 0094). A disk alert fired at once on such a machine and never cleared.
- The average CPU use leaves out cores that are switched off. A machine that runs with half of its cores never read above 50 percent, so its CPU alerts could not fire.
- A Mac with two fans shows both (decision 0100). Only the first one was read.
- A Mac under thermal pressure shows its level (decision 0100). The reading disappeared as soon as there was any pressure to report.
- `ztop connect` says that an agent has no sample yet, when it has only just started, in place of a message that sounded like a broken agent.

## [0.3.0] - 2026-12-24

### Added

- **Metrics for Prometheus.** The agent and the hub answer `GET /metrics`, under the same pairing and token rules as everything else. A hub covers every machine it watches. [docs/prometheus.md](docs/prometheus.md) has the setup and the list of metrics (decision 0091).
- `/v1/history` on the agent and the hub takes `points=N`, the most samples to send, spread evenly over the window (decision 0088).
- The Apple Silicon screen counts the Super cores of an M5 Pro and an M6, which it left out (decision 0095).
- A Mac shows the hottest and the average temperature of its CPU and of its GPU, on every Apple chip (decision 0090). An M5 showed only one temperature before. These replace every earlier Mac temperature reading. Two of those were mislabeled: `Ambient` read 73 °C on a busy M6, and `CPU composite` ran hotter than any CPU sensor.

### Changed

- The agent takes about half the CPU time it did on a Mac. Temperatures are read every 10 seconds, or every 30 while nobody watches, and GPU watts are the average over 5 seconds (decision 0097).
- The live Linux collector and `ztop replay` build a sample with the same code (decision 0086), so a replay now shows the shared memory, containers, temperatures, fans, and battery that `ztop capture` recorded.

### Fixed

- **`ztop` and `ztop agent` 0.2.1 could still end within seconds on macOS 27**, seen on an M5 Pro. The GPU's power is now read the way other tools read it (decision 0089).
- Temperature labels on Linux follow the sensor's own number. A chip with a gap in its numbering, or with ten or more sensors, showed readings under another sensor's label.
- The battery of a wireless mouse or keyboard no longer shows as the battery of a Linux desktop that has none.
- `ztop capture` no longer fails on a Linux laptop whose USB-C power supply has a colon in its name, and it records processes whose name or arguments are not UTF-8.
- The history of a host with many cores could be larger than any client reads, so its charts stayed empty. A history answer now holds at most 24 MiB, and samples are left out evenly to keep to it (decision 0088).
- An agent or hub that answers on its port can be paired. It took connections before its certificate and the socket for `ztop pair` were there, so a script that waited for the port could fail to pair.
- "All cores" in the CPU affinity picker pinned a process to the first 64 cores of a host that has more.

### Security

- The agent and the hub no longer answer requests that a web page makes. Without `--tls`, they answer only requests addressed to `localhost` or a loopback address (decision 0087). Before this, a page open in a browser on the same machine could read the samples of an agent running without `--tls`, process list included.

## [0.2.1] - 2026-12-22

### Added

- **zTop for Linux packages** (decision 0083): a `ztop-desktop` .deb for amd64 and arm64 (Ubuntu 24.04 and later, Debian 13 and later) and a Flatpak manifest, both checked in CI by installing the package and starting the app under a test display. The app has an icon of its own and AppStream metadata.

### Changed

- The Homebrew formula builds v0.2.0, and its `brew services` agent no longer passes `--pair`: pair a client with `ztop pair` (decision 0079).

### Fixed

- The agent's memory no longer grows past its budget over its first hour. The history is packed (decision 0085): an hour of an 18-core Mac takes about 3 MB, where it took over 40 MB. `/v1/history` readings are rounded to a hundredth or a thousandth, its samples no longer carry `power_history`, and its answers are sent as they are built.
- The agent on macOS uses less CPU: it reads the process list every five seconds while nobody is looking at it, as on Linux, and no longer walks the disk registry or asks for SMC key sizes every second.
- **`ztop` and `ztop agent` crashed within seconds on macOS 27.** The memory counters were requested with a count larger than the struct that receives them, and macOS 27 fills all of it, past the end of the stack buffer. The count now comes from the struct's size.
- Compressed memory on macOS was wrong: the struct had a field out of order, so zTop reported file-backed pages as compressed, and counted them in used memory. It now matches `vm_stat`.
- A Mac's per-core tick counters read as zero once they passed 2,147,483,647 (about 248 days of idle time on one core).
- `ztop connect` follows `--readonly` instead of always running read-only, so signals and renice reach the remote agent as decision 0042 intended (the agent still needs `--allow-control` and a control token, and control needs `--tls`). The signal menu lists the agent's own signal numbers, and refuses when it can't read them, so a signal never goes out under this machine's numbering.
- The Homebrew CI check builds the formula from the checkout under test. Its URL substitution had stopped matching the formula, so it built the published tag instead; it now fails if the substitution finds nothing.

### Security

- `serde_json` moves to 1.0.157, past RUSTSEC-2026-0649 (a `RawValue` read from a map skips validation), RUSTSEC-2026-0650 (a crafted `Value` input can overflow the stack), and RUSTSEC-2026-0659 (a `bool` map key can produce a non-UTF-8 error). Every workspace now requires at least 1.0.157.

## [0.2.0] - 2026-12-03

### Added

- **zTop for Linux** (`desktop/`): a GTK4 and libadwaita desktop app. Add an agent or hub by address, TLS fingerprint and pairing code; every host gets a card with its live, stale, unreachable or needs-pairing state, CPU, memory and uptime. Tokens go to the desktop keyring (decision 0065).
- **zTop for Linux, host detail:** click a card for 15 minutes of charts (CPU, memory and swap, load, disk and network rates, temperatures, fans), a bar per core and a row per mounted disk (decision 0077).
- `RemoteCollector::history` in `ztop-core` reads an agent's or hub's `/v1/history`.
- **zTop for Linux, hubs, discovery and alerts:** add a hub and every machine it watches gets a card read through it; the add-host dialog lists agents found over Bonjour; alert rules (CPU, memory, load, disk, unreachable) notify on the desktop (decision 0075). `ztop-core` gains `RemoteCollector::through_hub` and `hub_hosts`.
- **zTop for Linux, processes:** the detail page lists the host's processes with search and sort, and sends signals from the target's own catalog, KILL behind a confirmation (decision 0067). `RemoteCollector::signal_catalog` in `ztop-core` reads `GET /v1/control`.
- **`ztop pair`** asks this user's running agent (or, with `--hub`, hub) for a pairing code over a private socket and prints it with the TLS fingerprint; `--manage` asks for a token-management code, `--json` prints JSON. `ztop fingerprint` prints the fingerprint alone. `--no-pair-socket` turns the socket off (decision 0079).
- `ztop connect --code -` reads the pairing code from standard input or a prompt, and `--code-file` from a file. Either one without `--pin` is refused before any code is read.
- `POST /v1/pair` takes `"read_only": true`, which gets a token that may only read whatever the code grants, and the answer lists the token's `rights`. The Mac app pairs its hub this way (decision 0079).
- `collector::Background` in `ztop-core` runs a collector on its own thread; `Collector` gains `begin_sample`, `ready_sample`, `want_threads`, `want_processes_every` and `is_local`.
- `build-apt-repo.sh --valid-days N` writes `Valid-Until` into the signed index.
- A weekly CI run checks both lockfiles against the RustSec advisory database.

### Changed

- The user services (systemd, launchd) no longer pass `--pair`, so no pairing code is printed into their logs; pair a client with `ztop pair`. `--allow-manage` no longer needs `--pair` (decision 0079).
- Thread rows are served only to a client that asks with `?threads=1`, and read only while one does; the process list refreshes every five seconds while nobody reads it.
- A package upgrade restarts a running system agent onto the new binary.
- The procs and Tasks counts in the terminal UI leave thread rows out; CPU meters wrap at 16 cores a row.

### Security

- zTop for Linux sends a signal to the process its menu was opened on, even when the list refreshed while the menu was open (decision 0078).
- The state directory must be owned by the user running ztop, checked after it is created.
- The protocol client parses responses as bytes (a crafted response could panic it), reads at most 32 MiB, and gives each fetch one overall deadline.
- Agent history answers cover at most an hour, and at most two are built at once.
- The TLS key, the state directory and the hub's history database are private (0600 and 0700) from the moment they exist; the tokens file is written atomically, and a corrupt one is moved aside loudly instead of silently disabling persistence.
- The hub's bundled SQLite moves past RUSTSEC-2026-0459 (sqlx 0.9), and CI now checks advisories.
- `url` moves to 2.5.9 (and `form_urlencoded` to 1.2.3), past RUSTSEC-2026-0592.
- Every write to a client must make progress within 30 seconds, one client address may hold 32 of the 256 connections, WebSocket sends have a deadline, and a history answer keeps its slot until it is sent (decision 0079).
- Remote control refuses thread ids, and the desktop app no longer lists threads as processes.
- Wrong pairing-code guesses are spaced per client address; a log other users could read gets no pairing code.
- A saved token is sent only under the pin it was saved with; token files are replaced through a new 0600 file; name lookups run inside the connect deadline.
- The pairing helper for the system agent hands the code over on standard input.
- In a remote view the terminal UI no longer reads this machine's environment, open files or syscalls for a remote pid; tags end with their process.
- The hub bounds history answers, logs failed inserts, refuses oversized samples, and requires a private agents file when it holds tokens.
- The desktop app's recorded-run hooks exist only in debug builds; a token left in a file moves into the keyring.
- `ztop capture` writes its files with mode 0600. CI keeps no checkout credentials, pins its nightly, `cargo-fuzz` and container images, and the fixture workflow no longer pushes.

### Fixed

- The macOS agent no longer leaks a GPU energy sample every two seconds, reads thermal pressure at most every 30 seconds with a timeout, and shows the paths of open files (decision 0078).
- A traced process can be stopped and continued with job control.
- `--delay nan` and `--delay inf` are refused instead of crashing.
- Over TLS, error statuses other than 401 are reported as errors, and 429 says to try again.
- zTop for Linux clears a removed host's alerts and draws one temperature line per sensor label.
- Rust 1.94 is the declared minimum toolchain, as `sqlx` 0.9 already required.
- The hub's windows, pruning and latest sample go by the hub's own clock.
- The live Linux collector reads only the sensor and battery files it uses.
- A failed mDNS start no longer crashes the agent.
- A process whose name or command line is not UTF-8 is listed; kernel threads are found by their flag; rows of processes that exit mid-scan are dropped; Linux shows user names; the page size comes from the kernel (decision 0079).
- A sampler panic ends the agent so its service manager restarts it.
- Steady typing no longer holds off the terminal UI's samples, and a remote agent that stops answering no longer freezes its keys.
- The tree view handles any depth and parent cycles; a malformed config file is kept as `config.json.bak`.
- `connect --once` prints server strings without control characters; the desktop charts ignore a sample stamped far in the future.
- macOS: an oversized SMC key is refused, IOKit handles are released, and open-file records are read aligned.

## [0.1.2] - 2026-11-19

### Added

- **Servers**: the `.deb` ships a system service, `ztop-agent.service`, off until enabled. It runs the agent as the unprivileged `ztop` user with TLS, keeps its certificate and tokens in `/var/lib/ztop`, binds the address in `/etc/default/ztop-agent` (loopback by default), starts after a private network such as Tailscale, and never pairs or grants control. `/usr/lib/ztop/pair-system-agent` pairs one read-only client over loopback (decision 0066).

## [0.1.1] - 2026-11-19

### Added

- **apt**: a one-line installer for Debian, Ubuntu and Raspberry Pi OS (`curl -fsSL https://downloads.bristleconeit.com/ztop/install.sh | sh`) and a signed apt repository, so `sudo apt upgrade` keeps ztop current (decision 0074).

### Security

- Control refuses pid 0, process-group pids and signals outside the catalog; listing and revoking tokens needs the new `manage` right (`--allow-manage`); pairing codes are eight symbols, burned by five wrong guesses and spaced a second apart; the launchd log moved out of /tmp (decision 0061).
- One accept loop with handshake and header deadlines and a connection cap serves the agent and the hub, so a failed accept or a stalled peer no longer stops or ties up the server (decision 0064).

### Fixed

- The syscall tracer sends every request from its own thread, so closing a trace detaches and releases the process (decision 0060).
- The hub prunes history older than 24 hours, stores it without process lists and caps a window at one hour (decision 0062).
- The live Linux collector reads command lines, finds mounted disks by their diskstats name and keeps core numbers across offline cores (decision 0063).

### Changed

- The `.deb` installs into `/usr` instead of `/usr/local`, is built natively on Debian 12 for amd64 and arm64, and no longer creates a `ztop` system user or enables the agent at install; turn the agent on with `systemctl --user enable --now ztop-agent`.

## [0.1.0] - 2026-11-18

First public release.

### Fixed

- The agent's history ring no longer keeps a full process list for every sample, which made its memory grow for an hour after start.

### Added

- **Terminal monitor** (`ztop`): a full-screen TUI with header meters (per-core CPU bars, memory and swap bars, load average, uptime, task and thread counts, and battery where present), a process table with every column, mode and action in the parity list (tree view, sorting by any column, filter, incremental search, follow a process, tag and act on several, send any signal, renice, user filter, thread display, I/O columns, and setup screens for meters, columns and colors, saved to a config file), and more than both `htop` and `asitop`: disk and network I/O panels, per-disk usage, temperatures and fans, GPU on Linux (NVIDIA through NVML loaded at runtime, AMD through sysfs), and container/cgroup awareness on Linux.
- **Apple Silicon view** (asitop parity): E-cluster and P-cluster frequency and utilization, per-core frequency, GPU frequency and utilization, ANE power, CPU, GPU and package power with history charts and peak values, memory and swap use, and thermal pressure.
- **Agent** (`ztop agent`): serves metrics to the zTop app, a hub or `ztop connect` over a versioned protocol (a WebSocket stream of samples and an HTTP endpoint for a snapshot, the process list and history), with TLS 1.3, pairing, and token-based authentication.
- **Hub** (`ztop hub`): collects from many agents and serves them as one, with longer history in SQLite.
- **Packaging**: Homebrew formula, .deb packages for amd64 and arm64 with a systemd unit and a dedicated user, and a man page.
- **Fuzzing**: 17 fuzzing targets for all network-facing parsers, smoke-run in CI on every push.
- **Accessibility**: VoiceOver labels for cards, charts, and meters.

### Changed

- The agent's own cost is part of the product: at a 1-second interval, the agent uses under 1% of one core and under 30 MB resident memory on a typical host.

### Security

- The agent is read-only by default, listens only on localhost until configured, and needs pairing before any remote client can read from it.
- TLS 1.3 with a self-signed certificate per agent.
- Pairing shows a short code on the agent; the client sends it once, receives a long-lived token, and pins the agent's certificate.
- Tokens can be listed and revoked on the agent.
- Sending signals or renicing from the app is off unless the agent's config turns it on, and then only for tokens granted that right.
- There is no remote shell or command execution, ever.
