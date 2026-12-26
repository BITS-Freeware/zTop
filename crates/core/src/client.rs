// SPDX-License-Identifier: MIT OR Apache-2.0
//! The protocol client: fetch samples from an agent or hub.
//!
//! [`RemoteCollector`] implements [`Collector`] by fetching
//! `/v1/snapshot` over HTTP/1.1, so `ztop connect` can drive the
//! regular TUI loop against a remote host. Plain loopback needs no
//! TLS; for a remote host the collector speaks TLS (rustls, sync
//! `StreamOwned`) and verifies nothing but the pin the user gave:
//! the agent's self-signed certificate must hash to exactly
//! `SHA256:<hex>` (decision 0039). With a token the requests carry
//! `Authorization: Bearer`; a 401 reads as "pair first".
//! [`pair_with`] trades a pairing code for a token over that same
//! pinned TLS, and the saved trust lives per host under the state
//! dir so a later connect re-pins without re-pairing.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::Digest;

use crate::collector::{CollectError, Collector};
use crate::control::Plan;
use crate::model::Sample;

/// The protocol version this client speaks; agents and hubs answer in
/// the same envelope (decision 0035).
pub const PROTOCOL_VERSION: u32 = 1;

/// The protocol paths the client fetches.
pub const SNAPSHOT_PATH: &str = "/v1/snapshot";
/// A hub's list of the machines it watches.
pub const HOSTS_PATH: &str = "/v1/hosts";
/// The recent-samples route; `?seconds=N` bounds the window.
pub const HISTORY_PATH: &str = "/v1/history";

/// The control route a remote plan is POSTed to.
const CONTROL_PATH: &str = "/v1/control";

/// A collector that samples a remote agent or hub instead of the local
/// host. One connection per fetch (HTTP/1.1 with `Connection: close`):
/// the TUI's cadence is seconds, so the handshake cost is noise, and a
/// dropped connection heals at the next tick instead of wedging.
#[derive(Debug)]
pub struct RemoteCollector {
    /// The `host:port` to connect to.
    target: String,
    /// The whole budget for one fetch: connect, handshake, request and
    /// response together.
    timeout: Duration,
    /// The pinned TLS configuration; `None` speaks plain HTTP.
    tls: Option<Arc<rustls::ClientConfig>>,
    /// The bearer token from pairing, if any.
    token: Option<String>,
    /// Through a hub: the machine to read (`?host=`); `None` reads the
    /// agent itself, or a hub's first machine.
    machine: Option<String>,
    /// Ask for thread rows (`?threads=1`); agents leave them out
    /// otherwise (decision 0079).
    threads: bool,
}

/// An error status over TLS, named for what it means. A refused token
/// is a pairing problem and a busy agent asks for a retry, not a broken
/// agent; any other error status is never read as an envelope.
fn answer_status(status: u16) -> Result<(), CollectError> {
    let what = match status {
        401 => "a paired token (401): pair with --code",
        429 => "a free history reader (429): try again shortly",
        503 => "a first sample yet (503): try again shortly",
        400.. => "a successful response",
        _ => return Ok(()),
    };
    Err(CollectError::Unavailable {
        origin: "agent",
        what,
    })
}

impl RemoteCollector {
    /// Point the collector at `host:port` with a five-second timeout,
    /// plain HTTP.
    pub fn new(target: String) -> Self {
        Self {
            target,
            timeout: Duration::from_secs(5),
            tls: None,
            token: None,
            machine: None,
            threads: false,
        }
    }

    /// Point the collector at `host:port` over TLS, trusting only the
    /// pin: the leaf certificate must hash to it. `pin` is what the
    /// agent printed, `SHA256:<hex>`.
    pub fn tls(target: String, pin: &str, token: Option<String>) -> Result<Self, CollectError> {
        Ok(Self {
            tls: Some(tls_config_for(pin).map_err(|_| CollectError::Unavailable {
                origin: "pin",
                what: "a fingerprint the agent would print: SHA256:<64 hex>",
            })?),
            target,
            timeout: Duration::from_secs(5),
            token,
            machine: None,
            threads: false,
        })
    }

    /// Read one machine through a hub: snapshots and history carry
    /// `?host=<name>`.
    pub fn through_hub(mut self, machine: &str) -> Self {
        self.machine = Some(machine.to_string());
        self
    }

