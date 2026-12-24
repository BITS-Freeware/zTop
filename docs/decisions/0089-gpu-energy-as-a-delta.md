# 0089 — GPU energy is read as a delta of two samples

Date: 2026-12-23
Status: accepted; replaces how decision 0011 samples `GPU Energy`

## Context

Decision 0011 read `GPU Energy` with `IOReportCreateSamples`, passing
the previous sample as the third argument, because a probe could read a
value only that way. IOReport has no public documentation. In every
other caller we found, that argument is null and the difference comes
from `IOReportCreateSamplesDelta`. On an M5 Pro with macOS 27, release 0.2.1
ended within seconds: the crash was the release of that previous sample,
whose pointer no longer named an object. Tests that read each source
alone showed the same, and that GPU utilization and the SMC were sound.
An M6 with macOS 27.3 crashed the same way, and stayed up with
the change below. What the call does with an object passed there is not
documented.

The collector also remembered the channel's position from its first
sample. A sample need not list its channels in the order of the request
or of the sample before.

## Decision

- Each refresh takes one sample with a null third argument, and
  `IOReportCreateSamplesDelta` gives what each channel counted since the
  sample before. Watts are that count over the time between the two.
- `GPU Energy` is found by name in every delta.
- The collector holds each CoreFoundation object it owns in a type that
  releases it once, on drop. An object's type is checked before it is
  used as that type.
- Each source (GPU energy, GPU utilization, and the SMC) has a live test
  that reads it alone many times, so a source that ends the process
  names itself.

## Consequences

- The first sample still reports no GPU watts, as before.
- A hosted CI Mac is a virtual machine without these sources, so the
  tests prove something only on a real Mac. A release that changes this
  file runs them there first.
