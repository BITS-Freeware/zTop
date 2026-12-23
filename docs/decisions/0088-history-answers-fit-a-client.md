# 0088 — A history answer fits what a client reads

Date: 2026-12-23
Status: accepted

## Context

A client stops reading an answer at 32 MiB (decision 0068), and a comment
there said that an hour of history was well under it. It is not. A sample
of an 18-core Mac is up to 15 KB of JSON, so its hour is over 50 MB, and a
host with 256 cores passes the limit within minutes. Such a host's charts
stayed empty, with an error that blamed the agent. The hub also read the
whole window into memory before it answered.

Nobody can see the difference either: a chart a few hundred points wide
was sent 3,600 samples.

## Decision

- An answer holds at most 24 MiB (`MAX_HISTORY_BYTES`, next to the
  client's limit). When a window is larger, the server leaves samples out.
- `/v1/history` takes `points=M`, the most samples the client has a use
  for. An older server ignores it and sends all of them, so the protocol
  version stays 1.
- What is left out is even: time is cut into stretches of equal length,
  and the last sample of each is sent, so the newest one always is. The
  stretches count from the epoch and not from the window's start, so the
  points of a chart do not move when it is read again.
- Samples are left out and not averaged. Each one is a reading that was
  taken, and a chart of averages would hide peaks just as well.
- The hub thins in its SQL query, so what it reads into memory has the
  same bound.

## Consequences

- A window that fits is sent as before.
- A short peak may fall between two points of a thinned window. A client
  that wants every sample asks for a shorter window, or follows
  `/v1/stream`.
