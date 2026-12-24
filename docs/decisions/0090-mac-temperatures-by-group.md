# 0090 — Mac temperatures: hottest and average of the CPU and the GPU

Date: 2026-12-24
Status: accepted; replaces the fixed key list of decision 0011

## Context

The collector read seven SMC temperature keys by name, taken from the
Mac it was written on. The names change with every chip: an M5 Pro has
only one of the seven, so it showed the CPU composite and nothing else,
although its SMC lists 243 keys that start with `T`.

Apple documents none of these keys. Two open-source monitors, macmon and
Stats, both take the `Tp` and `Te` keys as the CPU and the `Tg` keys as
the GPU on every Apple chip, and readings from an M5 Pro agree: it has
one `Tp0` key for each of its 18 cores, and the `Tg` keys were the
hottest group on average under a GPU load. What the characters after the prefix
mean differs from chip to chip.

## Decision

- On Apple silicon the collector asks the SMC once, at start, for the
  names of all its keys and keeps the `Tp`, `Te`, and `Tg` ones.
- It reports four readings from them: the hottest and the average of the
  CPU, and of the GPU.
- These sensors are read at most every five seconds, and the samples in
  between repeat the reading.
- A reading outside 5 to 150 °C is left out: a part that is switched off
  reads zero.
- A key whose meaning is not known is not shown. That includes the `Tm`
  keys, which may be the memory, and two keys shown until now:
  - `Ta0P`, shown as `Ambient`, read 73 °C on a busy M6. That is not the
    air around the Mac.
  - `TCMb`, shown as `CPU composite`, read 110 °C on an M5 Pro under a
    GPU load, 8 °C above its hottest CPU key, and 103 °C on an M6 whose
    hottest CPU key read 95 °C.

## Alternatives

- A table of names for each chip shows single cores, but it needs a new
  entry for every chip, and a wrong one shows a wrong label.
- A row for every sensor would put 65 rows on an M5 Pro in each sample,
  in the history, and on the screen.

## Consequences

- A new chip works without a change, as long as Apple keeps the
  prefixes.
- The labels `CPU composite`, `Ambient`, `CPU die 7`, `CPU die 8`,
  `CPU die 9`, `CPU die i`, and `GPU` are gone from the Macs that had
  them.
- An Intel Mac shows no temperatures: there the same prefixes name other
  parts.
