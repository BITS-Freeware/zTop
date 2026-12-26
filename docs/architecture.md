# Architecture

zTop watches a mixed fleet of Macs and Linux machines. Its parts share one
data model and one wire protocol:

- **`ztop`** is one Rust binary. With no arguments it is an interactive
  terminal monitor. `ztop agent` serves one host's metrics, `ztop hub`
  collects from many agents and serves them as one, and `ztop connect` opens
  the terminal monitor on a remote agent or hub. `ztop pair` asks a running
  server for a pairing code, `ztop capture` records a host's raw inputs as a
  fixture, and `ztop replay` draws one.
- **zTop for Linux** (`desktop/`) is a GTK4 desktop app that watches the
  fleet.
- **zTop for iPhone, iPad, and Mac** is developed separately. It speaks the same
  protocol, and the Mac app embeds the `ztop` binary.

[DESIGN.md](../DESIGN.md) says what zTop sets out to do. This page says how
the code does it, and the records in [decisions](decisions) say why.

## The Code

| Path | Contents |
| --- | --- |
| `crates/core` | The data model, the collectors, control actions, the protocol client, and the fixture format |
| `crates/tui` | The terminal monitor, on ratatui and crossterm (decision 0002) |
| `crates/agent` | The agent, and the serving, pairing, and TLS code the hub shares (decisions 0003 and 0064) |
| `crates/hub` | The hub, with its history in SQLite (decision 0004) |
| `crates/ztop` | The `ztop` command line, and the end-to-end tests |
| `desktop/crates/desktop-core` | The Linux app's logic, testable without a display (decision 0065) |
| `desktop/crates/desktop` | The Linux app's GTK4 and libadwaita window |
| `fuzz` | Fuzz targets for every parser of outside input |
| `packaging` | The .deb, the apt repository, Homebrew, Arch, and the service files |

`desktop` and `fuzz` are workspaces of their own, so building `ztop` needs
neither GTK nor a nightly compiler.

## The Data Model

Everything measured is a `Sample` (`crates/core/src/model.rs`): one host at
one instant, with its CPU, memory, load, processes, disks, network
interfaces, sensors, and GPUs.

Most readings are a `Metric`: a value, a `Unit`, and an `available` flag. A
reading the host does not give, such as Apple Silicon power on Linux, is
present and marked unavailable. Screens keep their layout and say so, and
nothing shows a zero that was not measured.

## Collectors

A `Collector` takes one sample each time it is asked. Rates, such as CPU
percentages and bytes per second, come from the difference to its previous
sample.

- **Linux** reads `/proc` and `/sys`. `linux.rs` holds the text parsers.
  `linux/assemble.rs` turns files into a sample, and asks a `Source` for
  them: the running host (`live.rs`) or a fixture (`replay.rs`), so both
  build the same sample (decision 0086). NVIDIA cards come through NVML,
  loaded at run time (decision 0034).
- **macOS** uses Mach calls, `sysctl`, and `libproc` for CPU, memory, and
  processes (`macos_live.rs`); IOKit for disks and network (`macos_io.rs`);
  and IOReport and the SMC for power, frequency, temperatures, and fans
  (`macos_power.rs`). None of it needs root (decisions 0009 to 0011).
- **`RemoteCollector`** (`client.rs`) asks an agent or a hub.
- **`Background`** (`collector.rs`) runs another collector on its own
  thread, so a slow host never holds up the keys.

A collector can be told to leave out thread rows, or to read the process
list less often. The agent does both while nobody is looking, because the
process list is most of what a sample costs (decisions 0079 and 0085).

## Fixtures

Collector tests run against recorded hosts, not the machine they run on.
`ztop capture` writes a directory:

    manifest.json     # format, platform, architecture, kernel, time, and entries
    data/<name>       # one recorded input, as the host gave it

An entry's name uses only `[A-Za-z0-9._-]`, and its path is always
`data/<name>`. A fixture in a format this build does not know is refused.
The capture reads from a fixed list of inputs, and
`scripts/scrub-fixture.py` replaces process names before a fixture is
committed.

## The Agent

One thread samples the host every second. It hands each sample to three
readers:

- **The latest sample**, whole, for snapshots and the process list.
- **The history**, an hour of samples without their process lists. It is
  packed: one template for a run of like samples, and the change of each
  number, which holds an hour in a few megabytes (decision 0085).
- **The live stream**, one message per sample to each connected client. A
  client that falls behind is dropped, and never slows the sampler.

