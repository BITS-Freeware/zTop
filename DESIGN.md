# Design

zTop watches a mixed fleet of Macs and Linux machines. Its parts share one data model and one wire protocol. This page says what zTop sets out to do; [docs/architecture.md](docs/architecture.md) says how the code does it.

| Part | What it is | Where it runs |
| --- | --- | --- |
| `ztop` | One Rust binary. With no arguments it is an interactive terminal monitor. `ztop agent` serves metrics to the app or a hub. `ztop hub` collects from many agents and serves them as one. | macOS (Homebrew) and Linux (apt) |
| zTop for Linux | A GTK4 and libadwaita desktop app: the fleet, one machine in detail, its processes, and alerts. It lives in `desktop/`. | Linux desktops |
| zTop app | A universal SwiftUI app: a fleet overview, and a detail view for any one machine. | iPad and Mac; developed separately |

## Goals

- **Parity, then more.** The terminal monitor does at least everything `htop` does for processes and everything `asitop` does for Apple Silicon. [docs/parity.md](docs/parity.md) lists every feature, and an item is checked only when it works and a test or recorded check shows it.
- **One place for the whole fleet.** The app shows every machine at once and makes problems obvious without hunting: a host that is hot, full, swapping, throttled, or gone.
- **Light on the machine it watches.** The agent's own cost is part of the product. Budget, at a 1-second interval: under 1% of one core and under 30 MB resident memory on a typical host. `scripts/measure-agent.sh` measures both.
- **No root needed.** On macOS, Apple Silicon power, frequency, and GPU data come from IOReport and temperatures and fans from the SMC, which need no `sudo`, unlike `asitop`'s use of `powermetrics`. On Linux the agent runs as an unprivileged user and shows what it can; data that needs more (other users' per-process I/O) is marked unavailable, never faked.
- **Safe by default.** The agent is read-only, listens only on localhost until configured, and needs pairing before any remote client can read from it.

## The Terminal Monitor

A full-screen TUI on `ratatui` and `crossterm` (decision 0002).

- **Header meters**, htop-style and configurable: per-core CPU bars (split by user, system, nice, I/O wait, steal where the OS reports them), memory and swap bars, load average, uptime, task and thread counts, and battery where present.
- **Apple Silicon view** (asitop parity), on its own screen and as optional header meters: E-cluster and P-cluster frequency and utilization, per-core frequency, GPU frequency and utilization, ANE power, CPU, GPU, and package power with history charts and peak values, memory and swap use, and thermal pressure. Show the chip name and core counts as `asitop` does.
- **Process table** with every column, mode, and action in the parity list: tree view, sorting by any column, filter, incremental search, follow a process, tag and act on several, send any signal, renice, user filter, thread display, I/O columns, and setup screens for meters, columns, and colors, saved to a config file.
- **More than both**: disk and network I/O panels, per-disk usage, temperatures and fans, GPU on Linux (NVIDIA through NVML loaded at runtime, AMD through sysfs), and container/cgroup awareness on Linux.
- Mouse support, a colorblind-safe default theme plus monochrome, and correct behavior in an 80x24 terminal.

## Collectors

One `Collector` trait in the core crate, with one implementation per platform, each tested against recorded fixtures.

- **Linux:** `/proc` and `/sys` (CPU times, memory, swap, load, processes and threads, disks, network, hwmon temperatures and fans, power supply, cgroups, pressure stall information).
- **macOS:** `host_statistics64`, `sysctl`, and `libproc` for CPU, memory, and processes; IOKit for disks, network, and battery; IOReport for Apple Silicon power and frequency residency; the SMC for temperatures and fans. Intel Macs get everything except the Apple Silicon view.
- Every metric carries its unit and whether it is available on this host, so the TUI and the app can say "not available" instead of showing zero.

## Agent, Hub, and Protocol

- `ztop agent` samples on an interval (default 1 s), keeps the last hour of samples in memory, without their process lists, and serves a versioned protocol: a WebSocket stream of samples and an HTTP endpoint for a snapshot, the process list and history.
- **Transport and trust:** TLS 1.3 with a self-signed certificate per agent. Pairing shows a short code on the agent; the client sends it once, receives a long-lived token, and pins the agent's certificate. Tokens can be listed and revoked on the agent. Works the same on a LAN and over a VPN.
- **Discovery:** Bonjour (`_ztop._tcp`) on the local network, plus manual host entry.
- **Read-only by default.** Sending signals or renicing from the app is off unless the agent's config turns it on, and then only for tokens granted that right. There is no remote shell or command execution, ever.
- `ztop hub` connects to many agents, keeps a day of history in SQLite, and serves snapshots, history, and the list of its hosts over the same protocol. It holds no process lists, and it cannot control a host. On a Mac the app can install and run the hub as a login item, so an iPad on the road needs to reach one machine.
- Every parser of network input is fuzzed.

## The Apps

This is the design of the iPad and Mac app. zTop for Linux follows it with GTK4, with the desktop's keyring in place of the Keychain and desktop notifications for alerts (decision 0065).

- **Fleet overview:** a grid of hosts, each a compact card with CPU, memory, GPU, power, and temperature at a glance, in the order the user likes; stale or unreachable hosts are obvious.
- **Host detail:** live charts (Swift Charts) for every metric, the Apple Silicon view for Macs, a searchable, sortable process list, and disks, network, temperatures and fans.
- **Alerts:** per-host or fleet-wide thresholds (for example CPU above 90% for 5 minutes, disk above 90%, host unreachable), shown in the app and as local notifications.
- **Platforms:** iPad (including split view and Stage Manager sizes) and Mac, from one SwiftUI target. iPhone may come later; nothing should prevent it.
- Tokens live in the Keychain. No accounts, no cloud service, no analytics.

## Packaging

- **Homebrew:** a formula that builds `ztop` and defines a `brew services` launchd service for the agent.
- **apt:** `.deb` packages for amd64 and arm64 with systemd units that run the agent, or on a server a system agent, as a dedicated unprivileged user (decision 0066).
- **Arch Linux:** packages for `ztop` and zTop for Linux (decision 0076).
- **zTop for Linux:** a `.deb` for amd64 and arm64, and a Flatpak (decision 0083).
- Publishing to a tap and an apt repository, and signing, are release steps for the maintainer; the repository holds everything needed to build and check the packages.
- A man page for `ztop`, and `ztop --help` that matches it.
