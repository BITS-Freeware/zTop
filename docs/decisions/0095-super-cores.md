# 0095 — Super cores are counted on their own

Date: 2026-12-24
Status: accepted; adds to decision 0013

## Context

Decision 0013 counts a core only when its performance level is named
"Performance" or "Efficiency". An M5 Pro names its levels "Super" (6
cores) and "Performance" (12 cores). It showed 12 P-cores, no E-cores,
and nothing about the other six, although 18 cores had a meter. An M6
has all three: 2 Super, 4 Performance, and 6 Efficiency cores.

## Decision

- A level named "Super" is counted in a field of its own,
  `apple_silicon.s_core_count`. The agent's protocol keeps its version:
  an older client ignores the field, and a newer one reads an older
  agent's answer without it.
- The Apple Silicon screen names the kinds of core that a chip has,
  fastest first: `6S + 12P`, `2S + 4P + 6E`, or `8P + 4E`. It shows no dash for a kind
  that is not there.
- A name we have not seen yet still counts nowhere.

## Alternatives

- Super cores counted as P-cores: no new field, but then the chip's own
  "Performance" cores would have to become E-cores, which they are not
  on an M5 Pro, and an M6 has E-cores of its own.
