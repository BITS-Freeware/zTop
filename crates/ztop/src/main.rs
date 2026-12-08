// SPDX-License-Identifier: MIT OR Apache-2.0
//! The `ztop` command line: one binary for the TUI, capture, the agent and the hub.

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ztop_core::collector::Collector;

/// The `ztop` command line.
#[derive(Debug, Parser)]
#[command(
    name = "ztop",
    version,
    about = "A system monitor for one host and your fleet, in a terminal."
)]
struct Cli {
    /// Show only these process ids, comma separated (htop's `-p`).
    #[arg(short = 'p', long, value_delimiter = ',')]
    pids: Vec<u32>,

    /// Seconds between samples; at least 0.1 (htop's `-d`).
    #[arg(short = 'd', long, default_value_t = 1.0)]
    delay: f64,

    /// Show only this user's processes at startup (htop's `-u`).
    #[arg(short = 'u', long)]
    user: Option<String>,

    /// Sort by this key at startup: one of pid, user, cpu, mem, res, virt,
    /// shr, pri, nice, time, start, core, ppid, name, command (htop's `-s`).
    #[arg(short = 's', long)]
    sort: Option<String>,

    /// Start in tree view (htop's `-t`).
    #[arg(short = 't', long)]
    tree: bool,

    /// Render without colors, ignoring the saved theme for this run.
    #[arg(long)]
    no_color: bool,

    /// Refuse every action that changes the system: signals and renice
    /// are disabled for this run.
    #[arg(long)]
    readonly: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Record this host's raw inputs as a fixture for collector tests.
    Capture {
        /// Directory to write the fixture into.
        #[arg(long, default_value = "capture")]
        out: PathBuf,
    },
    /// Serve the agent protocol on the loopback interface.
    Agent {
        /// TCP port to listen on.
        #[arg(long, default_value_t = 7100)]
        port: u16,
        /// Address to bind. Loopback by default; anything wider needs
        /// --tls, so no unauthenticated metrics ever leave the machine.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// Show a pairing code a client can trade for a token. A
        /// service should leave this out: run `ztop pair` when you
        /// pair a client instead.
        #[arg(long)]
        pair: bool,
        /// Let paired tokens send signals and renice here.
        #[arg(long)]
        allow_control: bool,
        /// Let a code grant token management: the code --pair prints,
        /// or one from `ztop pair --manage`. Pair your own client with
        /// it, not every client.
        #[arg(long)]
        allow_manage: bool,
        /// Skip the Bonjour advertisement that --tls turns on.
        #[arg(long)]
        no_advertise: bool,
        /// Hand out no codes once started: `ztop pair` gets no answer
        /// from this agent.
        #[arg(long)]
        no_pair_socket: bool,
        /// Serve HTTPS with a self-signed certificate and require tokens.
        #[arg(long)]
        tls: bool,
    },
    /// Serve the hub protocol, polling the agents in --agents.
    Hub {
        /// TCP port to listen on.
        #[arg(long, default_value_t = 7101)]
        port: u16,
        /// The agents to watch, as a JSON file of
        /// {"agents":[{"name","target","pin"?,"token"?}]}.
        #[arg(long)]
        agents: Option<PathBuf>,
        /// Where the history lives (SQLite); default under the state
        /// directory.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Address to bind; anything wider than loopback needs --tls.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// Print a pairing code so a client can pair with the hub. A
        /// service should leave this out: run `ztop pair --hub` when
        /// you pair a client instead.
        #[arg(long)]
        pair: bool,
        /// Let a code grant token management: the code --pair prints,
        /// or one from `ztop pair --hub --manage`.
        #[arg(long)]
        allow_manage: bool,
        /// Hand out no codes once started: `ztop pair --hub` gets no
        /// answer from this hub.
        #[arg(long)]
        no_pair_socket: bool,
        /// Serve HTTPS with a self-signed certificate and enforce
        /// tokens.
        #[arg(long)]
        tls: bool,
    },
    /// Ask this user's running agent (or hub) for a pairing code, to
    /// pair one client. Prints the code and the TLS fingerprint.
    Pair {
        /// Ask the hub instead of the agent.
        #[arg(long)]
        hub: bool,
        /// A code that also grants token management; the server must
        /// have been started with --allow-manage.
        #[arg(long)]
        manage: bool,
        /// Print one line of JSON: {"code", "fingerprint",
        /// "valid_seconds"}.
        #[arg(long)]
        json: bool,
    },
    /// Print the TLS fingerprint of this user's agent (or hub) from its
    /// certificate, for pinning.
    Fingerprint {
        /// The hub's fingerprint instead of the agent's.
        #[arg(long)]
        hub: bool,
    },
    /// Drive the TUI from a remote agent or hub.
    Connect {
        /// Target to connect to, e.g. `127.0.0.1:7100`.
        target: String,
        /// Connect over TLS with the agent's self-signed certificate,
        /// verified against `--pin`.
        #[arg(long)]
        tls: bool,
        /// The agent's certificate fingerprint, exactly as the agent
        /// printed it: `SHA256:<64 hex>`.
        #[arg(long, requires = "tls")]
        pin: Option<String>,
        /// The agent's pairing code, traded once for a token and then
        /// saved under the state directory for this host. `-` reads it
        /// from standard input, or asks for it on a terminal, so it
        /// never shows in the process list other users can read.
        #[arg(long, requires_all = ["tls", "pin"], conflicts_with = "code_file")]
        code: Option<String>,
        /// Read the pairing code from the first line of this file.
        #[arg(long, requires_all = ["tls", "pin"])]
        code_file: Option<PathBuf>,
        /// Read one sample, print a one-line summary, and exit: the
        /// non-interactive client for scripts and CI pairing checks.
        #[arg(long)]
        once: bool,
    },
    /// Render one TUI frame from a recorded fixture and print it.
    Replay {
        /// Fixture directory to load (a `ztop capture` output).
        dir: PathBuf,
    },
}

