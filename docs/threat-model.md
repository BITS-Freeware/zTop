# Threat model

zTop is a monitor. Its value depends on being trustworthy on the machines it
watches: it must not leak what it sees, and it must never become a foothold.

## Assets

- **Host data**: resource metrics and process tables. Process lists reveal
  user names and what runs on a machine; process command lines can contain
  secrets (this is accepted and documented below).
- **Credentials**: pairing tokens and the agent's TLS private key.
- **Integrity of the monitored host**: a monitor that can be turned into an
  execution channel is worse than no monitor.
- **Availability of the monitored host**: the agent's own cost is part of the
  product (budget in `DESIGN.md`).

## Trust boundaries

1. Network → agent (a LAN or VPN the agent listens on).
2. Network → hub.
3. Hub → agent (a hub is a client of its agents).
4. App (iPad or Mac) → agent or hub.
5. Local users on the monitored host → the agent process.

## Threats and mitigations

| Threat | Mitigation |
| --- | --- |
| A network observer reads metrics or tokens | TLS 1.3 for any serving beyond loopback; without `--tls` the agent and hub refuse to bind any other address. Tokens travel in headers, never in URLs. |
| An impostor agent on the LAN collects clients | Clients pin the agent's self-signed certificate at pairing; hostnames are never trusted by themselves. |
| A stolen token reads a host indefinitely | Tokens are long-lived but listable and revocable on the agent by a token with the `manage` right; a token grants read only unless explicitly granted signal/renice (`control`) or token-management (`manage`) rights. A read token can neither list nor revoke other tokens, on any transport (decision 0061). |
| A client guesses or steals a live pairing code | Codes are eight symbols (31^8), live five minutes, are burned by five wrong guesses, and each peer's guesses are spaced a second apart. A code is handed out on request, over a socket only the server's own user can reach (`ztop pair`, decision 0079). One printed at start (`--pair`) never goes into a log file that other users could read; it goes to a 0600 file in the state directory, and the log says where. |
| A malicious client attacks the agent or uses it to run things | The agent is read-only by design — there is no command-execution endpoint to attack. With control allowed, an action reaches only the one positive pid it names: pid 0, negative and group pids are refused, and signals come only from the platform catalog. All network parsers are typed serde payloads, and the client's are fuzzed; request and history-range limits are enforced. |
| Denial of service against the agent | Bounded ring-buffer history, no per-client threads, read paths served from memory. A history answer covers at most an hour and 24 MiB (decision 0088), and at most two are built or sent at once; past that a request gets 429 (decision 0069). |
| A hostile server attacks a client (`ztop connect`, the hub's pollers) | The client parses responses as bytes and never panics on them (fuzzed), reads at most 32 MiB, and gives the whole fetch, connect included, one deadline (decision 0068). |
| A web page in a browser on the same machine reads a loopback agent or hub | Requests with a foreign `Origin` are refused, and a server that asks for no token answers only a loopback `Host` (decision 0087). |
| A peer holds connections open, or makes accepts fail | One accept loop for the agent and the hub, with TLS or without: a failed accept is logged and retried, never fatal; the TLS handshake and the request head each have a 10 s deadline, a request is answered within 30 s or 408; a write the peer leaves unread for 30 s ends the connection; at most 256 connections are served at once, 32 of them for one peer (decisions 0064 and 0079). |
| A local unprivileged user misuses the agent | The agent runs as a normal user, reads only what that user may read, and marks the rest unavailable — never faked. Config and key files are owned by the agent user, mode 0600 from the moment they exist, in a 0700 state directory; the hub's history database is 0600 too (decision 0072). |
| A malicious or vulnerable dependency | Dependencies only from crates.io, each with a decision record; `cargo deny` license and advisory checks in CI; GitHub Actions pinned to commit SHAs with read-only token permissions. |
| Private data leaks through the repository | Recorded fixtures use an allowlist of non-identifying inputs; screenshots and test data use fake values (`host-a`, `alice`); CI holds no credentials. |

## Explicit non-goals

- Defending against an attacker who already has root on the monitored host or
  the hub host, or physical access to them.
- Hiding metrics from someone who can already read the agent's local state.
- Hiding which machines run zTop: Bonjour advertises `_ztop._tcp` on the
  local network when an agent serves TLS, unless it runs with
  `--no-advertise`.

## Residual risks

- The hub sees everything its agents see; whoever controls the hub is
  trusted with fleet data. Choose the hub host accordingly.
- Process command lines can contain secrets (`--password=…`). Showing them is
  part of `htop` parity and is available to local users and to paired
  tokens; it is not restricted further.
- Any local user can read an agent or hub that serves loopback without
  `--tls`. Run it with `--tls` on a machine whose users should not see each
  other's processes, or where the system hides them (`hidepid`).
