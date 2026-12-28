# 0104 — The agent watches its Bonjour library

Date: 2026-12-27
Status: accepted

## Context

Release 0.3.0 ran for three days on an older Mac with Linux and nobody
connected. For two days its Bonjour thread took a steady 5% of a core.
A day later it took 38%, and the agent's memory had gone from 39 to
182 MB, while the traffic on the network was the same. Release 0.1.2
had reached a full core and 566 MB there. The same release stayed flat
on a second machine on that network.

The `mdns-sd` crate looks through what it holds each time a message
arrives, so records that pile up cost CPU time as well as memory. Two
ways to pile them up are known: endless renames, which 0.23.1 fixes,
and records without their pointer record, which no version drops
(decision 0099). Which of them happened on that machine is not known
yet. The agent only advertises, so it has no use for any record it
hears.

## Decision

- Every 10 minutes the agent asks the library for its counts. Over
  5,000 records, heard ones and its own names together, it shuts the
  library's thread down, starts a new one, and says so in its log.
- A thread that has ended is replaced at the same check, and a start
  that failed is tried again.
- The code moves from `lib.rs` to `bonjour.rs`.

## Consequences

- Whatever makes records pile up, an agent keeps them for 10 minutes at
  most once there are 5,000.
- A fresh start withdraws the service and announces it again, so the
  machine is missing from a browser's list for about two seconds.
  Connections to the agent are not affected.
- Checked with a flood of text records that differ, 86,000 in 50
  seconds, and the check set to 10 seconds: each message cost 1.3 ms and
  rising without the watch, and 0.1 to 0.3 ms with it.
- A network that really has more than 5,000 records would cause a fresh
  start every 10 minutes.
- The library's timers are not counted. They are small, and each goes
  away when its record's lifetime ends.
