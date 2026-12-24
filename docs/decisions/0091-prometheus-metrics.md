# 0091 — Metrics for Prometheus

Date: 2026-12-23
Status: accepted

## Context

The roadmap listed metric export as a later candidate. People who already
run Prometheus want zTop's readings beside the rest, and an agent or hub
has them ready. The JSON of `/v1/snapshot` needs a translator in between.

## Decision

- The agent and the hub answer `GET /metrics` in Prometheus's text format,
  version 0.0.4. The path is the one scrapers ask for by default. It is
  outside `/v1`, because the answer has no protocol number.
- **The same rules decide who may ask.** With `--tls` a scrape needs a
  token, and a read-only one is enough. Without it, only loopback is
  answered, and web pages are refused (decision 0087).
- **One set of series for both servers.** Each carries a `host` label: the
  agent's hostname, or the name in the hub's config. A dashboard made for an
  agent works on a hub.
- **Prometheus's units**: seconds, bytes, hertz, and ratios from 0 to 1.
  Rates are left to Prometheus, so the counters are sent as they are.
- **No reading, no series.** What a host does not give is left out, and so
  are the CPU modes only Linux counts on a Mac. A machine the hub has not
  heard from for ten seconds sends `ztop_host_up 0` and nothing else.
- **No process names, users, or command lines.** They can hold secrets, and
  each would be a new series.
- The text is written by `ztop_core::prometheus`, without a client library:
  those are built around registering counters, and a sample is already whole.

## Consequences

- A scrape reads the latest sample from memory. It does not make the agent
  read the process list more often.
- The names and labels in [prometheus.md](../prometheus.md) are now an
  interface. Changing one breaks somebody's dashboard.
- Two sensors with one label would make a scraper refuse the whole answer,
  so a repeat gets a number.
- Checked by scraping a paired agent over TLS with Prometheus 2.45, and with
  `promtool check metrics`.