/// Build the run flags from the CLI; `readonly` is passed in so a caller
/// can decide it apart from the flag.
fn flags_from(cli: &Cli, readonly: bool) -> Result<ztop_tui::RunFlags, Box<dyn Error>> {
    // NaN compares false with everything and infinity (or a huge
    // value) does not fit a Duration, so both are refused here rather
    // than reaching Duration's panic.
    let delay = std::time::Duration::try_from_secs_f64(cli.delay)
        .ok()
        .filter(|delay| *delay >= ztop_tui::MIN_DELAY)
        .ok_or_else(|| {
            format!(
                "delay must be a number of seconds, at least {}",
                ztop_tui::MIN_DELAY.as_secs_f64()
            )
        })?;
    Ok(ztop_tui::RunFlags {
        readonly,
        user: cli.user.clone(),
        sort: match &cli.sort {
            Some(name) => Some(name.parse()?),
            None => None,
        },
        delay,
        signals: None,
    })
}

/// The run flags for `ztop connect` (decision 0042): `--readonly` works
/// as it does locally, and unless it is given, the signal menu is
/// numbered by the agent's own catalog, which `catalog` reads. A catalog
/// that can't be read leaves the menu empty, so no signal goes out under
/// this machine's numbers. The agent still decides every action by its
/// own rules (`--allow-control` and the token's `control` right), and
/// the collector refuses control without TLS.
fn connect_flags(
    cli: &Cli,
    catalog: impl FnOnce() -> Result<Vec<(String, i32)>, ztop_core::collector::CollectError>,
) -> Result<ztop_tui::RunFlags, Box<dyn Error>> {
    let mut flags = flags_from(cli, cli.readonly)?;
    if !flags.readonly {
        flags.signals = Some(catalog().unwrap_or_default());
    }
    Ok(flags)
}