    /// `path` with the hub's machine selector, when one is set.
    fn with_machine(&self, path: &str) -> String {
        match &self.machine {
            None => path.to_string(),
            Some(machine) => {
                let separator = if path.contains('?') { '&' } else { '?' };
                format!("{path}{separator}host={}", query_escape(machine))
            }
        }
    }
}

/// Percent-encodes everything outside RFC 3986's unreserved set.
fn query_escape(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// One machine a hub watches, as `GET /v1/hosts` lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct HubHost {
    pub name: String,
    /// The hub's word for it: `live`, `unreachable` or `pending`.
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// A client configuration whose only trust is the pin: the verifier
/// hashes the leaf certificate and compares. Signature checks still
/// run against the provider's algorithms, so a broken handshake is
/// not mistaken for a mismatched pin.
#[derive(Debug)]
struct PinVerifier {
    pin: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let hash = sha2::Sha256::digest(end_entity.as_ref());
        if hash.as_slice() == self.pin {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the agent's certificate does not match the pin".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Parse `SHA256:<64 hex>` into the 32 pin bytes.
pub fn parse_pin(pin: &str) -> Option<[u8; 32]> {
    let hex = pin.strip_prefix("SHA256:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Build the pinned client configuration for `pin`.
fn tls_config_for(pin: &str) -> Result<Arc<rustls::ClientConfig>, ()> {
    let pin = parse_pin(pin).ok_or(())?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("the TLS 1.3 version is supported")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier { pin, provider }))
        .with_no_client_auth();
    config.alpn_protocols = Vec::new();
    Ok(Arc::new(config))
}

/// The `ServerName` to open a TLS session with: the host part of
/// `host:port` (brackets of an IPv6 literal stripped). The pin
/// verifier ignores it; rustls still wants a parseable name.
fn server_name_of(target: &str) -> Option<rustls::pki_types::ServerName<'static>> {
    let host = target
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(target);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    rustls::pki_types::ServerName::try_from(host.to_string()).ok()
}

/// One HTTP/1.1 POST of `body` against `host:port` over pinned TLS,
/// returning the status and body text.
fn https_post(
    target: &str,
    path: &str,
    body: &str,
    config: &Arc<rustls::ClientConfig>,
    token: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String), CollectError> {
    let name = server_name_of(target).ok_or(CollectError::Unavailable {
        origin: "target",
        what: "a host a TLS session can name",
    })?;
    let mut stream = rustls::StreamOwned::new(
        rustls::ClientConnection::new(config.clone(), name).map_err(tls_error)?,
        Deadlined::connect(target, timeout)?,
    );
    exchange(&mut stream, "POST", target, path, Some(body), token)
}

/// The TLS handshake or session layer failed before HTTP.
fn tls_error(error: rustls::Error) -> CollectError {
    CollectError::Unavailable {
        origin: "tls",
        what: match error {
            rustls::Error::General(message) if message.contains("pin") => {
                "a certificate matching the pin"
            }
            _ => "a completed TLS handshake",
        },
    }
}

impl RemoteCollector {
    /// `GET path` on the agent or hub, over pinned TLS when configured,
    /// and the envelope opened after its protocol check.
    fn fetch_envelope(&self, path: &str) -> Result<serde_json::Value, CollectError> {
        let body = match (&self.tls, &self.token) {
            (Some(config), token) => {
                let (status, text) =
                    https_get(&self.target, path, config, token.as_deref(), self.timeout)?;
                answer_status(status)?;
                text
            }
            (None, _) => http_get(&self.target, path, self.timeout)?,
        };
        // Clients check the protocol version before the payload
        // (decision 0035): a newer agent's envelope is a mismatch, not
        // a misread sample.
        let envelope: serde_json::Value =
            serde_json::from_str(&body).map_err(|_| CollectError::Unavailable {
                origin: "agent",
                what: "an understandable envelope",
            })?;
        let protocol = envelope.get("protocol").and_then(serde_json::Value::as_u64);
        if protocol != Some(PROTOCOL_VERSION as u64) {
            return Err(CollectError::Unavailable {
                origin: "agent",
                what: "protocol version 1",
            });
        }
        Ok(envelope)
    }

    /// `GET /v1/history?seconds=N`: the agent's samples from the last
    /// `seconds`, oldest first. The agent's ring drops process lists,
    /// so these samples carry none.
    pub fn history(&self, seconds: u64) -> Result<Vec<Sample>, CollectError> {
        let mut envelope =
            self.fetch_envelope(&self.with_machine(&format!("{HISTORY_PATH}?seconds={seconds}")))?;
        serde_json::from_value(envelope["samples"].take()).map_err(|_| CollectError::Unavailable {
            origin: "agent",
            what: "an understandable history",
        })
    }
}

impl RemoteCollector {
    /// `GET /v1/hosts` on a hub: the machines it watches.
    pub fn hub_hosts(&self) -> Result<Vec<HubHost>, CollectError> {
        let mut envelope = self.fetch_envelope(HOSTS_PATH)?;
        serde_json::from_value(envelope["hosts"].take()).map_err(|_| CollectError::Unavailable {
            origin: "hub",
            what: "an understandable host list",
        })
    }

    /// `GET /v1/control`: the agent's own signal catalog, as
    /// `(name, number)` pairs. Signals are sent by these numbers, never
    /// the client's: macOS and Linux number STOP, TSTP and CONT
    /// differently.
    pub fn signal_catalog(&self) -> Result<Vec<(String, i32)>, CollectError> {
        #[derive(serde::Deserialize)]
        struct Entry {
            name: String,
            number: i32,
        }
        let mut envelope = self.fetch_envelope(CONTROL_PATH)?;
        let entries: Vec<Entry> =
            serde_json::from_value(envelope["signals"].take()).map_err(|_| {
                CollectError::Unavailable {
                    origin: "agent",
                    what: "an understandable signal catalog",
                }
            })?;
        Ok(entries.into_iter().map(|e| (e.name, e.number)).collect())
    }
}

impl Collector for RemoteCollector {
    fn sample(&mut self) -> Result<Sample, CollectError> {
        let path = if self.threads {
            format!("{SNAPSHOT_PATH}?threads=1")
        } else {
            SNAPSHOT_PATH.to_string()
        };
        let mut envelope = self.fetch_envelope(&self.with_machine(&path))?;
        serde_json::from_value(envelope["sample"].take()).map_err(|_| CollectError::Unavailable {
            origin: "agent",
            what: "an understandable sample",
        })
    }

    fn want_threads(&mut self, wanted: bool) {
        self.threads = wanted;
    }

    /// The pids are the remote machine's.
    fn is_local(&self) -> bool {
        false
    }

    /// Forward the plan to the agent. Control needs the authenticated
    /// channel: a plaintext connect refuses, and the agent answers
    /// per-pid results that become the same `Vec` the local path
    /// produces, so the status line reads identically either way.
    fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
        let refuse = |message: String| {
            plan.pids
                .iter()
                .map(|pid| (*pid, Err(message.clone())))
                .collect()
        };
        let Some(config) = self.tls.clone() else {
            return refuse(
                "control needs --tls: the action would cross an unauthenticated channel"
                    .to_string(),
            );
        };
        let Some(token) = self.token.clone() else {
            return refuse("a paired token (401): pair with --code".to_string());
        };
        let body = match serde_json::to_string(plan) {
            Ok(body) => body,
            Err(error) => return refuse(format!("serializing the plan failed: {error}")),
        };
        let (status, text) = match https_post(
            &self.target,
            CONTROL_PATH,
            &body,
            &config,
            Some(&token),
            self.timeout,
        ) {
            Ok(answer) => answer,
            Err(error) => return refuse(error.to_string()),
        };
        match status {
            200 => parse_control_reply(&text, &plan.pids),
            401 => refuse("a paired token (401): pair with --code".to_string()),
            403 => refuse(if text.trim().is_empty() {
                "the agent refuses control for this token".to_string()
            } else {
                format!("the agent refuses: {}", text.trim())
            }),
            _ => refuse(format!(
                "the agent answered {status} to the control request"
            )),
        }
    }
}

/// The agent's per-pid answer to a control plan.
#[derive(Debug, serde::Deserialize)]
struct ControlOutcome {
    pid: u32,
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct ControlReply {
    results: Vec<ControlOutcome>,
}

/// Map the agent's reply onto the plan's pids: every pid the agent did
/// not answer for reads as a failure, so the counts always add up.
pub fn parse_control_reply(text: &str, pids: &[u32]) -> Vec<(u32, Result<(), String>)> {
    let reply: ControlReply = serde_json::from_str(text).unwrap_or(ControlReply {
        results: Vec::new(),
    });
    let answered: std::collections::HashMap<u32, Result<(), String>> = reply
        .results
        .into_iter()
        .map(|outcome| {
            let result = if outcome.ok {
                Ok(())
            } else {
                Err(outcome.error.unwrap_or_else(|| "refused".to_string()))
            };
            (outcome.pid, result)
        })
        .collect();
    pids.iter()
        .map(|pid| {
            (
                *pid,
                answered
                    .get(pid)
                    .cloned()
                    .unwrap_or_else(|| Err("the agent did not answer for this pid".to_string())),
            )
        })
        .collect()
}

/// One HTTP/1.1 GET against `host:port` over pinned TLS, returning the
/// status and body.
fn https_get(
    target: &str,
    path: &str,
    config: &Arc<rustls::ClientConfig>,
    token: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String), CollectError> {
    let name = server_name_of(target).ok_or(CollectError::Unavailable {
        origin: "target",
        what: "a host a TLS session can name",
    })?;
    let mut stream = rustls::StreamOwned::new(
        rustls::ClientConnection::new(config.clone(), name).map_err(tls_error)?,
        Deadlined::connect(target, timeout)?,
    );
    exchange(&mut stream, "GET", target, path, None, token)
}

/// Trade a pairing code for a token: `POST /v1/pair` over pinned TLS.
/// The error text is what `ztop connect` prints.
pub fn pair_with(target: &str, pin: &str, code: &str) -> Result<String, String> {
    let config = tls_config_for(pin).map_err(|()| {
        "the pin must look like what the agent prints: SHA256:<64 hex>".to_string()
    })?;
    let body = serde_json::json!({ "code": code }).to_string();
    let (status, text) = https_post(target, "/v1/pair", &body, &config, None, PAIR_TIMEOUT)
        .map_err(|error| error.to_string())?;
    if status == 403 {
        return Err("the pairing code does not match, is used up or expired".to_string());
    }
    if status != 200 {
        return Err(format!("the agent answered {status} to the pairing"));
    }
    let answer: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| "the agent answered no understandable token".to_string())?;
    answer["token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "the agent answered no understandable token".to_string())
}

/// The pairing round trip gets its own, shorter timeout: a code lives
/// five minutes, so an unreachable agent should fail fast, not hang
/// the terminal for five seconds.
const PAIR_TIMEOUT: Duration = Duration::from_secs(3);

/// The saved trust for one remote host:
/// `state_dir()/hosts/<sanitized host>.json`, mode 0600.
///
/// The host is sanitized for the file name (anything outside ASCII
/// letters, digits and `.`, `_`, `-` becomes `_`) but kept verbatim in
/// the record; a record whose `host` does not match is ignored, so a
/// name collision cannot hand out one host's token to another.
pub fn save_host_token(dir: &Path, host: &str, pin: &str, token: &str) -> std::io::Result<()> {
    let file = host_file(dir, host);
    if let Some(parent) = file.parent() {
        crate::paths::create_private_dir(parent)?;
    }
    let record = serde_json::json!({ "host": host, "pin": pin, "token": token });
    // A fresh 0600 file renamed over the old one: writing in place kept
    // the mode of a file that already existed, however wide (audit
    // F-21), and a crash mid-write left half a record.
    // Named by process and by call, so two saves at once, from one
    // process or two, never share a temporary file.
    static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = file.with_extension(format!("tmp-{}-{call}", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    let written = (|| {
        use std::os::unix::fs::OpenOptionsExt;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        serde_json::to_writer_pretty(&mut out, &record)?;
        out.sync_all()?;
        std::fs::rename(&temporary, &file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// The saved `(pin, token)` for `host`, or `None` when the host was
/// never paired (or its record belongs to another host).
pub fn load_host_token(dir: &Path, host: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(host_file(dir, host)).ok()?;
    let record: serde_json::Value = serde_json::from_str(&text).ok()?;
    if record["host"].as_str()? != host {
        return None;
    }
    Some((
        record["pin"].as_str()?.to_string(),
        record["token"].as_str()?.to_string(),
    ))
}

/// Where `host`'s saved trust lives under `dir`.
fn host_file(dir: &Path, host: &str) -> PathBuf {
    let safe: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join("hosts").join(format!("{safe}.json"))
}

/// The largest response the client reads, headers included. The biggest
/// real answer is a history, which a server keeps within
/// [`MAX_HISTORY_BYTES`]; anything larger is a broken or hostile server,
/// and reading on would only grow memory without bound.
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// The most a `/v1/history` answer holds. An hour of a host with many
/// cores would be hundreds of megabytes, so an agent or hub leaves out
/// samples, evenly over the window, until the rest fit (decision 0088).
pub const MAX_HISTORY_BYTES: usize = 24 * 1024 * 1024;
const _: () = assert!(MAX_HISTORY_BYTES < MAX_RESPONSE_BYTES);

/// A socket with one overall deadline. Each read and write gets only the
/// time left until the deadline, so a server that drips one byte per
/// timeout cannot keep a fetch alive forever; the per-operation timeouts
/// alone would reset on every byte.
#[derive(Debug)]
struct Deadlined {
    tcp: TcpStream,
    deadline: Instant,
}

impl Deadlined {
    /// Connect to `target` within `timeout`, trying each address it
    /// resolves to with the time that is left. The same deadline then
    /// bounds the rest of the exchange.
    fn connect(target: &str, timeout: Duration) -> Result<Self, CollectError> {
        let deadline = Instant::now() + timeout;
        let mut last = None;
        let addresses = resolve_within(target, deadline, |target| {
            target.to_socket_addrs().map(Iterator::collect)
        })
        .map_err(CollectError::Io)?;
        for addr in addresses {
            let left = time_left(deadline).map_err(CollectError::Io)?;
            match TcpStream::connect_timeout(&addr, left) {
                Ok(tcp) => return Ok(Self { tcp, deadline }),
                Err(error) => last = Some(error),
            }
        }
        Err(CollectError::Io(last.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "the target resolves to no address",
            )
        })))
    }

    /// Wrap an already connected socket (tests use it).
    #[cfg(test)]
    fn wrap(tcp: TcpStream, timeout: Duration) -> Self {
        Self {
            tcp,
            deadline: Instant::now() + timeout,
        }
    }
}

/// `target`'s addresses, resolved before `deadline`. A literal address
/// needs no lookup; a name is looked up on a helper thread, because the
/// system resolver has no timeout of its own and could hold a fetch far
/// past its deadline (audit F-21). A lookup that outlives the deadline
/// is left to finish on its own.
fn resolve_within(
    target: &str,
    deadline: Instant,
    resolve: fn(&str) -> std::io::Result<Vec<std::net::SocketAddr>>,
) -> std::io::Result<Vec<std::net::SocketAddr>> {
    if let Ok(address) = target.parse::<std::net::SocketAddr>() {
        return Ok(vec![address]);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let name = target.to_string();
    std::thread::Builder::new()
        .name("ztop-resolve".to_string())
        .spawn(move || {
            let _ = sender.send(resolve(&name));
        })?;
    match receiver.recv_timeout(time_left(deadline)?) {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "looking up the target's address took longer than the timeout",
        )),
    }
}

/// The time left until `deadline`, or a timeout error once it passed.
fn time_left(deadline: Instant) -> std::io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the agent took longer than the timeout",
        ))
    } else {
        Ok(left)
    }
}

