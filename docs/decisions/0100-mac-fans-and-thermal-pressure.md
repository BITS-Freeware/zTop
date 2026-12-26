# 0100 — Every fan of a Mac, and its published thermal pressure

Date: 2026-12-26
Status: accepted; replaces decision 0033's source for thermal pressure

## Context

Two readings on a Mac were incomplete.

- **Fans.** Only `F0Ac` and `F0Mx` were read, the first fan's keys. The
  larger MacBook Pros and some desktops have two.
- **Thermal pressure.** Decision 0033 took it from `pmset -g therm` and
  knew only the text that says nothing was recorded. Any other text read
  as unavailable, so the reading vanished exactly when a Mac got hot. It
  also cost a process every 30 seconds.

## Decision

- The SMC's `FNum` says how many fans there are, and each one is read
  under its own number: `Fan 0 current`, `Fan 1 current`, and so on. The
  names of the first fan stay as they were. A Mac without `FNum` is asked
  for one fan, as before.
- Thermal pressure is the level that macOS publishes to every process
  through notify(3), as `com.apple.system.thermalpressurelevel`. The name
  and the levels are in the SDK's `libkern/OSThermalNotification.h`, and
  `powermetrics` prints the same ones.

| macOS | zTop |
| --- | --- |
| Nominal | 0, none |
| Moderate | 2, moderate |
| Heavy | 3, severe |
| Trapping, sleeping | 3, severe |
| Any other number | unavailable |

  zTop's level 1, light, stays in the protocol. No Mac reports it.

## Consequences

- No process is started for a sample any more, so `output_within` is
  gone, and the level is as current as the rest of the sample.
- Each fan after the first costs one more SMC read a sample.
- The levels above nominal are taken from the header. No test can heat a
  Mac, so only nominal has been seen live.