/// One gibibyte, for the `--once` summary line.
const GIB: f64 = 1_073_741_824.0;

/// `connect --once`: read the agent's latest sample, print a one-line
/// summary, and exit. The CPU figure is the agent's own measurement over
/// its last sampling interval, so a lone read is still a live rate;
/// memory and swap render as `used/total GiB` with `-` for a value the
/// host does not report.
fn connect_once(
    mut collector: ztop_core::client::RemoteCollector,
    target: &str,
) -> Result<(), Box<dyn Error>> {
    let sample = collector.sample()?;
    let cpu = if sample.cpu.busy_percent.is_empty() {
        "-".to_string()
    } else {
        let mean =
            sample.cpu.busy_percent.iter().sum::<f64>() / sample.cpu.busy_percent.len() as f64;
        format!("{mean:.1}%")
    };
    let seconds = if sample.uptime.available {
        let total = sample.uptime.value.max(0.0) as u64;
        format!(
            "{}:{:02}:{:02}",
            total / 3600,
            (total % 3600) / 60,
            total % 60
        )
    } else {
        "-".to_string()
    };
    let used = |value: &ztop_core::model::Metric| {
        if value.available {
            format!("{:.1}", value.value / GIB)
        } else {
            "-".to_string()
        }
    };
    let system = if sample.system.is_empty() {
        "system unknown".to_string()
    } else {
        printable(&sample.system)
    };
    println!(
        "{target} · {system} · up {seconds} · cpu {cpu} · mem {}/{} GiB · swap {}/{} GiB · load {:.2} {:.2} {:.2} · {} processes",
        used(&sample.memory.used),
        used(&sample.memory.total),
        used(&sample.memory.swap_used),
        used(&sample.memory.swap_total),
        sample.load_avg[0],
        sample.load_avg[1],
        sample.load_avg[2],
        sample.processes.len(),
    );
    Ok(())
}

/// `text` from a remote server with control characters replaced, so a
/// paired server cannot move the cursor or rewrite the terminal of the
/// person reading its summary (audit F-30).
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// The pairing code `connect` trades: given on the command line, `-`
/// for standard input (a prompt on a terminal), or a file's first
/// line. `None` when no code was given.
fn pairing_code(
    given: Option<&str>,
    file: Option<&std::path::Path>,
    stdin: &mut dyn std::io::BufRead,
    terminal: bool,
) -> Result<Option<String>, String> {
    let line = match (given, file) {
        (Some("-"), _) => {
            if terminal {
                eprint!("Pairing code: ");
            }
            let mut line = String::new();
            stdin
                .read_line(&mut line)
                .map_err(|error| format!("reading the pairing code failed: {error}"))?;
            line
        }
        (Some(code), _) => {
            eprintln!(
                "ztop: a code given on the command line is visible to other users while this runs; pass --code - to type it instead"
            );
            code.to_string()
        }
        (None, Some(path)) => std::fs::read_to_string(path)
            .map_err(|error| format!("reading {} failed: {error}", path.display()))?
            .lines()
            .next()
            .unwrap_or_default()
            .to_string(),
        (None, None) => return Ok(None),
    };
    let code = line.trim().to_string();
    if code.is_empty() {
        return Err("the pairing code is empty".to_string());
    }
    Ok(Some(code))
}

/// The saved token to reuse under `pin`: only one saved under the same
/// pin. Before this (audit F-20) a saved token went to whatever host
/// answered under a newly typed pin.
fn saved_token_for(pin: &str, saved: Option<(String, String)>) -> Option<String> {
    let given = ztop_core::client::parse_pin(pin)?;
    saved
        .filter(|(saved_pin, _)| ztop_core::client::parse_pin(saved_pin) == Some(given))
        .map(|(_, token)| token)
}

