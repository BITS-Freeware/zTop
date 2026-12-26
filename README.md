# zTop

Resource monitoring for a mixed fleet of Macs and Linux machines.

- **`ztop`**, a terminal utility for macOS (signed download or Homebrew) and Linux (apt). Run it on its own and it is a full interactive monitor, at least the equal of `htop` for processes and of `asitop` for Apple Silicon power, frequency, and GPU data. Run `ztop agent` and it serves those metrics over pinned TLS; run `ztop hub` and one machine collects from every agent. Prometheus can read either one ([docs/prometheus.md](docs/prometheus.md)).
- **zTop for Linux** (`desktop/`), a GTK4 desktop app that watches every machine at once through the agent and hub. See [desktop/README.md](desktop/README.md).
- **zTop**, an app for iPhone, iPad, and Mac that does the same. The app is developed separately.

On Debian, Ubuntu or Raspberry Pi OS (64-bit), install `ztop` with:

    curl -fsSL https://downloads.bristleconeit.com/ztop/install.sh | sh

It adds zTop's signed apt repository, so `sudo apt upgrade` keeps it current. On Arch Linux and Omarchy, build the `ztop-monitor` package with makepkg ([packaging/arch](packaging/arch/README.md)). On a Mac, download the [signed `ztop` command](https://downloads.bristleconeit.com/ztop/mac/cli/ztop-latest-macos.zip) and move it to a directory on your `PATH`, or build it with the Homebrew formula ([packaging](packaging/README.md#macos-signed-download)).

Status: 0.3, an early release. [DESIGN.md](DESIGN.md) says what zTop sets out to do, [docs/architecture.md](docs/architecture.md) how the code does it, [ROADMAP.md](ROADMAP.md) what comes next, and [STATUS.md](STATUS.md) where work stands.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any contribution you submit for inclusion in this work, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.

## History

zTop was first built in a personal working repository and moved here for its 0.1.0 release. Earlier, that repository held an end-to-end encrypted messenger, now [Thrum](https://github.com/BITS-Freeware/Thrum).
