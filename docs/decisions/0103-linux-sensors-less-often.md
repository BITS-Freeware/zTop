# 0103 — Linux sensors are not read every second

Date: 2026-12-27
Status: accepted

## Context

DESIGN.md allows the agent under 1% of one core at a one-second
interval. On two older Macs that run Linux, with nobody connected, the
sampler thread of release 0.3.0 took 2.0% and 2.7% on average over 46
hours, three quarters of it in the kernel. The thread also gave up the
CPU 440 and 1,200 times a second.

Those machines have about 160 and 300 sensor files, most of them from
the `applesmc` driver, which sleeps while it waits for the controller.
A sample opened every one of them. The process list, the other large
part of a sample, was already read only every 5 seconds while nobody
watches. That the sensors are what costs the time is an inference from
those numbers. No profile of such a machine has been taken yet.

A Mac sample had the same problem, and reads its temperatures every 10
or 30 seconds since decision 0097.

## Decision

- Temperatures, fans, and the battery are read every 5 seconds while
  somebody watches, and every 30 seconds otherwise. The samples in
  between repeat the last readings.
- Somebody watches while a client streams, or has read the process list
  in the last 15 seconds, as for the process list. The terminal on the
  machine itself always counts as watching.
- When somebody starts to watch, readings older than 5 seconds are read
  again with the next sample.
- A replay reads the sensors of every recorded sample.

CPU, memory, disk, network, pressure, and graphics card figures stay as
they were, every second.

## Consequences

- While nobody watches, a machine opens its sensor files 30 times less
  often.
- A temperature, a fan speed, or the battery can be up to 5 seconds old
  on screen, and the history of a time when nobody watched has steps of
  30 seconds.
- A sensor that appears or goes away is noticed with the same delay.
