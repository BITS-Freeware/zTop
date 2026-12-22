# 0085 — Packed history and cheaper samples on a Mac

Date: 2026-12-22
Status: accepted

## Context

DESIGN.md gives the agent under 1% of one core and under 30 MB of
resident memory at a one-second interval. An hour's run on a busy
18-core Mac with macOS 27, with one client reading the full snapshot
every second, missed both: 1.87% of a core on average, and memory that
grew from 18 MB by about 0.74 MB a minute, reaching 62.5 MB.

The growth was the history ring. It has held no process lists since
0.1.0, but a sample of such a machine still costs about 12 KB: nineteen
numbers per core, a power history of two minutes repeated in every
sample, and the names of every disk, interface, and sensor. An hour of
that is more than 40 MB. An answer to `/v1/history` also copied the
window and then built all of its JSON before sending any.

The macOS collector read every process each second whether or not anyone
looked, unlike the Linux one, walked the whole IOKit media tree each
second for the disk counters, and asked the SMC for the size and type of
each key before every reading. Each sample was then copied four times.

## Decision

- **The ring is packed.** Samples of one shape share a template with the
  names, units, and structure; each sample stores only how its numbers
  differ from the one before, in blocks of 60. An hour of a Mac with 18
  cores, 24 interfaces, and 40 sensors takes about 3 MB, and a test
  holds it under 8 MB.
- **History is rounded.** Counts are exact. Percentages and temperatures
  are kept to a hundredth, and other readings to a thousandth. A number
  the packing does not know is kept whole in the template: a field added
  to the model later costs memory and is not lost.
- **History samples carry no `power_history`.** It repeats the
  `system_watts` of the samples before it. The latest sample keeps it.
- **History answers are written as they are read.** The body is built 64
  KB at a time with chunked encoding, which every client since 0.1.0
  reads, and it keeps its reader slot to the last frame (decision 0079).
- **The latest sample is shared**, not copied, between the ring, the
  streams, and the answers being written.
- **On macOS, the process list follows `want_processes_every`** as on
  Linux: every five seconds while nobody reads it, every sample while
  someone does. The disk drivers and the SMC key sizes are remembered;
  the drivers are looked up again when a volume comes or goes, and every
  30 seconds. The GPU reading copies one registry property, not all.

No dependency is added: general compression of the JSON was the
alternative, and would have been larger and slower for these numbers.

## Consequences

- The ring forgets a block at a time, so it holds up to 59 samples past
  its hour. The answer's window is still cut by time.
- A shape that changes every second stores a template each time, which is
  what the ring cost before and no worse.
- `/v1/history` answers have no `Content-Length`.
- The run that found this has to be repeated on the same machine before
  the budget counts as met on macOS.