/// `ztop pair`: ask the running server for a code and print it.
fn pair_command(hub: bool, manage: bool, json: bool) -> Result<(), Box<dyn Error>> {
    let dir = ztop_core::paths::state_dir().ok_or("pair: no home directory")?;
    let dir = if hub { dir.join("hub") } else { dir };
    let offer = ztop_agent::pair_socket::request(&dir, manage)?;
    if json {
        println!("{}", serde_json::to_string(&offer)?);
        return Ok(());
    }
    println!(
        "Pairing code: {} (valid for {} minutes)",
        offer.code,
        offer.valid_seconds / 60
    );
    match &offer.fingerprint {
        Some(fingerprint) => println!("TLS fingerprint: {fingerprint}"),
        None => println!("This server does not serve TLS: it pairs local clients only."),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ztop: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    match cli.command {
        None => {
            // The live sampler runs on Linux and macOS; other platforms get
            // a placeholder that reports itself unavailable in the TUI
            // header.
            #[cfg(target_os = "linux")]
            let mut collector = ztop_core::linux::LinuxCollector::default();
            #[cfg(target_os = "macos")]
            let mut collector = ztop_core::macos_live::MacOsCollector::default();
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let mut collector = ztop_tui::UnavailableCollector;
            // Load the saved setup; `--no-color` overrides the theme once,
            // without saving that override.
            let mut config = ztop_tui::Config::load();
            if cli.no_color {
                config.theme = ztop_tui::Theme::Mono;
            }
            if cli.tree {
                config.start_in_tree = true;
            }
            let flags = flags_from(&cli, cli.readonly)?;
            ztop_tui::run(&mut collector, &cli.pids, config, flags)?;
        }
        Some(Command::Capture { out }) => {
            let count = ztop_core::capture::capture_to(&out)?;
            println!("wrote {count} entries to {}", out.display());
        }
        Some(Command::Agent {
            port,
            bind,
            pair,
            allow_control,
            allow_manage,
            no_advertise,
            no_pair_socket,
            tls,
        }) => {
            let bind: std::net::IpAddr = match bind.parse() {
                Ok(addr) => addr,
                Err(_) => {
                    eprintln!("ztop-agent: --bind must be an IP address");
                    std::process::exit(2);
                }
            };
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(ztop_agent::serve(
                bind,
                port,
                pair,
                tls,
                allow_control,
                allow_manage,
                !no_advertise,
                !no_pair_socket,
            ))?;
        }
        Some(Command::Hub {
            port,
            ref agents,
            ref db,
            ref bind,
            pair,
            allow_manage,
            no_pair_socket,
            tls,
        }) => {
            // The agent list and the history default under the state
            // directory; a hub needs a real home, so a missing state
            // dir is an error, not a silent memory-only hub.
            let home = ztop_core::paths::state_dir()
                .map(|dir| dir.join("hub"))
                .ok_or_else(|| {
                    std::io::Error::other("no home directory: pass --agents and --db")
                })?;
            let agents_path = agents.clone().unwrap_or_else(|| home.join("agents.json"));
            let db_path = db.clone().unwrap_or_else(|| home.join("history.db"));
            let bind: std::net::IpAddr = bind.parse().map_err(|error| {
                std::io::Error::other(format!("{bind} is not an address: {error}"))
            })?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(ztop_hub::serve(
                bind,
                port,
                &agents_path,
                &db_path,
                pair,
                allow_manage,
                tls,
                !no_pair_socket,
            ))?;
        }
        Some(Command::Pair { hub, manage, json }) => pair_command(hub, manage, json)?,
        Some(Command::Fingerprint { hub }) => {
            let dir = ztop_core::paths::state_dir().ok_or("fingerprint: no home directory")?;
            let dir = if hub { dir.join("hub") } else { dir };
            let fingerprint = ztop_agent::tls::fingerprint_in(&dir).map_err(|error| {
                format!(
                    "no certificate in {}: {error}. Start the server with --tls once first",
                    dir.display()
                )
            })?;
            println!("{fingerprint}");
        }
        Some(Command::Connect {
            ref target,
            tls,
            ref pin,
            ref code,
            ref code_file,
            once,
        }) => {
            let mut config = ztop_tui::Config::load();
            if cli.no_color {
                config.theme = ztop_tui::Theme::Mono;
            }
            if cli.tree {
                config.start_in_tree = true;
            }
            let collector = if tls {
                // The trust flow (decision 0041): pair with `--code`,
                // otherwise reuse the saved token; a pin is always
                // needed, given or saved.
                let dir = ztop_core::paths::state_dir()
                    .ok_or("connect: no home directory, so nowhere to save the host's trust")?;
                let given_pin = pin.clone();
                let saved = ztop_core::client::load_host_token(&dir, target);
                let code = {
                    use std::io::IsTerminal;
                    let terminal = std::io::stdin().is_terminal();
                    pairing_code(
                        code.as_deref(),
                        code_file.as_deref(),
                        &mut std::io::stdin().lock(),
                        terminal,
                    )?
                };
                let (pin_value, token) = match (&given_pin, &code) {
                    (Some(pin), Some(code)) => {
                        let token = ztop_core::client::pair_with(target, pin, code)?;
                        ztop_core::client::save_host_token(&dir, target, pin, &token)?;
                        (pin.clone(), Some(token))
                    }
                    (Some(pin), None) => (pin.clone(), saved_token_for(pin, saved)),
                    (None, Some(_)) => {
                        return Err(
                            "connect: --code needs --pin: the agent prints it at startup".into(),
                        );
                    }
                    (None, None) => {
                        let (pin, token) = saved.ok_or(
                            "connect: no saved trust for this host: connect once with --tls --pin ... --code ...",
                        )?;
                        (pin, Some(token))
                    }
                };
                ztop_core::client::RemoteCollector::tls(target.clone(), &pin_value, token)?
            } else {
                ztop_core::client::RemoteCollector::new(target.clone())
            };
            if once {
                return connect_once(collector, target);
            }
            // Signals and renice go to the agent through the collector
            // (decision 0042), never to this machine's process table.
            let flags = connect_flags(&cli, || collector.signal_catalog())?;
            // Fetched on its own thread, so an agent that stops answering
            // never freezes the keys for the fetch's whole timeout.
            let mut collector = ztop_core::collector::Background::new(collector)?;
            ztop_tui::run(&mut collector, &cli.pids, config, flags)?;
        }
        Some(Command::Replay { dir }) => {
            // One rendered frame through the production draw path: the same
            // journey a live sample would take, without needing a terminal.
            let sample = ztop_core::sample_from_fixture(&dir)?;
            let ui = ztop_tui::Ui {
                sample: Some(sample),
                ..ztop_tui::Ui::new()
            };
            for line in ztop_tui::draw_lines(&ui, 80, 24) {
                println!("{line}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_delay_that_is_not_a_duration_is_refused() {
        for delay in ["nan", "inf", "-inf", "1e300", "0.01"] {
            let flag = format!("--delay={delay}");
            let cli = Cli::try_parse_from(["ztop", flag.as_str()]).expect("parses");
            let error = flags_from(&cli, false).expect_err(delay).to_string();
            assert!(error.contains("delay must be"), "{delay}: {error}");
        }
        let cli = Cli::try_parse_from(["ztop", "--delay", "2.5"]).expect("parses");
        let flags = flags_from(&cli, false).expect("a normal delay");
        assert_eq!(flags.delay, std::time::Duration::from_millis(2500));
    }

    /// `ztop connect` used to run read-only whatever the flags said, so
    /// remote control (decision 0042) could not be reached. It now
    /// follows `--readonly`, numbers the signal menu by the agent's
    /// catalog, and never reads the catalog for a read-only run.
    #[test]
    fn connect_follows_readonly_and_uses_the_agents_signal_numbers() {
        let cli = Cli::try_parse_from(["ztop", "connect", "host-a:7100"]).expect("parses");
        let flags = connect_flags(&cli, || Ok(vec![("STOP".to_string(), 17)])).expect("flags");
        assert!(!flags.readonly);
        assert_eq!(flags.signals, Some(vec![("STOP".to_string(), 17)]));

        let cli =
            Cli::try_parse_from(["ztop", "--readonly", "connect", "host-a:7100"]).expect("parses");
        let flags =
            connect_flags(&cli, || panic!("a read-only run reads no catalog")).expect("flags");
        assert!(flags.readonly);
        assert_eq!(flags.signals, None);

        let cli = Cli::try_parse_from(["ztop", "connect", "host-a:7100"]).expect("parses");
        let flags = connect_flags(&cli, || {
            Err(ztop_core::collector::CollectError::Unavailable {
                origin: "agent",
                what: "an understandable signal catalog",
            })
        })
        .expect("flags");
        assert_eq!(
            flags.signals,
            Some(Vec::new()),
            "an unreadable catalog leaves no signals"
        );
    }

    #[test]
    fn no_subcommand_is_the_tui() {
        let cli = Cli::try_parse_from(["ztop"]).expect("parses");
        assert!(cli.command.is_none());
    }

    #[test]
    fn capture_takes_an_out_dir() {
        let cli =
            Cli::try_parse_from(["ztop", "capture", "--out", "/tmp/fixture"]).expect("parses");
        assert!(matches!(cli.command, Some(Command::Capture { .. })));
    }

    #[test]
    fn agent_and_hub_take_a_port() {
        let cli = Cli::try_parse_from(["ztop", "agent", "--port", "8000"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Agent {
                port: 8000,
                bind: _,
                pair: false,
                allow_control: false,
                allow_manage: false,
                no_advertise: false,
                no_pair_socket: false,
                tls: false
            })
        ));
        let cli = Cli::try_parse_from(["ztop", "agent", "--pair"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Agent { pair: true, .. })
        ));
        let cli = Cli::try_parse_from(["ztop", "agent", "--tls"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Agent { tls: true, .. })
        ));
        let cli = Cli::try_parse_from(["ztop", "hub"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Hub {
                port: 7101,
                agents: None,
                db: None,
                bind: _,
                pair: false,
                allow_manage: false,
                no_pair_socket: false,
                tls: false
            })
        ));
        // A service grants management to on-demand codes without --pair.
        let cli =
            Cli::try_parse_from(["ztop", "agent", "--tls", "--allow-manage"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Agent {
                allow_manage: true,
                pair: false,
                ..
            })
        ));
        let cli = Cli::try_parse_from(["ztop", "pair", "--hub", "--json"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Pair {
                hub: true,
                manage: false,
                json: true
            })
        ));
    }

    /// Regression (audit F-08): the code could only be given on the
    /// command line, which every local user can read while `connect`
    /// runs. `-` reads it from standard input, and `--code-file` from a
    /// file.
    #[test]
    fn the_pairing_code_can_come_from_stdin_or_a_file() {
        let mut stdin = std::io::Cursor::new(b"abcd2345\nrest\n".to_vec());
        assert_eq!(
            pairing_code(Some("-"), None, &mut stdin, false),
            Ok(Some("abcd2345".to_string()))
        );
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(pairing_code(Some("-"), None, &mut empty, false).is_err());
        let file = std::env::temp_dir().join(format!("ztop-code-{}", std::process::id()));
        std::fs::write(&file, "wxyz6789\n").expect("write");
        let mut unused = std::io::Cursor::new(Vec::new());
        assert_eq!(
            pairing_code(None, Some(&file), &mut unused, false),
            Ok(Some("wxyz6789".to_string()))
        );
        let _ = std::fs::remove_file(&file);
        assert_eq!(pairing_code(None, None, &mut unused, false), Ok(None));
        // A code without a pin is refused while parsing, before a
        // typed or piped code is read and then thrown away.
        for code in [["--code", "-"], ["--code-file", "f"]] {
            assert!(
                Cli::try_parse_from(["ztop", "connect", "--tls", code[0], code[1], "host-b:7100"])
                    .is_err()
            );
        }
        let cli = Cli::try_parse_from([
            "ztop",
            "connect",
            "--tls",
            "--pin",
            "SHA256:00",
            "--code",
            "-",
            "host-b:7100",
        ])
        .expect("parses");
        assert!(
            matches!(cli.command, Some(Command::Connect { code: Some(ref code), .. }) if code == "-")
        );
        assert!(
            Cli::try_parse_from([
                "ztop",
                "connect",
                "--tls",
                "--code",
                "x",
                "--code-file",
                "f",
                "host-b:7100",
            ])
            .is_err(),
            "one source of code at a time"
        );
    }

    /// Regression (audit F-20): a saved token was sent under a newly
    /// typed pin, to whatever host answered with that certificate.
    #[test]
    fn a_saved_token_is_reused_only_under_its_own_pin() {
        let pin_a = format!("SHA256:{}", "ab".repeat(32));
        let pin_b = format!("SHA256:{}", "cd".repeat(32));
        let saved = Some((pin_a.clone(), "token-a".to_string()));
        assert_eq!(
            saved_token_for(&pin_a, saved.clone()),
            Some("token-a".to_string())
        );
        // The same pin in other letter case is the same pin.
        let shouted = format!("SHA256:{}", "AB".repeat(32));
        assert_eq!(
            saved_token_for(&shouted, saved.clone()),
            Some("token-a".to_string())
        );
        assert_eq!(saved_token_for(&pin_b, saved), None);
        assert_eq!(saved_token_for(&pin_a, None), None);
    }

    /// Regression (audit F-30): `connect --once` printed the server's
    /// strings raw, terminal escapes included.
    #[test]
    fn remote_strings_are_printed_without_control_characters() {
        assert_eq!(printable("Linux 6.1\u{1b}[2J\r\n"), "Linux 6.1?[2J??");
        assert_eq!(printable("macOS 15.1"), "macOS 15.1");
    }

    #[test]
    fn connect_takes_a_target() {
        let cli = Cli::try_parse_from(["ztop", "connect", "host-b:7100"]).expect("parses");
        assert!(matches!(cli.command, Some(Command::Connect { .. })));
    }

    #[test]
    fn connect_once_flag_parses() {
        let cli = Cli::try_parse_from([
            "ztop",
            "connect",
            "--tls",
            "--pin",
            "SHA256:00",
            "--code",
            "ABCDEF",
            "--once",
            "127.0.0.1:7100",
        ])
        .expect("parses");
        let Some(Command::Connect { once, .. }) = cli.command else {
            panic!("expected the connect subcommand");
        };
        assert!(once);
    }

    #[test]
    fn replay_takes_a_fixture_dir() {
        let cli = Cli::try_parse_from(["ztop", "replay", "/tmp/fixture"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(Command::Replay { dir }) if dir == Path::new("/tmp/fixture")
        ));
    }

    #[test]
    fn no_color_flag_parses() {
        let cli = Cli::try_parse_from(["ztop", "--no-color"]).expect("parses");
        assert!(cli.no_color);
        let cli = Cli::try_parse_from(["ztop"]).expect("parses");
        assert!(!cli.no_color);
    }

    #[test]
    fn pids_parse_comma_separated() {
        let cli = Cli::try_parse_from(["ztop", "-p", "7,42"]).expect("parses");
        assert!(cli.pids == vec![7, 42]);

        // Repeated flags accumulate; no `-p` means no filter.
        let cli = Cli::try_parse_from(["ztop", "-p", "7", "--pids", "42"]).expect("parses");
        assert!(cli.pids == vec![7, 42]);
        let cli = Cli::try_parse_from(["ztop"]).expect("parses");
        assert!(cli.pids.is_empty());
    }
}
