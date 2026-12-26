# 0097 — What a Mac sample does not read every second

Date: 2026-12-24
Status: accepted

## Context

DESIGN.md allows the agent under 1% of one core at a one-second
interval. Over an hour on an M5 Pro with about 700 processes it took
1.87% with a client attached, and 1.48% without one. A profile put
nearly all of it in the sampler thread:

| Part of a sample | With a client | Without |
| --- | --- | --- |
| Process list (nearly half of it executable paths) | 56% | 18% |
| SMC keys, mostly the temperature groups | 15% | 30% |
| Energy counters for GPU watts | 8% | 15% |
| Interface names | under 3% | 15% |
| Everything else | about 18% | 23% |

## Decision

- An executable's path is asked for once per process, and again every 30
  seconds, or when the process's short name changes.
- One call reads both halves of a process's numbers where the kernel
  allows it, instead of two.
- The temperature groups are read every 10 seconds while somebody
  watches, and every 30 seconds otherwise. It was every 5 seconds.
- GPU watts are the average over 5-second windows. The energy counters
  are read once per window.
- An interface's name is taken from the message that carries its
  counters. Looking it up walked every interface once per interface.
- What cannot change is read once: the host's name, its kernel, its
  memory, its chip, and the fan's highest speed.

CPU, memory, disk, and network figures, GPU utilization, system power,
and each process's CPU and memory stay as they were, every second.

## Consequences

- Old and new side by side on a busy M6 with 1,870 processes: 1.0% of a
  core instead of 1.8% while a client asked every second, and 0.3%
  instead of 0.6% without one.
- Release 0.3.0 on a busy M5 Pro, over an hour with one client: 0.91% of
  a core on average, 1.07% in the highest minute, and 19 MiB at most.
  Without a client it was 0.40%. That meets the budget of 1%, but only
  just: the cost follows the number of processes, and minutes with 900
  or more of them averaged 1.00%.
- A temperature can be up to 10 seconds old on screen.
- If a process ends and another gets both its pid and its short name,
  the new one can show the old path for up to 30 seconds.
