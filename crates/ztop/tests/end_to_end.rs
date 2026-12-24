// SPDX-License-Identifier: MIT OR Apache-2.0
//! The `ztop` program as a person runs it: real agents and hubs on
//! loopback ports, paired, read, and controlled through the command line
//! and the client library, and the terminal interface in a real terminal.
//!
//! Every program here gets a home directory of its own, so no test reads
//! or writes the state of the person running it.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ztop_core::client::{RemoteCollector, pair_with};
use ztop_core::collector::Collector;
use ztop_core::control::{Control, Plan};

/// How long anything may take before the test fails: far longer than it
/// needs, for a busy CI machine.
const PATIENCE: Duration = Duration::from_secs(30);

/// A home directory that goes away with the test. It sits in `/tmp`
/// because the path of the pairing socket inside it must stay short.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let home = PathBuf::from(format!(
            "/tmp/ztop-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&home).expect("a new home");
        Self(home)
    }

    /// `ztop` with `arguments`, at home here.
    fn ztop(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ztop"));
        command
            .args(arguments)
            .env("HOME", &self.0)
            .env_remove("XDG_CONFIG_HOME");
        command
    }

    /// Run `ztop` to its end with `input` on standard input.
    fn run(&self, arguments: &[&str], input: &str) -> Output {
        let mut child = self
            .ztop(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ztop starts");
        let mut stdin = child.stdin.take().expect("stdin");
        // A run that fails early closes its end first.
        let _ = stdin.write_all(input.as_bytes());
        drop(stdin);
        child.wait_with_output().expect("ztop ends")
    }

    /// The standard output of a run that must succeed.
    fn output(&self, arguments: &[&str], input: &str) -> String {
        let output = self.run(arguments, input);
        assert!(
            output.status.success(),
            "ztop {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The error text of a run that must fail.
    fn failure(&self, arguments: &[&str], input: &str) -> String {
        let output = self.run(arguments, input);
        assert!(!output.status.success(), "ztop {arguments:?} succeeded");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// Start a server and wait until its port answers.
    fn serve(&self, arguments: &[&str]) -> Server {
        self.serve_logging_to(arguments, Stdio::null())
    }

    fn serve_logging_to(&self, arguments: &[&str], log: impl Into<Stdio>) -> Server {
        let mut server = self.start(arguments, log);
        wait_for("the server's port", || {
            // A server that ended will never answer: say how it ended.
            if let Some(status) = server.child.try_wait().expect("the server's state") {
                panic!("the server ended: {status}");
            }
            server.connect()
        });
        server
    }

    /// Start a server, and wait for nothing.
    fn start(&self, arguments: &[&str], log: impl Into<Stdio>) -> Server {
        let port = free_port();
        let child = self
            .ztop(arguments)
            .args(["--port", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(log)
            .spawn()
            .expect("the server starts");
        Server {
            child,
            target: format!("127.0.0.1:{port}"),
        }
    }

    /// A pairing code and the server's fingerprint, from `ztop pair`.
    fn pair(&self, arguments: &[&str]) -> (String, String) {
        let arguments = [&["pair", "--json"], arguments].concat();
        let offer: serde_json::Value =
            serde_json::from_str(&self.output(&arguments, "")).expect("json");
        let text = |key: &str| offer[key].as_str().expect(key).to_string();
        (text("code"), text("fingerprint"))
    }
}

/// A port nothing uses. Nothing ever listens on it here: a program that
/// another test starts at this moment holds a copy of every open socket
/// until it runs, and a copy that listens would answer in the server's
/// place.
fn free_port() -> u16 {
    let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
    socket.set_reuseaddr(true).expect("a shared port");
    socket
        .bind(([127, 0, 0, 1], 0).into())
        .and_then(|()| socket.local_addr())
        .expect("a free port")
        .port()
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A running agent or hub, stopped when the test is done with it.
struct Server {
    child: Child,
    target: String,
}

impl Server {
    fn connect(&self) -> Option<()> {
        let stream = std::net::TcpStream::connect(&self.target).ok()?;
        // Nothing listens yet when the kernel hands the connection the
        // very port it is for: it then reached itself.
        (stream.local_addr().ok()? != stream.peer_addr().ok()?).then_some(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `probe`'s first answer, asked until [`PATIENCE`] runs out.
fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(answer) = probe() {
            return answer;
        }
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Regression: a server took connections before it had written its
/// certificate and opened the socket `ztop pair` asks. A server is up
/// when its port answers, when it prints its fingerprint, and when it
/// gives out a code, and whichever comes first, the others work.
#[test]
fn a_server_that_seems_up_is_up() {
    for _ in 0..5 {
        let home = Home::new();
        let agents = home.0.join("agents.json");
        std::fs::write(&agents, r#"{ "agents": [] }"#).expect("write");
        let agents = agents.to_str().expect("text");
        let agent: &[&str] = &["agent", "--tls", "--no-advertise"];
        let hub: &[&str] = &["hub", "--tls", "--agents", agents];
        for (server, pair) in [(agent, &[][..]), (hub, &["--hub"][..])] {
            // The port first.
            let running = home.serve(server);
            home.pair(pair);
            drop(running);

            // The fingerprint first.
            let mut running = home.start(server, Stdio::piped());
            let log = running.child.stdout.take().expect("a log");
            let printed = BufReader::new(log)
                .lines()
                .map_while(Result::ok)
                .find(|line| line.starts_with("TLS fingerprint: "));
            assert!(printed.is_some());
            running.connect().expect("a server that printed its pin");
            home.pair(pair);
            drop(running);

            // A code first.
            let running = home.start(server, Stdio::null());
            wait_for("a code", || {
                let asked = home.run(&[&["pair"], pair].concat(), "");
                asked.status.success().then_some(())
            });
            running.connect().expect("a server that gave out a code");
        }
    }
}

#[test]
fn an_agent_is_paired_read_and_controlled() {
    let home = Home::new();
    let agent = home.serve(&["agent", "--tls", "--allow-control", "--no-advertise"]);
    let target = agent.target.as_str();

    // The command line: pair once, then connect with the saved token.
    let (code, pin) = home.pair(&[]);
    assert_eq!(home.output(&["fingerprint"], "").trim(), pin);
    let stranger = home.failure(&["connect", target, "--tls", "--once"], "");
    assert!(stranger.contains("no saved trust"), "{stranger}");
    // The code goes in once, even when the agent has no sample to show
    // yet: offered again it is a wrong guess, and the agent then answers
    // 429 for a second.
    let once = ["connect", target, "--tls", "--once"];
    let first = [&once[..], &["--pin", &pin, "--code", "-"]].concat();
    home.run(&first, &format!("{code}\n"));
    let paired = wait_for("the first sample", || {
        let output = home.run(&once, "");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    });
    assert!(paired.starts_with(target), "{paired}");
    assert!(paired.contains(" processes"), "{paired}");

    // Another certificate is refused, whatever the saved token says.
    let wrong = format!("SHA256:{}", "0".repeat(64));
    let refused = home.failure(&["connect", target, "--tls", "--once", "--pin", &wrong], "");
    assert!(!refused.contains("panicked"), "{refused}");

    // A spent code pairs nobody else.
    let spent = pair_with(target, &pin, &code).expect_err("the code is spent");
    assert!(spent.contains("used up"), "{spent}");
    let not_a_pin = pair_with(target, "SHA256:short", &code).expect_err("not a pin");
    assert!(not_a_pin.contains("SHA256:<64 hex>"), "{not_a_pin}");

    // The library: samples, history, and the signal catalog.
    let (code, _) = home.pair(&[]);
    let token = pair_with(target, &pin, &code).expect("a token");
    let mut remote = RemoteCollector::tls(target.into(), &pin, Some(token)).expect("a pin");
    assert!(!remote.is_local());
    let sample = remote.sample().expect("a sample");
    assert!(sample.processes.iter().all(|process| !process.is_thread));
    let history = wait_for("two samples of history", || {
        let history = remote.history(60).expect("history");
        (history.len() > 1).then_some(history)
    });
    assert!(history.iter().all(|sample| sample.processes.is_empty()));
    assert!(history.is_sorted_by_key(|sample| sample.timestamp_ms));

    // Control: the agent sends the signal, by its own number.
    let catalog = remote.signal_catalog().expect("the catalog");
    let term = catalog
        .iter()
        .find(|(name, _)| name.contains("TERM"))
        .expect("TERM is offered")
        .1;
    let mut sleeper = Command::new("sleep").arg("600").spawn().expect("sleep");
    let plan = Plan {
        pids: vec![sleeper.id(), 0],
        action: Control::Signal(term),
    };
    let results = remote.execute_plan(&plan);
    let _ = if results[0].1.is_err() {
        sleeper.kill()
    } else {
        Ok(())
    };
    let status = sleeper.wait().expect("the sleeper ends");
    assert_eq!(results[0], (sleeper.id(), Ok(())));
    assert!(results[1].1.is_err(), "pid 0 is never signalled");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(term)
    );

    // Without a token there is nothing to read and nothing to do.
    let mut unpaired = RemoteCollector::tls(target.into(), &pin, None).expect("a pin");
    assert!(unpaired.sample().is_err());
    let refusal = unpaired.execute_plan(&plan)[0].1.clone();
    assert!(refusal.is_err_and(|error| error.contains("pair")));

    // Codes that grant token management need the agent's consent.
    let manage = home.failure(&["pair", "--manage"], "");
    assert!(manage.contains("--allow-manage"), "{manage}");
}

#[test]
fn an_agent_without_tls_stays_on_loopback_and_takes_no_orders() {
    let home = Home::new();
    let open = home.failure(&["agent", "--bind", "0.0.0.0"], "");
    assert!(open.contains("--tls"), "{open}");
    let nonsense = home.failure(&["agent", "--bind", "nowhere"], "");
    assert!(nonsense.contains("IP address"), "{nonsense}");
    let nobody = home.failure(&["pair"], "");
    assert!(nobody.contains("no running server"), "{nobody}");
    let never_started = home.failure(&["fingerprint"], "");
    assert!(never_started.contains("--tls once"), "{never_started}");

    let agent = home.serve(&["agent"]);
    let mut remote = RemoteCollector::new(agent.target.clone());
    let sample = wait_for("the first sample", || remote.sample().ok());
    assert!(sample.memory.total.available);
    let plan = Plan {
        pids: vec![std::process::id()],
        action: Control::Signal(0),
    };
    let refused = remote.execute_plan(&plan)[0].1.clone();
    assert!(refused.is_err_and(|error| error.contains("--tls")));
    let offer = home.output(&["pair"], "");
    assert!(offer.contains("does not serve TLS"), "{offer}");
}

#[test]
fn a_hub_serves_the_agents_it_watches() {
    let agent_home = Home::new();
    let agent = agent_home.serve(&["agent", "--tls", "--no-advertise"]);
    let (code, pin) = agent_home.pair(&[]);
    let token = pair_with(&agent.target, &pin, &code).expect("a token");

    let home = Home::new();
    let agents = home.0.join("agents.json");
    let config = serde_json::json!({ "agents": [
        { "name": "host-a", "target": agent.target, "pin": pin, "token": token },
        { "name": "host-b", "target": "127.0.0.1:9", "pin": pin },
    ]});
    std::fs::write(&agents, config.to_string()).expect("write");
    let agents = agents.to_str().expect("text");
    let database = home.0.join("history.db");
    let database = database.to_str().expect("text");
    let arguments = ["hub", "--tls", "--agents", agents, "--db", database];

    // The file holds a token, so it must be private.
    permit(agents, 0o644);
    let shared = home.failure(&[&arguments[..], &["--port", "0"]].concat(), "");
    assert!(shared.contains("chmod 600"), "{shared}");
    permit(agents, 0o600);

    let hub = home.serve(&arguments);
    let (code, pin) = home.pair(&["--hub"]);
    assert_eq!(home.output(&["fingerprint", "--hub"], "").trim(), pin);
    let token = pair_with(&hub.target, &pin, &code).expect("a hub token");
    let client =
        || RemoteCollector::tls(hub.target.clone(), &pin, Some(token.clone())).expect("a pin");
    let hosts = wait_for("the first poll", || {
        let hosts = client().hub_hosts().expect("hosts");
        let settled = hosts.iter().any(|host| host.state == "live")
            && hosts.iter().any(|host| host.error.is_some());
        settled.then_some(hosts)
    });
    let state = |name: &str| {
        let host = hosts.iter().find(|host| host.name == name);
        host.expect("listed").state.clone()
    };
    assert_eq!(state("host-a"), "live");
    assert_eq!(state("host-b"), "pending", "it never answered");

    let mut through = client().through_hub("host-a");
    assert!(!through.sample().expect("a sample").processes.is_empty());
    let history = wait_for("two polls of history", || {
        let history = through.history(60).expect("history");
        (history.len() > 1).then_some(history)
    });
    assert!(history.is_sorted_by_key(|sample| sample.timestamp_ms));
    assert!(client().through_hub("host-b").sample().is_err());
    assert!(client().through_hub("nobody").sample().is_err());
    // A hub has no control to grant.
    let plan = Plan {
        pids: vec![std::process::id()],
        action: Control::Signal(0),
    };
    assert!(through.execute_plan(&plan)[0].1.is_err());

    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(database)
            .expect("the history")
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600, "the history is private");
}

/// A code printed at start stays out of a log other users can read: the
/// log says which private file holds it.
#[test]
fn a_shared_log_does_not_get_the_pairing_code() {
    let home = Home::new();
    let log = home.0.join("agent.log");
    let file = std::fs::File::create(&log).expect("a log");
    permit(&log, 0o644);
    let arguments = ["agent", "--tls", "--no-advertise", "--pair"];
    let agent = home.serve_logging_to(&arguments, file);
    let code_file = find(&home.0, "pairing-code").expect("the private file");
    let mode = std::fs::metadata(&code_file)
        .expect("the code")
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );
    let code = std::fs::read_to_string(&code_file).expect("the code");
    let logged = std::fs::read_to_string(&log).expect("the log");
    assert!(!logged.contains(code.trim()), "{logged}");
    assert!(
        logged.contains(code_file.to_str().expect("text")),
        "{logged}"
    );

    // The code in it pairs, read by the client from the file itself.
    let pin = home.output(&["fingerprint"], "");
    let connect = [
        "connect",
        &agent.target,
        "--tls",
        "--once",
        "--pin",
        pin.trim(),
    ];
    let code_file = code_file.to_str().expect("text");
    let paired = home.run(&[&connect[..], &["--code-file", code_file]].concat(), "");
    wait_for("the first sample", || {
        home.run(&connect, "").status.success().then_some(())
    });
    let error = String::from_utf8_lossy(&paired.stderr);
    assert!(!error.contains("code"), "{error}");
}

fn permit(path: impl AsRef<Path>, mode: u32) {
    let permissions = std::os::unix::fs::PermissionsExt::from_mode(mode);
    std::fs::set_permissions(path, permissions).expect("chmod");
}

/// `ztop` in a terminal of its own, 120 columns by 40 rows.
struct Terminal {
    child: Child,
    keys: std::fs::File,
    written: mpsc::Receiver<Vec<u8>>,
    /// Everything the program has written.
    log: Vec<u8>,
    /// How much of it is on `rows`.
    shown: usize,
    rows: Vec<Vec<char>>,
    cursor: (usize, usize),
}

impl Terminal {
    fn open(mut command: Command) -> Self {
        // SAFETY: plain calls on a descriptor this function owns; the
        // name `ptsname` returns is copied before anything else runs that
        // could replace it (the lock keeps other tests out).
        static NAMES: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let (master, path) = unsafe {
            let _alone = NAMES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0, "a terminal");
            let master = OwnedFd::from_raw_fd(fd);
            assert_eq!(libc::grantpt(fd), 0);
            assert_eq!(libc::unlockpt(fd), 0);
            let name = std::ffi::CStr::from_ptr(libc::ptsname(fd));
            (master, name.to_str().expect("a path").to_string())
        };
        let end = || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .expect("the terminal's other end")
        };
        let size = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let terminal = end();
        // SAFETY: `size` outlives the call.
        assert_eq!(
            unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        command
            .env("TERM", "xterm-256color")
            .stdin(end())
            .stdout(terminal)
            .stderr(end());
        // SAFETY: both calls are safe between fork and exec. They make the
        // terminal the program's own.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("ztop starts");
        // The command still holds the terminal; without it, the program's
        // end closes the last copy and the reader below sees the end.
        drop(command);
        let mut reader = std::fs::File::from(master.try_clone().expect("a reader"));
        let (sender, written) = mpsc::channel();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(count @ 1..) = reader.read(&mut chunk) {
                if sender.send(chunk[..count].to_vec()).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            keys: std::fs::File::from(master),
            written,
            log: Vec::new(),
            shown: 0,
            rows: vec![vec![' '; 120]; 40],
            cursor: (0, 0),
        }
    }

    fn press(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).expect("a key press");
    }

    /// Wait until `text` is on the screen.
    fn expect(&mut self, text: &str) {
        self.wait(text, |terminal| {
            let row = |row: &Vec<char>| row.iter().collect::<String>().contains(text);
            terminal.rows.iter().any(row)
        });
    }

    /// Wait until the program has written `sequence`.
    fn expect_written(&mut self, sequence: &str) {
        self.wait(sequence, |terminal| {
            let bytes = sequence.as_bytes();
            terminal.log.windows(bytes.len()).any(|part| part == bytes)
        });
    }

    fn wait(&mut self, what: &str, there: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !there(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.written.recv_timeout(left) {
                Ok(bytes) => {
                    self.log.extend(bytes);
                    while self.show_next() {}
                }
                Err(error) => {
                    let screen: Vec<String> =
                        self.rows.iter().map(|row| row.iter().collect()).collect();
                    panic!("no {what:?} ({error}); the screen:\n{}", screen.join("\n"));
                }
            }
        }
    }

    /// Put the next character of the log on the screen, or carry out the
    /// next escape sequence: cursor moves and clearing, which is all the
    /// interface needs to place text. False when the log ends first.
    fn show_next(&mut self) -> bool {
        let rest = &self.log[self.shown..];
        let Some(&first) = rest.first() else {
            return false;
        };
        if first == 0x1b {
            if rest.get(1).is_some_and(|next| *next != b'[') {
                self.shown += 2;
                return true;
            }
            let Some(length) = rest.iter().skip(2).position(|b| b.is_ascii_alphabetic()) else {
                return false;
            };
            let parameters = String::from_utf8_lossy(&rest[2..2 + length]).into_owned();
            let mut numbers = parameters.split(';').map(|n| n.parse().unwrap_or(1usize));
            match rest[2 + length] {
                b'H' => {
                    let row = numbers.next().unwrap_or(1).max(1) - 1;
                    self.cursor = (row, numbers.next().unwrap_or(1).max(1) - 1);
                }
                b'J' => self.rows.iter_mut().for_each(|row| row.fill(' ')),
                _ => {}
            }
            self.shown += length + 3;
            return true;
        }
        let length = match first {
            0..0x80 => 1,
            0x80..0xe0 => 2,
            0xe0..0xf0 => 3,
            _ => 4,
        };
        let Some(bytes) = rest.get(..length) else {
            return false;
        };
        let character = String::from_utf8_lossy(bytes).chars().next();
        let (row, column) = self.cursor;
        if let Some(cell) = self.rows.get_mut(row).and_then(|row| row.get_mut(column)) {
            *cell = character.unwrap_or(' ');
        }
        self.cursor.1 += 1;
        self.shown += length;
        true
    }

    /// Wait for the program to end by itself.
    fn close(mut self) -> std::process::ExitStatus {
        wait_for("ztop to quit", || self.child.try_wait().expect("a status"))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Entering and leaving the alternate screen.
const ENTER: &str = "\u{1b}[?1049h";
const LEAVE: &str = "\u{1b}[?1049l";

#[test]
fn the_interface_answers_keys_and_gives_the_terminal_back() {
    let home = Home::new();
    let mut terminal = Terminal::open(home.ztop(&["--delay", "0.2", "--no-color"]));
    terminal.expect_written(ENTER);
    terminal.expect("procs");
    // Help opens over the table, and any key closes it.
    terminal.press("\u{1b}OP");
    terminal.expect("sort by memory, cpu, time");
    terminal.press("x");
    // Setup opens, and closing it saves the config.
    terminal.press("\u{1b}OQ");
    terminal.expect("Setup");
    terminal.press("\u{1b}OQ");
    let saved = wait_for("the saved config", || find(&home.0, "config.json"));
    assert!(saved.starts_with(&home.0));
    terminal.press("q");
    terminal.expect_written(LEAVE);
    assert!(terminal.close().success());
}

#[test]
fn the_interface_shows_a_remote_agent() {
    let home = Home::new();
    let agent = home.serve(&["agent"]);
    let mut terminal = Terminal::open(home.ztop(&["--delay", "0.2", "connect", &agent.target]));
    terminal.expect_written(ENTER);
    terminal.expect("procs");
    // This machine's process of the same number is not the row's. Paused,
    // the refusal stays until it has been read.
    terminal.press("Zje");
    terminal.expect("paused · remote view");
    // Ctrl-C ends it from anywhere, a prompt included.
    terminal.press("/\u{3}");
    terminal.expect_written(LEAVE);
    assert!(terminal.close().success());
}

/// The first file called `name` under `dir`.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            find(&path, name)
        } else {
            path.ends_with(name).then_some(path)
        }
    })
}