If the sampler stops, the agent exits, and its service starts it again. It
does not go on serving an old sample.

## The Hub

The hub is a client of its agents and a server to everyone else. It asks
each agent for a sample every two seconds, over that agent's pinned TLS, and
files it in SQLite without the process list, for a day (decisions 0048 and
0062). Windows and pruning go by the hub's own clock, because an agent's may
be wrong (decision 0071). `/v1/hosts` lists what it watches, and `?host=`
picks a machine in the other requests.

A hub's tokens only read, and it needs none but read-only tokens from its
agents. It cannot signal a process on a machine it watches.

## The Protocol

HTTP/1.1 with JSON, and a WebSocket for the live stream. Every answer under
`/v1` carries `"protocol": 1`, and a client refuses a number it does not
know (decision 0035).

| Request | Answer | Served by |
| --- | --- | --- |
| `GET /healthz` | The service, its version, and its protocol | both |
| `POST /v1/pair` | A token for a pairing code; with `"read_only": true`, one that only reads | both |
| `GET /v1/snapshot` | The latest sample; `?threads=1` adds thread rows | both |
| `GET /v1/history?seconds=N&points=M` | The samples of the last `N` seconds, an hour at most, and no more than `M` of them | both |
| `GET /v1/processes` | The process list of the latest sample | agent |
| `GET /v1/stream` | A WebSocket with every new sample | agent |
| `GET /v1/control` | The signals the agent's machine has, with its own numbers | agent |
| `POST /v1/control` | The result, per process, of a signal, renice, I/O priority, or CPU affinity | agent |
| `GET /v1/hosts` | The machines the hub watches, and how fresh each one is | hub |
| `GET /v1/tokens` | The paired clients | both |
| `DELETE /v1/tokens/{id}` | Revokes one | both |
| `GET /metrics` | The latest sample of every machine, in Prometheus's text format and without a protocol number (decision 0091) | both |

A history answer holds at most 24 MiB. Past that, and past `points`, samples
are left out evenly over the window (decision 0088).

### Who May Ask

- **On loopback without `--tls`**, the server answers without a token, and
  only requests that are addressed to loopback and do not come from a web
  page (decision 0087). It takes no control request.
- **Anywhere else**, `--tls` is required, and every request but `/healthz`
  and `/v1/pair` needs a token.

The certificate is self-signed and made at the first start. The client pins
its SHA-256 fingerprint, and trusts nothing else (decision 0039). A token
comes from a pairing code, which `ztop pair` gets from the running server
over a private socket (decision 0079). It carries rights: `read` always,
`control` when the agent runs with `--allow-control`, and `manage`, for the
token requests, when `ztop pair --manage` asked for it and the server runs
with `--allow-manage`. The server keeps only a token's hash.

There is no request that runs a command. [threat-model.md](threat-model.md)
has the threats and what answers each.

### Serving

The agent and the hub share one accept loop (`crates/agent/src/serving.rs`,
decision 0064). A connection has deadlines for its handshake, its request,
and each write; there is a limit on connections in all and per peer; and a
failed accept is retried. The client has limits as well: one deadline for a
whole exchange, and a largest answer it reads (decision 0068).

A server's port, its printed fingerprint, and `ztop pair` all say that it is
up, and whoever waits for one goes on to use another. `startup.rs` opens
them in an order in which none comes before the others work.

## The Terminal Monitor

`crates/tui` keeps the state apart from the screen:

- `ui` is the state, and what each action does to it.
- `input` turns a key or a click into one of those actions. A click on a
  hint is the key that the hint names.
- `draw` renders a state. It reads nothing else, so a test can render any
  state at any size.
- `run` owns the terminal, asks the collector for samples, and carries out
  signals through it. With `ztop connect` they go to the agent, never to
  this machine.

## Testing

- `scripts/check.sh` runs what CI runs, on Linux and macOS: formatting,
  lints, tests, license and advisory checks, and packaging checks.
  `desktop/scripts/check.sh` does the same for the Linux app.
- Collector tests use fixtures, or a host held in memory. Screens are tested
  as rendered text, 80x24 first.
- `crates/ztop/tests/end_to_end.rs` runs the program itself: agents and a
  hub on loopback, paired, read, and controlled, and the terminal monitor in
  a terminal of its own.
- Every parser of outside input has a fuzz target, and CI runs each for a
  short time.
- `cargo llvm-cov --workspace` measures coverage. It is a way to find what
  no test reaches, and there is no threshold.
