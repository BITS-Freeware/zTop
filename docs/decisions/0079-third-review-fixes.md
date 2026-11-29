# 0079 — Fixes from a third review, and pairing on demand

## Context

A third review of the engine, the desktop app and their packaging and
CI listed findings from one high to a set of nits. Each was checked
against the code, and each fix here comes with a regression test where
CI can run one. Most fixes are local; one changes how a running agent
or hub hands out pairing codes, which is the decision this record
mainly holds.

## Decision

### Pairing codes on demand

A service that passed `--pair` printed a live code into its log at
every start, and every restart, for whoever could read the log. The
log was narrowed to its owner before the code was written, but a
reader that had opened the log earlier kept reading.

A running agent or hub now listens on `pair.sock` in its own state
directory, which is 0700 and owned by the service's user. The socket is
0600, and the server also checks that the peer runs as its own user.
`ztop pair` (with `--hub` for the hub) connects, sends one line (`pair`
or `pair manage`) and prints the code and the TLS fingerprint, or one
line of JSON with `--json`. Only someone who could already read the
tokens file can ask. A socket left by a killed server is replaced; one
a live server answers on is left alone.

- The user services (systemd, launchd) drop `--pair`; a client pairs
  with a code from `ztop pair`. The Homebrew formula builds v0.1.2,
  which has no `ztop pair`, and keeps `--pair` until it moves to a
  release that has it.
- `--allow-manage` no longer needs `--pair`: `ztop pair --manage` asks
  for a code that also grants token management, and the server refuses
  it unless it was started with `--allow-manage`.
- `--no-pair-socket` turns the socket off. The system agent for
  servers passes it, so it still never pairs; `pair-system-agent` keeps
  pairing through its own short-lived loopback agent, and now hands the
  code to `ztop connect` on standard input.
- `ztop fingerprint` prints the fingerprint from the certificate, for
  scripts that only need the pin.
- `--pair` still works for a run by hand. A log that other users could
  read is narrowed and gets no code at all; the code goes to the
  private `pairing-code` file instead (decision 0061).

The alternative, keeping `--pair` and only narrowing the log harder,
cannot reach a reader that already holds the file open. Printing the
code to the terminal of whoever starts the service does not exist for
a service.

### Codes and tokens on the client

- `ztop connect --code -` reads the code from standard input, or asks
  for it on a terminal; `--code-file` reads it from a file. A code on
  the command line is visible in the process list while `connect` runs,
  and `connect` now says so.
- A saved token is sent only under the pin it was saved with.
- `POST /v1/pair` takes `"read_only": true`: the token may then only
  read, whatever the code would grant, and the answer lists the
  token's `rights`. A client that pairs on another's behalf asks for
  this; the Mac app pairs its hub with each agent that way, so the hub
  never holds the app's own tokens or any that could signal a process.
- Host token files, and the desktop app's token files, are written to
  a new 0600 file and renamed into place, so a file that existed with a
  wider mode does not keep it. Name lookups run inside the connect
  deadline.
- Wrong-code spacing is kept per client address (an IPv4 address or an
  IPv6 /64), so one peer's guesses do not hold another at 429. Five
  wrong guesses still burn the code for everyone.

### Serving

- Every write must make progress within 30 seconds; a peer that stops
  reading is dropped. One peer may hold 32 of the 256 connections.
- WebSocket sends have the same deadline.
- A history answer keeps its reader slot until its body is taken, on
  the agent and the hub.

### Thread rows

Thread rows (Linux task entries) are served only to a client that asks
with `?threads=1`, and are read only while one does; a client that does
not know them saw a thread as a process and offered to signal it, which
reaches the whole process. Remote control refuses a thread id. The
process list is refreshed every five seconds while nobody reads it.
The desktop app leaves thread rows out of its table and its count; the
TUI counts processes without them and asks for them only while its
threads toggle is on.

### Collectors

- Linux: per-process files are read lossily, so a name that is not
  UTF-8 no longer hides its process; kernel threads are found by
  `PF_KTHREAD`; rows for processes that vanished mid-scan are dropped;
  users are named; the page size comes from the kernel; counters use
  saturating arithmetic.
- macOS: an SMC key larger than the 32-byte answer is refused; the SMC
  connection and the GPU service are released when dropped; open-file
  records are read into a buffer of their own type.
- A sampler that panics ends the agent with exit status 70, so its
  service manager restarts it.

### Hub

History answers are bounded and spliced from the stored payloads;
failed inserts are logged and counted; oversized samples are not
stored; an agents file that holds tokens must be private.

### Terminal UI

- A remote view refuses the environment, open-files and trace keys,
  which read this machine's process with the same pid.
- Tags, folds and the cursor end when their pid leaves the sample or
  returns with a new start time.
- Samples start on a deadline, so typing does not hold them off. The
  connect view fetches on its own thread (`collector::Background`).
- The tree view is built in linear time without recursion and shows
  the members of a parent cycle. CPU meters wrap at 16 cores a row, up
  to 8 rows. `connect --once` prints server strings without control
  characters.
- A config file that does not parse is copied to `config.json.bak`;
  `ztop capture` writes its files with mode 0600.

### Desktop app

- With a keyring, a token a keyring-less launch left in a file moves
  into the keyring when it is read; removing a host clears both.
- A sample stamped more than ten minutes past the local clock is left
  out of the history.
- The recorded-run hooks are compiled into debug builds only.

### Packaging and CI

- An upgrade restarts a running system agent (`deb-systemd-invoke
  try-restart`, and `post_upgrade` on Arch) and tells the person to
  restart a user agent.
- `build-apt-repo.sh --valid-days N` writes `Valid-Until`; the
  publisher then has to re-sign at least every N days.
- The Homebrew formula names the tag's commit as well as the tag.
- `record.yml` has read-only access and uploads fixtures as artifacts.
  The fuzz job pins its nightly date and `cargo-fuzz` 0.13.2 and runs
  each target for 20,000 executions or 60 seconds. Container images
  are pinned by digest, checkouts keep no credentials, and a weekly
  workflow checks both lockfiles against RustSec.
- `SECURITY.md` lists all four control actions.

## Consequences

- Pairing a client with a service is now `ztop pair` on the server, as
  the service's user, then `ztop connect --code -` (or the app) on the
  client. Documentation, the man pages, the desktop app's texts and
  the package checks say so.
- A client that wants thread rows must ask for them; the terminal UI
  does while its threads toggle is on.
- A publisher that passes `--valid-days` must re-sign on schedule, or
  `apt update` fails once the date passes.