impl Read for Deadlined {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.tcp.set_read_timeout(Some(time_left(self.deadline)?))?;
        self.tcp.read(buf)
    }
}

impl Write for Deadlined {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tcp
            .set_write_timeout(Some(time_left(self.deadline)?))?;
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// One HTTP/1.1 GET against `host:port`, returning the body text.
///
/// Handles the two response shapes a small server produces: the body
/// delimited by `Content-Length`, and (for a server that streams)
/// `chunked`. Anything else — no body, a redirect, a compressed body —
/// is an error, never a guess.
fn http_get(target: &str, path: &str, timeout: Duration) -> Result<String, CollectError> {
    let mut stream = Deadlined::connect(target, timeout)?;
    let (status, text) = exchange(&mut stream, "GET", target, path, None, None)?;
    answer_status(status)?;
    Ok(text)
}

/// Write one request, read the whole response (at most
/// [`MAX_RESPONSE_BYTES`]), and return the status with the body. Works
/// for any stream that reads and writes bytes: a plain socket or a TLS
/// session over one. The deadline belongs to the socket underneath.
fn exchange<S: Read + Write>(
    stream: &mut S,
    method: &str,
    target: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> Result<(u16, String), CollectError> {
    let authorization = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let payload = body.unwrap_or_default();
    let content = body
        .map(|body| {
            format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            )
        })
        .unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {target}\r\nAccept: application/json\r\n\
         {authorization}{content}Connection: close\r\n\r\n{payload}"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(CollectError::Io)?;
    // A TLS session buffers writes and only sends on flush; a plain
    // socket flushes immediately, so this is a no-op there.
    stream.flush().map_err(CollectError::Io)?;
    let mut raw = Vec::new();
    Read::take(&mut *stream, MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(CollectError::Io)?;
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err(CollectError::Unavailable {
            origin: "agent",
            what: "a response of a sane size",
        });
    }
    parse_response(&raw)
}

/// Split one complete HTTP/1.1 response into its status and body text.
///
/// Works on bytes throughout: every length the server announces counts
/// bytes, so the body is cut as bytes and only then checked as UTF-8. A
/// malformed response of any shape is an error, never a panic (the
/// `parse_response` fuzz target holds it to that).
pub fn parse_response(raw: &[u8]) -> Result<(u16, String), CollectError> {
    let split = find(raw, b"\r\n\r\n").ok_or(CollectError::Unavailable {
        origin: "agent",
        what: "a complete HTTP response",
    })?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| CollectError::Unavailable {
        origin: "agent",
        what: "text HTTP headers",
    })?;
    let rest = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(CollectError::Unavailable {
            origin: "agent",
            what: "an HTTP status line",
        })?;
    let chunked = head
        .lines()
        .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"));
    let body = if chunked {
        dechunk(rest)?
    } else {
        let length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        });
        match length {
            // Exactly the announced bytes: the connection may have shut
            // down cleanly, so a short read is an error, not EOF.
            Some(length) => rest
                .get(..length)
                .ok_or(CollectError::Unavailable {
                    origin: "agent",
                    what: "a complete response body",
                })?
                .to_vec(),
            // No Content-Length: with `Connection: close` the body is
            // everything up to the end of the stream.
            None => rest.to_vec(),
        }
    };
    let body = String::from_utf8(body).map_err(|_| CollectError::Unavailable {
        origin: "agent",
        what: "a text response body",
    })?;
    Ok((status, body))
}

