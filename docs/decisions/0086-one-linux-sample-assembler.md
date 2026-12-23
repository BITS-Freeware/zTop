# 0086 — One assembler for live and recorded Linux samples

Date: 2026-12-23
Status: accepted

## Context

Two functions built a Linux sample from the same parsers: one from the
running host, one from a recorded fixture. Decision 0063 closed the gaps
that had opened between them and named this change as the structural fix.
They had drifted again, now on the recorded side. A replay kept its own
list of the per-process files it knew, without `statm` and `cgroup`, and
read no sensors, so it dropped the shared memory, containers,
temperatures, fans, and battery that `ztop capture` had recorded. A
fixture test even stated that the recorded machines have no hwmon chip,
though one of them does.

The tests had the same problem in reverse. Most ran against fixtures, so
rates, sensors, and container membership on the live path were covered
only by parser tests and by whatever the CI host happened to have.

## Decision

- `linux::assemble` holds the only `Assembler`. It asks a `Source` for
  text by path, runs the parsers, and works out rates against the
  previous sample.
- There are two sources. `linux::live` is the running host, and
  `linux::replay` is a fixture. A source says how to read a file, list
  processes and devices, and name a user or a block device; it does not
  decide what a sample contains.
- What a recording cannot know stays unknown: users are numbers, mounted
  disks have no capacity, GPUs are absent, and there are no rates. A
  replay never asks the machine it runs on.
- `ztop capture` records every file the assembler reads, and a test
  compares the two lists. Tasks are the exception, because a busy host
  has thousands, so a replay of a capture has no thread rows.
- A file that is not UTF-8 is recorded as bytes instead of being left
  out, and replays the way it shows live.

## Consequences

- The assembler's tests run on every platform against a host held in
  memory, two samples apart where rates matter.
- A file added to the collector reaches replays without further work,
  and the capture test fails until the capture records it.
- The agent's cost did not change: old and new used 21 and 20 jiffies
  over the same 40 seconds with a client reading the process list.
- The macOS collector still has two paths. Its inputs are kernel calls
  and not files, so this trait does not fit them.
