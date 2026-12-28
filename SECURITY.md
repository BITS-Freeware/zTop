# Security policy

## Supported versions

The [latest release](https://github.com/BITS-Freeware/zTop/releases/latest)
gets security fixes, which come out as a new release. Older versions don't
get them, so keep zTop up to date.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting for this repository:
[report a vulnerability](https://github.com/BITS-Freeware/zTop/security/advisories/new),
or the same button on the Security tab. Do not open a public issue
for anything exploitable. Reports are read and fixed by the maintainer; you
will be credited in the changelog if you want to be.

This is also how the zTop apps take reports: the Mac and iPad app's
repository is private, so name the app and its version in a report here.

zTop has had no commissioned outside security review. It has had three
whole-tree reviews, whose findings are fixed (decisions 0060 to 0064,
0068 to 0073, 0078, and 0079), and CodeQL runs on every change (decision
0082). Outside reports through this policy are how it is reviewed from
here on (decision 0084).

## What zTop guarantees

- There is no remote command execution and no shell, by design — not a
  disabled feature, an absent one. The agent and the hub are read-only by
  default; the one way to act on a machine is one of four actions on one
  named process: sending a signal from a fixed catalog, renicing it,
  setting its I/O priority, or setting its CPU affinity. Each needs an agent
  run with `--allow-control` and a token that holds the `control` right,
  and a remote request names whole processes: a thread id is refused.
- The agent and hub bind to the loopback interface until explicitly
  configured otherwise. Serving beyond loopback requires TLS and pairing;
  without TLS, other addresses are refused.
- Remote clients need a token derived from pairing. Tokens are revocable and
  carry only the rights they were granted; the control actions are refused
  unless the agent config enables them and the token has that right.
- Neither server answers a web page. Without TLS they answer only
  requests addressed to loopback, so a page in a browser on the same
  machine cannot read them.
- Pairing codes are handed out on request (`ztop pair`) to the user the
  agent runs as, so services never print one into a log.
- The agent runs unprivileged and never asks for root. Data it may not read
  is shown as unavailable, never faked.

## Out of scope

- Attackers who already have root on the monitored machine or the hub host,
  or physical access to them.
- A client device the user paired being compromised.
- Unsupported versions.

## Notes for operators

- On Linux, run the agent as its own unprivileged user (the `.deb` package
  creates one).
- Treat the hub host as trusted with everything its agents can see.
- The hub's SQLite history holds a day of its hosts' metrics, with host
  names, mount points, and network interfaces, and no process lists. The
  hub creates the file for its own user only; keep copies the same way.
