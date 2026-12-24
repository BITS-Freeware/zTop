# Roadmap

What comes next, and what is built. [STATUS.md](STATUS.md) says where the work stands today, and [docs/parity.md](docs/parity.md) lists every feature with the test or recorded check behind it.

## Next

- **A release** with the work since 0.2.1; [CHANGELOG.md](CHANGELOG.md) lists it.
- **The Arch User Repository.** The first upload of `ztop-monitor` and `ztop-desktop`, prepared by `packaging/arch/prepare-aur.sh`. It waits on the AUR, which is not accepting new accounts.
- **Recorded runs on real hardware.** zTop for Linux on a machine with temperature sensors and fans, and the agent's budget over a full hour on a busy macOS and a busy Linux host.
- **Sensors on newer Apple chips.** The SMC's key names change with each generation, so each new chip needs its own list.

## Later Candidates

BSD, and push notifications through a hub. The iPhone app is developed with the iPad and Mac app.

## Not Planned

Remote command execution of any kind, a cloud service, accounts, and Windows.

## Built

**0.1.0**, the terminal monitor, agent, and hub:

| Milestone | What it brought |
| --- | --- |
| M0 | The workspace, the fixture format, and `ztop capture` |
| M1 | The Linux collector, and the first terminal interface |
| M2 | The macOS collector, with Apple Silicon power and frequency without root |
| M3 | Parity with `htop` and `asitop` in the terminal |
| M4 | The agent, its protocol, pairing, and TLS |
| M5 | The Swift client and the iPad and Mac app, now developed separately |
| M6 | Host detail and alerts in the app, and `ztop hub` |
| M7 | Homebrew and `.deb` packages, and the man page |
| M8 | Fuzzing, the threat model review, and the agent's budget |

**zTop for Linux**, from 0.2.0 on (decision 0065); its `.deb` and Flatpak came after that release:

| Milestone | What it brought |
| --- | --- |
| L1 | The fleet list and pairing |
| L2 | Host detail, with history charts (decision 0077). Temperatures and fans still wait on a run against a machine with sensors |
| L3 | Processes and signals (decision 0067) |
| L4 | Discovery, alerts, and the hub (decision 0075) |
| L5 | A `.deb`, a Flatpak, and the Arch package (decisions 0076 and 0083) |

**Metrics for Prometheus** (decision 0091): the agent and the hub answer `GET /metrics`; [docs/prometheus.md](docs/prometheus.md) says how to use it.

A milestone is done when `scripts/check.sh` and CI are green, what it added is checked off in the parity list, and STATUS.md says so.