/// The first position of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Undo `Transfer-Encoding: chunked`: a run of `size`-hex lines, each
/// followed by that many bytes, until a zero-size chunk.
fn dechunk(body: &[u8]) -> Result<Vec<u8>, CollectError> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = find(rest, b"\r\n").ok_or(CollectError::Unavailable {
            origin: "agent",
            what: "a complete chunked response",
        })?;
        let size_line =
            std::str::from_utf8(&rest[..line_end]).map_err(|_| CollectError::Unavailable {
                origin: "agent",
                what: "a valid chunk size",
            })?;
        let size =
            usize::from_str_radix(size_line.split(';').next().unwrap_or_default().trim(), 16)
                .map_err(|_| CollectError::Unavailable {
                    origin: "agent",
                    what: "a valid chunk size",
                })?;
        let after = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let chunk = after.get(..size).ok_or(CollectError::Unavailable {
            origin: "agent",
            what: "a complete chunked response",
        })?;
        out.extend_from_slice(chunk);
        rest = &after[size..];
        rest = rest.strip_prefix(b"\r\n").unwrap_or(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESPONSE: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 15\r\n\r\n{\"protocol\": 1}\r\n";

    #[test]
    fn the_hub_selector_is_appended_and_escaped() {
        let plain = RemoteCollector::new("127.0.0.1:7101".into());
        assert_eq!(plain.with_machine(SNAPSHOT_PATH), "/v1/snapshot");
        let through = plain.through_hub("host b/1");
        assert_eq!(
            through.with_machine(SNAPSHOT_PATH),
            "/v1/snapshot?host=host%20b%2F1"
        );
        assert_eq!(
            through.with_machine("/v1/history?seconds=60"),
            "/v1/history?seconds=60&host=host%20b%2F1"
        );
    }

    #[test]
    fn a_pin_parses_when_well_formed_and_fails_otherwise() {
        let hex: String = "ab".repeat(32);
        assert_eq!(parse_pin(&format!("SHA256:{hex}")), Some([0xab; 32]));
        // Wrong prefix, wrong length, non-hex digits: all refused.
        assert_eq!(parse_pin(&format!("sha256:{hex}")), None);
        assert_eq!(parse_pin(&format!("SHA256:{hex}a")), None);
        assert_eq!(parse_pin("SHA256:zz"), None);
        assert_eq!(parse_pin("7100"), None);
    }

    #[test]
    fn saved_host_trust_round_trips_and_rejects_a_foreign_host() {
        let dir = std::env::temp_dir().join(format!("ztop-hosts-{}", std::process::id()));
        save_host_token(&dir, "host-a:7100", "SHA256:00", "tok-a").expect("saves");
        assert_eq!(
            load_host_token(&dir, "host-a:7100"),
            Some(("SHA256:00".to_string(), "tok-a".to_string()))
        );
        // `h:o` and `h_o` sanitize to the same file name; the record
        // keeps the real host, so the other spelling gets nothing.
        save_host_token(&dir, "h:o", "SHA256:01", "tok-b").expect("saves");
        assert_eq!(load_host_token(&dir, "h_o"), None);
        assert_eq!(
            load_host_token(&dir, "h:o"),
            Some(("SHA256:01".to_string(), "tok-b".to_string()))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression (audit F-21): a token file that already existed with
    /// a mode others could read kept that mode when a token was saved
    /// into it.
    #[test]
    fn a_saved_token_file_is_private_even_when_it_was_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ztop-hosts-mode-{}", std::process::id()));
        save_host_token(&dir, "host-a:7100", "SHA256:00", "tok-a").expect("saves");
        let file = host_file(&dir, "host-a:7100");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("widen");
        save_host_token(&dir, "host-a:7100", "SHA256:00", "tok-b").expect("saves");
        let mode = std::fs::metadata(&file).expect("file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            load_host_token(&dir, "host-a:7100").map(|(_, token)| token),
            Some("tok-b".to_string())
        );
        let leftovers = std::fs::read_dir(&dir)
            .expect("dir")
            .filter(|entry| {
                entry
                    .as_ref()
                    .is_ok_and(|entry| entry.file_name().to_string_lossy().contains("tmp-"))
            })
            .count();
        assert_eq!(leftovers, 0, "no temporary file is left behind");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Saves for one host at the same time each finish: they no longer
    /// share one temporary file per process.
    #[test]
    fn concurrent_saves_for_one_host_all_succeed() {
        let dir = std::env::temp_dir().join(format!("ztop-hosts-race-{}", std::process::id()));
        let saves: Vec<_> = (0..8)
            .map(|n| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    save_host_token(&dir, "host-a:7100", "SHA256:00", &format!("tok-{n}"))
                })
            })
            .collect();
        for save in saves {
            save.join().expect("thread").expect("every save succeeds");
        }
        assert!(load_host_token(&dir, "host-a:7100").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression (audit F-21): the address lookup ran before the
    /// connect deadline started, so a slow resolver held a fetch past
    /// its timeout.
    #[test]
    fn a_slow_lookup_ends_at_the_deadline() {
        fn slow(_: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
            std::thread::sleep(Duration::from_secs(3));
            Ok(Vec::new())
        }
        let started = Instant::now();
        let error = resolve_within(
            "slow.invalid:7100",
            Instant::now() + Duration::from_millis(100),
            slow,
        )
        .expect_err("the lookup outlives the deadline");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        // A literal address needs no lookup at all.
        assert_eq!(
            resolve_within(
                "127.0.0.1:7100",
                Instant::now() + Duration::from_millis(1),
                slow
            )
            .expect("literal"),
            vec!["127.0.0.1:7100".parse().expect("address")]
        );
    }

    #[test]
    fn a_content_length_response_yields_exactly_the_body() {
        let (status, body) = parse_response(RESPONSE.as_bytes()).expect("parses");
        assert_eq!(status, 200);
        assert_eq!(body, "{\"protocol\": 1}");
    }

    #[test]
    fn a_chunked_response_is_reassembled() {
        let chunked = b"4\r\n{\"pr\r\n4\r\notoc\r\n4\r\nol\"}\r\n0\r\n\r\n";
        assert_eq!(dechunk(chunked).expect("dechunk"), b"{\"protocol\"}");
    }

    #[test]
    fn a_truncated_chunk_is_an_error() {
        assert!(dechunk(b"5\r\nshort\r\n").is_err());
    }

    /// Regression (audit M1): chunk sizes and Content-Length count
    /// bytes, and slicing a `&str` at a byte count that lands inside a
    /// character panicked ("end byte index 1 is not a char boundary").
    #[test]
    fn lengths_that_split_a_character_are_errors_not_panics() {
        // A one-byte chunk holding the first byte of a two-byte "é".
        let chunk = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\né\r\n0\r\n\r\n";
        assert!(parse_response(chunk.as_bytes()).is_err());
        // The same with Content-Length.
        let length = "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\né";
        assert!(parse_response(length.as_bytes()).is_err());
        // Whole characters still come through, in chunks that split
        // them across the chunk boundary.
        let split = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n\u{c3}";
        let mut raw = split.as_bytes().to_vec();
        raw.truncate(raw.len() - 2); // drop the re-encoded U+00C3
        raw.extend_from_slice(&[0xc3, b'\r', b'\n', b'1', b'\r', b'\n', 0xa9]);
        raw.extend_from_slice(b"\r\n0\r\n\r\n");
        assert_eq!(parse_response(&raw).expect("parses").1, "é");
    }

    /// A stream that answers forever and swallows every write.
    struct Endless;

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            buf.fill(b'a');
            Ok(buf.len())
        }
    }

    impl Write for Endless {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Regression (audit M1): the response was read with an unbounded
    /// `read_to_end`, so a server that never stops sending grew the
    /// client's memory until it died.
    #[test]
    fn a_response_past_the_cap_is_refused() {
        let error = exchange(&mut Endless, "GET", "host-a:7100", "/", None, None)
            .expect_err("an endless response cannot succeed");
        assert!(error.to_string().contains("sane size"), "{error}");
    }

    /// Regression (audit M1): timeouts were per read, so a server that
    /// sent one byte just inside each timeout kept the fetch open
    /// forever. The deadline now covers the whole exchange.
    #[test]
    fn every_tls_error_status_is_an_error_and_says_what_it_is() {
        let what = |status| match answer_status(status) {
            Err(CollectError::Unavailable { what, .. }) => Some(what),
            _ => None,
        };
        assert_eq!(what(200), None);
        assert!(what(401).expect("401").contains("pair"));
        assert!(what(429).expect("429").contains("try again"));
        assert!(what(503).expect("503").contains("first sample"));
        for status in [400, 404, 500] {
            assert_eq!(what(status), Some("a successful response"), "{status}");
        }
    }

    #[test]
    fn a_dripping_server_hits_the_overall_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("accepts");
            let mut request = [0u8; 1024];
            let _ = peer.read(&mut request);
            for _ in 0..100 {
                if peer.write_all(b"H").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let tcp = TcpStream::connect(addr).expect("connects");
        let mut stream = Deadlined::wrap(tcp, Duration::from_millis(400));
        let started = Instant::now();
        let result = exchange(&mut stream, "GET", "host-a", "/", None, None);
        assert!(result.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the drip outlived the deadline: {:?}",
            started.elapsed()
        );
        drop(stream);
        server.join().expect("server");
    }

    #[test]
    fn a_closed_port_fails_within_the_timeout() {
        // Bind, learn the port, close it: nothing listens there now.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("binds")
            .local_addr()
            .expect("addr");
        let started = Instant::now();
        assert!(Deadlined::connect(&addr.to_string(), Duration::from_secs(1)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn control_replies_map_back_onto_the_plan() {
        let pids = [10, 20, 30];
        let reply =
            r#"{"results":[{"pid":10,"ok":true},{"pid":20,"ok":false,"error":"no such process"}]}"#;
        let results = parse_control_reply(reply, &pids);
        assert_eq!(results[0], (10, Ok(())));
        assert_eq!(results[1], (20, Err("no such process".to_string())));
        assert_eq!(
            results[2].1.as_ref().err().map(String::as_str),
            Some("the agent did not answer for this pid")
        );
        // A garbage body leaves every pid unanswered, never ok.
        let results = parse_control_reply("not json", &pids);
        assert!(results.iter().all(|(_, result)| result.is_err()));
    }
}
