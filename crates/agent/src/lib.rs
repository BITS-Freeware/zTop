// SPDX-License-Identifier: MIT OR Apache-2.0
//! The zTop agent: serves one host's samples over the versioned protocol.
//!
//! A background thread samples the host on a fixed interval and pushes
//! each sample into a bounded ring; HTTP handlers under `/v1` read the
//! ring: `/v1/snapshot` for the latest sample, `/v1/processes` for its
//! process list and `/v1/history` for recent samples. The live
//! WebSocket stream carries the same samples as they arrive. Pairing
//! and tokens live in [`auth`]; they are enforced wherever the agent
//! is not deliberately serving the loopback interface in plain mode.
//! TLS is in [`tls`], and control actions need both the agent's leave
//! and a token granted that right (decision 0003). `/metrics` answers a
//! Prometheus scraper (decision 0091).

pub mod auth;
mod history;
pub mod notice;
pub mod pair_socket;
pub mod tls;
// The accept loop the agent and the hub serve through (decision 0064).
pub mod serving;
pub mod startup;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use ztop_core::model::{Process, Sample};
use ztop_core::prometheus::{self, Host};

pub use history::spacing_ms;
use history::{Answer, History, Window};

/// The protocol version served under `/v1`. Grows when a change breaks
/// older clients; the client checks it before trusting any payload.
/// Defined beside the client so both halves share one number.
pub use ztop_core::client::PROTOCOL_VERSION;

/// How often the agent samples the host.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(1);

/// Full-resolution history: one hour at the default one-second
/// interval. The ring drops the oldest sample past this bound; the
/// downsampled long tier arrives with the hub's persistence work.
const FULL_RESOLUTION: usize = 3600;

/// The longest history window one request may ask for, and the window
/// a request without `seconds` gets: an hour, the whole ring at the
/// default interval and the most the app reads. The hub uses the same
/// bound.
pub const MAX_HISTORY_SECONDS: u64 = 3600;

/// How many history answers may be built or sent at once.
const HISTORY_READERS: usize = 2;

/// How long one WebSocket message may take to send. The connection's
/// write deadline already ends a peer that stops reading; this bounds
/// the stream's own send as well (audit F-01).
const SEND_DEADLINE: Duration = Duration::from_secs(30);

/// How long a request for thread rows keeps the sampler reading them.
/// Thread rows are most of a busy host's sampling cost and almost no
/// client shows them, so they are read only while someone asks.
const THREADS_WANTED_FOR: Duration = Duration::from_secs(30);

/// How long after the last read of the process list the sampler keeps
/// reading every process each tick. Past it, nobody is watching the
/// process table, and the list is refreshed every
/// [`IDLE_PROCESS_INTERVAL`] instead; the host-wide metrics the
/// history keeps are still sampled every tick, all but the sensors.
const PROCESSES_WANTED_FOR: Duration = Duration::from_secs(15);

/// How often the process list is refreshed while nobody reads it.
const IDLE_PROCESS_INTERVAL: Duration = Duration::from_secs(5);

/// The shared state behind every handler: the sample ring, the
/// fan-out channel the live stream reads, and the auth.
pub struct AgentState {
    /// The ring keeps samples without their process lists: a full
    /// process table per second for an hour would cost hundreds of
    /// megabytes, and every reader of the history draws charts from
    /// the host-wide metrics. What it keeps is packed, because even
    /// those cost more than the agent's memory budget as they are
    /// (decision 0085). The latest sample stays whole in `latest` for
    /// `/v1/sample` and `/v1/processes`.
    history: Mutex<History>,
    /// The latest sample, shared with every answer being written and
    /// every stream: on a busy host it is most of a megabyte.
    latest: Mutex<Option<Arc<Sample>>>,
    sender: tokio::sync::broadcast::Sender<Arc<Sample>>,
    /// Pairing and tokens; `Mutex` because pair and revoke mutate.
    pub auth: Mutex<auth::Auth>,
    /// Whether `/v1` routes (except pairing) demand a bearer token.
    /// Off for plain loopback serving, on wherever TLS is on.
    pub enforce_auth: bool,
    /// Whether paired tokens may act on this machine (signals, renice,
    /// and the Linux-only tweaks). Off by default: watching is safe,
    /// acting is a decision (decision 0042).
    pub allow_control: bool,
    /// The sampler's most recent failure, while it keeps failing: a
    /// host where every sample fails answers 503 forever, and this is
    /// the reason, logged once per change instead of never.
    sample_error: Mutex<Option<String>>,
    /// History answers being built or sent right now. Each one clones
    /// and serializes up to an hour of samples, so only a few run at
    /// once; the rest are told to retry (decision 0069). A permit is
    /// held until the answer's body has been handed to the connection,
    /// so a client that does not read cannot pile up more of them
    /// (decision 0079).
    history_readers: Arc<tokio::sync::Semaphore>,
    /// When a client last asked for thread rows (unix ms, 0 = never).
    threads_wanted_ms: AtomicU64,
    /// When a client last read the process list (unix ms, 0 = never).
    processes_wanted_ms: AtomicU64,
}

impl Default for AgentState {
    fn default() -> Self {
        // A small queue is enough: a live client consumes each sample
        // as it arrives, and a client that falls behind is dropped
        // (decision 0036) rather than buffered unboundedly.
        let (sender, _) = tokio::sync::broadcast::channel(16);
        Self {
            history: Mutex::new(History::new(FULL_RESOLUTION)),
            latest: Mutex::new(None),
            sender,
            auth: Mutex::new(auth::Auth::in_memory()),
            enforce_auth: false,
            allow_control: false,
            sample_error: Mutex::new(None),
            history_readers: Arc::new(tokio::sync::Semaphore::new(HISTORY_READERS)),
            threads_wanted_ms: AtomicU64::new(0),
            processes_wanted_ms: AtomicU64::new(0),
        }
    }
}

impl AgentState {
    /// Push one sample, dropping the oldest past the ring's bound.
    pub fn push(&self, sample: impl Into<Arc<Sample>>) {
        let sample = sample.into();
        self.history.lock().expect("history lock").push(&sample);
        *self.latest.lock().expect("latest lock") = Some(sample);
    }

    /// The latest sample, process list included, if the sampler has
    /// produced one yet.
    pub fn latest(&self) -> Option<Arc<Sample>> {
        self.latest.lock().expect("latest lock").clone()
    }

    /// Note that a client read the process list, with thread rows
    /// when `threads`: the sampler keeps reading what is being read.
    fn note_reader(&self, threads: bool) {
        let now = auth::now_ms();
        self.processes_wanted_ms.store(now, Ordering::Relaxed);
        if threads {
            self.threads_wanted_ms.store(now, Ordering::Relaxed);
        }
    }

    /// What the sampler should read on its next tick, judged at `now`
    /// (unix ms): thread rows, and the full process list every tick.
    fn wanted(&self, now_ms: u64) -> (bool, bool) {
        let recent = |at: u64, window: Duration| {
            at != 0 && now_ms.saturating_sub(at) < window.as_millis() as u64
        };
        let streaming = self.sender.receiver_count() > 0;
        (
            recent(
                self.threads_wanted_ms.load(Ordering::Relaxed),
                THREADS_WANTED_FOR,
            ),
            streaming
                || recent(
                    self.processes_wanted_ms.load(Ordering::Relaxed),
                    PROCESSES_WANTED_FOR,
                ),
        )
    }

    /// Samples taken within the last `seconds` seconds, oldest first.
    fn since(&self, seconds: u64) -> Window {
        let from = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0)
            .saturating_sub(seconds.saturating_mul(1000));
        self.history.lock().expect("history lock").since(from)
    }
}

/// The query parameters of `/v1/history`: how far back, and the most
/// samples the client has a use for.
#[derive(Debug, Default, serde::Deserialize)]
struct HistoryQuery {
    seconds: Option<u64>,
    points: Option<usize>,
}

/// The `threads` query parameter of the routes that carry a process
/// list: thread rows are left out unless a client asks for them with
/// `?threads=1` (decision 0079).
#[derive(Debug, Default, serde::Deserialize)]
pub struct ThreadsQuery {
    threads: Option<String>,
}

impl ThreadsQuery {
    /// Whether the client asked for thread rows.
    pub fn wanted(&self) -> bool {
        matches!(self.threads.as_deref(), Some("1" | "true"))
    }
}

/// `sample` as a client that did or did not ask for thread rows gets
/// it.
pub fn for_client(sample: impl Into<Arc<Sample>>, threads: bool) -> Arc<Sample> {
    let mut sample = sample.into();
    if !threads && sample.processes.iter().any(|process| process.is_thread) {
        Arc::make_mut(&mut sample)
            .processes
            .retain(|process| !process.is_thread);
    }
    sample
}

/// The versioned envelope every `/v1` payload travels in.
#[derive(Debug, Serialize)]
struct Envelope<T> {
    protocol: u32,
    #[serde(flatten)]
    body: T,
}

/// Build the agent's HTTP router over `state`.
pub fn router(state: Arc<AgentState>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/v1/pair", post(pair))
        .route("/v1/control", get(control_catalog).post(control))
        .route("/v1/tokens", get(tokens_list))
        .route("/v1/tokens/{id}", delete(tokens_revoke))
        .route("/v1/snapshot", get(snapshot))
        .route("/v1/processes", get(processes))
        .route("/v1/history", get(history))
        .route("/v1/stream", get(stream))
        .route("/metrics", get(metrics))
        .layer(middleware::from_fn_with_state(state.clone(), enforce_auth))
        .with_state(state)
}

/// The auth gate: when the agent is enforced (`enforce_auth`), every
/// `/v1` route except `/healthz` and `/v1/pair` needs a bearer token
/// the auth knows. Plain loopback serving runs unauthenticated. Either
/// way, a web page's request goes no further.
async fn enforce_auth(
    State(state): State<Arc<AgentState>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(refusal) = serving::refuse_web_page(request.headers(), state.enforce_auth) {
        return refusal;
    }
    if !state.enforce_auth {
        return next.run(request).await;
    }
    let path = request.uri().path();
    if path == "/healthz" || path == "/v1/pair" {
        return next.run(request).await;
    }
    let bearer = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let accepted = bearer
        .map(|token| state.auth.lock().expect("auth").check(token))
        .unwrap_or(false);
    if accepted {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            "pair first: POST /v1/pair with the agent's pairing code",
        )
            .into_response()
    }
}

/// The bind rules: loopback needs no TLS, anything wider does. A
/// non-loopback bind without TLS would publish unauthenticated
/// metrics to the network, and read-only-by-default beats convenient.
pub fn bind_rules(bind: std::net::IpAddr, tls: bool) -> Result<(), String> {
    let loopback = match bind {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    };
    if loopback || tls {
        Ok(())
    } else {
        Err(format!(
            "binding {bind} exposes the agent beyond this machine: pass --tls"
        ))
    }
}

/// Which of the machine's addresses the advertisement may name: only
/// those the listener accepts. An agent on `0.0.0.0` hears nothing over
/// IPv6, and a client that tried an advertised IPv6 address behind a
/// firewall that drops packets waited until it timed out.
/// `::` accepts IPv4 as well where the system maps it, so it keeps every
/// address. So does a loopback bind: the advertisement still has to
/// leave on a real interface for a browser on this machine to see it.
fn advertised_interfaces(bind: std::net::IpAddr) -> mdns_sd::IfKind {
    if bind.is_loopback() {
        mdns_sd::IfKind::All
    } else if !bind.is_unspecified() {
        mdns_sd::IfKind::Addr(bind)
    } else if bind.is_ipv4() {
        mdns_sd::IfKind::IPv4
    } else {
        mdns_sd::IfKind::All
    }
}

/// Advertise `_ztop._tcp` for this agent. The record carries the
/// protocol version, so a browser can skip incompatible services;
/// registration failures downgrade to a note, never to a crash — a
/// machine without multicast routes still serves its agents. `None`
/// means nothing is advertised.
fn advertise(bind: std::net::IpAddr, port: u16) -> Option<mdns_sd::ServiceDaemon> {
    advertise_with(bind, port, mdns_sd::ServiceDaemon::new)
}

/// [`advertise`] with the daemon's constructor passed in, so a test can
/// make it fail. Before this (audit M5) a failed first start was
/// retried with `.expect("fresh daemon")`, which usually failed the
/// same way and crashed the agent; under launchd's `KeepAlive` that was
/// a restart loop.
fn advertise_with(
    bind: std::net::IpAddr,
    port: u16,
    new_daemon: impl FnOnce() -> Result<mdns_sd::ServiceDaemon, mdns_sd::Error>,
) -> Option<mdns_sd::ServiceDaemon> {
    let name = ztop_core::host::hostname();
    let instance = format!("ztop on {name}");
    let mdns_name = if name.contains('.') {
        name
    } else {
        format!("{name}.local.")
    };
    let properties = std::collections::HashMap::from([(
        "protocol".to_string(),
        ztop_core::client::PROTOCOL_VERSION.to_string(),
    )]);
    let info = match mdns_sd::ServiceInfo::new(
        "_ztop._tcp.local.",
        &instance,
        &mdns_name,
        bind,
        port,
        properties,
    ) {
        Ok(info) => {
            let mut info = info.enable_addr_auto();
            info.set_interfaces(vec![advertised_interfaces(bind)]);
            info
        }
        Err(error) => {
            eprintln!("ztop-agent: not advertising: {error}");
            return None;
        }
    };
    let daemon = match new_daemon() {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("ztop-agent: not advertising: {error}");
            return None;
        }
    };
    if let Err(error) = daemon.register(info) {
        eprintln!("ztop-agent: not advertising: {error}");
        let _ = daemon.shutdown();
        return None;
    }
    Some(daemon)
}

/// Serve the agent protocol on `bind:port` until the process is
/// stopped, sampling the host on [`DEFAULT_INTERVAL`] in the background.
/// With `pair`, print a pairing code the person can trade for a token;
/// the token reads, and also controls with `allow_control` and manages
/// tokens with `allow_manage`. With `tls`, serve HTTPS with the agent's self-signed certificate and
/// enforce tokens (decision 0003: TLS is the trust boundary); a bind
/// wider than loopback requires it (decision 0044). With `advertise`
/// and TLS, the agent is discoverable over Bonjour as `_ztop._tcp`.
/// With `pair_on_request`, `ztop pair` run as this user asks the
/// running agent for a code (decision 0079).
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    bind: std::net::IpAddr,
    port: u16,
    pair: bool,
    tls: bool,
    allow_control: bool,
    allow_manage: bool,
    should_advertise: bool,
    pair_on_request: bool,
) -> std::io::Result<()> {
    bind_rules(bind, tls).map_err(std::io::Error::other)?;
    let mut auth = match ztop_core::paths::state_dir() {
        Some(dir) => auth::Auth::at(dir.join("tokens.json")).map_err(std::io::Error::other)?,
        None => auth::Auth::in_memory(),
    };
    if pair {
        let mut rights = vec!["read".to_string()];
        if allow_control {
            rights.push("control".to_string());
        }
        if allow_manage {
            rights.push(auth::RIGHT_MANAGE.to_string());
        }
        match auth.start_pairing(
            "pairing from the command line".into(),
            auth::now_ms(),
            rights,
        ) {
            Ok(code) => notice::announce_pairing_code(
                &code,
                "ztop-agent",
                ztop_core::paths::state_dir().as_deref(),
            ),
            Err(error) => eprintln!("ztop-agent: pairing is unavailable: {error}"),
        }
    }
    let (sender, _) = tokio::sync::broadcast::channel(16);
    let state = Arc::new(AgentState {
        history: Mutex::new(History::new(FULL_RESOLUTION)),
        latest: Mutex::new(None),
        sender,
        auth: Mutex::new(auth),
        // Plain loopback serving runs unauthenticated; TLS flips this
        // on (decision 0003).
        enforce_auth: tls,
        allow_control,
        sample_error: Mutex::new(None),
        history_readers: Arc::new(tokio::sync::Semaphore::new(HISTORY_READERS)),
        threads_wanted_ms: AtomicU64::new(0),
        processes_wanted_ms: AtomicU64::new(0),
    });
    spawn_sampler(state.clone(), DEFAULT_INTERVAL);
    let issue = pair_on_request.then(|| {
        let held = state.clone();
        pair_socket::issuer(
            move |rights| pair_socket::start_on(&held.auth, rights),
            allow_control,
            allow_manage,
        )
    });
    let (listener, config) = startup::Startup {
        server: "ztop-agent",
        pair_command: "ztop pair",
        bind,
        port,
        dir: ztop_core::paths::state_dir(),
        tls,
        banner: None,
        issue,
    }
    .open()?;
    // The advertisement lasts as long as the daemon handle: dropping it
    // unregisters, so keep it in scope for the whole serve.
    let _mdns = if tls && should_advertise {
        advertise(bind, port)
    } else {
        None
    };
    serving::serve(listener, config, router(state)).await
}

/// Serve the router over an already-bound listener: the seam the
/// integration tests use to get an ephemeral port.
pub async fn serve_on(
    state: Arc<AgentState>,
    listener: tokio::net::TcpListener,
) -> std::io::Result<()> {
    serving::serve(listener, None, router(state)).await
}

/// Start the sampler thread for this platform. The collector is built
/// inside the thread and never leaves it: macOS collectors hold IOKit
/// objects the compiler cannot prove movable across threads.
fn spawn_sampler(state: Arc<AgentState>, interval: Duration) -> std::thread::JoinHandle<()> {
    fn run<C: ztop_core::collector::Collector + Default + 'static>(
        state: Arc<AgentState>,
        interval: Duration,
    ) {
        let mut collector = C::default();
        loop {
            tick(&mut collector, &state);
            std::thread::sleep(interval);
        }
    }

    #[cfg(target_os = "linux")]
    {
        std::thread::spawn(move || {
            supervise(
                || run::<ztop_core::linux::LinuxCollector>(state, interval),
                sampler_stopped,
            )
        })
    }
    #[cfg(target_os = "macos")]
    {
        std::thread::spawn(move || {
            supervise(
                || run::<ztop_core::macos_live::MacOsCollector>(state, interval),
                sampler_stopped,
            )
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        // No collector on this platform: serve an empty history, which
        // the routes report as "no sample yet".
        let _ = (state, interval);
        std::thread::spawn(|| {})
    }
}

/// Run the sampler loop, which never returns on its own, and call
/// `stopped` with the reason if it panics. Before this (audit F-16) a
/// panic ended only the sampler thread, and the agent went on serving
/// its last sample as if it were current.
fn supervise(sampler: impl FnOnce(), stopped: impl FnOnce(String)) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(sampler));
    let reason = match outcome {
        Ok(()) => "the sampler loop returned".to_string(),
        Err(payload) => payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".to_string()),
    };
    stopped(reason);
}

/// The sampler stopped: exit non-zero, so the service manager restarts
/// the agent instead of it serving a stale sample forever.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sampler_stopped(reason: String) {
    eprintln!("ztop-agent: the sampler stopped ({reason}); exiting so the agent restarts");
    std::process::exit(70);
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "service": "ztop-agent",
        "protocol": PROTOCOL_VERSION,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// The body of `POST /v1/pair`: the agent's shown code, and whether
/// the client wants a token that may only read (a hub's token, paired
/// by the app on the hub's behalf).
#[derive(Debug, serde::Deserialize)]
struct PairBody {
    code: String,
    #[serde(default)]
    read_only: bool,
}

/// `POST /v1/pair`: trade the agent's pairing code for a token. Works
/// even when auth is not enforced (a loopback client may pair ahead of
/// a later TLS setup).
async fn pair(
    State(state): State<Arc<AgentState>>,
    peer: Option<axum::Extension<serving::Peer>>,
    Json(body): Json<PairBody>,
) -> Response {
    let mut auth = state.auth.lock().expect("auth");
    pair_response_from(
        &mut auth,
        &body.code,
        "ztop-agent",
        peer.and_then(|peer| peer.0.0),
        body.read_only,
    )
}

/// Answer one pairing attempt against `auth`: the token on success,
/// 403 for a wrong, spent or expired code, 429 for a guess that came
/// too soon after a wrong one. The agent and the hub share it, so the
/// guessing rules hold on both doors. `service` names the server in
/// the note printed when wrong guesses burn the code.
pub fn pair_response(auth: &mut auth::Auth, code: &str, service: &str) -> Response {
    pair_response_from(auth, code, service, None, false)
}

/// [`pair_response`] for an attempt from `peer`, whose guesses are
/// spaced on their own (audit F-19). With `read_only` the token may
/// only read, whatever the code grants. The answer names the token's
/// rights, so a client that asked for less can see it got less.
pub fn pair_response_from(
    auth: &mut auth::Auth,
    code: &str,
    service: &str,
    peer: Option<std::net::IpAddr>,
    read_only: bool,
) -> Response {
    let had_code = auth.pending_code().is_some();
    match auth.pair_as(code, auth::now_ms(), peer, read_only) {
        Ok((token, rights)) => Json(serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "token": token,
            "rights": rights,
        }))
        .into_response(),
        Err(auth::AuthError::BadCode) => {
            if had_code && auth.pending_code().is_none() {
                eprintln!(
                    "{service}: the pairing code was burned by wrong guesses or expired; run `ztop pair` for a new one"
                );
            }
            (
                StatusCode::FORBIDDEN,
                "the pairing code does not match, is used up or expired",
            )
                .into_response()
        }
        Err(auth::AuthError::TooSoon) => (
            StatusCode::TOO_MANY_REQUESTS,
            "too many pairing attempts: wait a second and try again",
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("pairing failed: {error}"),
        )
            .into_response(),
    }
}

/// The body of `POST /v1/control`: a control plan for this machine.
#[derive(Debug, serde::Deserialize)]
struct ControlBody {
    pids: Vec<u32>,
    action: ztop_core::control::Control,
}

/// `GET /v1/control`: this platform's signal catalog, so a remote
/// client sends signals by the numbers THIS agent's platform uses —
/// macOS and Linux number STOP/TSTP/CONT differently, and a number
/// from the client's own table would hit the wrong signal.
async fn control_catalog(
    State(state): State<Arc<AgentState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let known = state.auth.lock().expect("auth").check(bearer.unwrap_or(""));
    if state.enforce_auth && !known {
        return (StatusCode::UNAUTHORIZED, "pair with this agent to read it").into_response();
    }
    let signals: Vec<serde_json::Value> = ztop_core::control::common_signals()
        .iter()
        .map(|(name, number)| serde_json::json!({ "name": name, "number": number }))
        .collect();
    Json(serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "signals": signals,
    }))
    .into_response()
}

/// How many pids one control request may touch: the TUI plans cover a
/// screen's tags, so this is generous, but an unbounded list is a
/// request to hang the agent's kill loop.
const CONTROL_PID_LIMIT: usize = 256;

/// `POST /v1/control`: run a plan here, when the agent allows control
/// and the token carries the right. Signal 0 is the permission probe:
/// it sends nothing, so it is the safe way to check both gates.
async fn control(
    State(state): State<Arc<AgentState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ControlBody>,
) -> Response {
    if !state.enforce_auth {
        return (
            StatusCode::FORBIDDEN,
            "control needs --tls: the action would cross an unauthenticated channel",
        )
            .into_response();
    }
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if !state
        .auth
        .lock()
        .expect("auth")
        .can_control(bearer.unwrap_or(""))
    {
        return (
            StatusCode::FORBIDDEN,
            "this token may read but not control: pair again from an agent started with --allow-control",
        )
            .into_response();
    }
    if !state.allow_control {
        return (
            StatusCode::FORBIDDEN,
            "this agent does not allow control: start it with --allow-control",
        )
            .into_response();
    }
    if body.pids.len() > CONTROL_PID_LIMIT {
        return (
            StatusCode::BAD_REQUEST,
            format!("too many pids: the limit is {CONTROL_PID_LIMIT}"),
        )
            .into_response();
    }
    let plan = ztop_core::control::Plan {
        pids: body.pids,
        action: body.action,
    };
    let results: Vec<serde_json::Value> = ztop_core::control::execute_remote(&plan)
        .into_iter()
        .map(|(pid, result)| match result {
            Ok(()) => serde_json::json!({ "pid": pid, "ok": true }),
            Err(error) => serde_json::json!({ "pid": pid, "ok": false, "error": error }),
        })
        .collect();
    Json(serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "results": results,
    }))
    .into_response()
}

/// The bearer token of a request, if it carries one.
fn bearer_of(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

/// The gate in front of the token routes, on the agent and the hub:
/// listing and revoking tokens needs a token with the `manage` right,
/// whatever the transport. Plain loopback serving reads without a
/// token, but token management never does: any local user can reach
/// loopback. `None` lets the request through.
pub fn refuse_unless_manager(
    auth: &auth::Auth,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let Some(token) = bearer_of(headers) else {
        return Some(
            (
                StatusCode::UNAUTHORIZED,
                "token management needs a token with the manage right",
            )
                .into_response(),
        );
    };
    if auth.can_manage(token) {
        None
    } else {
        Some(
            (
                StatusCode::FORBIDDEN,
                "this token may not manage tokens: pair again from a server started with --pair --allow-manage",
            )
                .into_response(),
        )
    }
}

/// `GET /v1/tokens`: the accepted clients, oldest first.
async fn tokens_list(
    State(state): State<Arc<AgentState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let auth = state.auth.lock().expect("auth");
    if let Some(refusal) = refuse_unless_manager(&auth, &headers) {
        return refusal;
    }
    let tokens = auth.list();
    Json(serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "tokens": tokens,
    }))
    .into_response()
}

/// `DELETE /v1/tokens/{id}`: revoke a token.
async fn tokens_revoke(
    State(state): State<Arc<AgentState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let mut auth = state.auth.lock().expect("auth");
    if let Some(refusal) = refuse_unless_manager(&auth, &headers) {
        return refusal;
    }
    let revoked = auth.revoke(&id);
    if revoked {
        Json(serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "revoked": id,
        }))
        .into_response()
    } else {
        (StatusCode::NOT_FOUND, "no such token").into_response()
    }
}

/// One sampler tick: take a sample, file it in the ring and hand it to
/// every live-stream client. A failing sample is skipped, not fatal:
/// the next tick retries and a rate-dependent metric heals itself. A
/// failure is logged when it starts or changes, and the recovery when
/// sampling works again, so a host that never samples says why without
/// a line per second.
fn tick<C: ztop_core::collector::Collector>(collector: &mut C, state: &AgentState) {
    let (threads, processes) = state.wanted(auth::now_ms());
    collector.want_threads(threads);
    collector.want_processes_every(if processes {
        Duration::ZERO
    } else {
        IDLE_PROCESS_INTERVAL
    });
    match collector.sample() {
        Ok(sample) => {
            if state
                .sample_error
                .lock()
                .expect("sample error")
                .take()
                .is_some()
            {
                eprintln!("ztop-agent: sampling works again");
            }
            let sample = Arc::new(sample);
            state.push(sample.clone());
            let _ = state.sender.send(sample);
        }
        Err(error) => {
            let message = error.to_string();
            let mut last = state.sample_error.lock().expect("sample error");
            if last.as_deref() != Some(message.as_str()) {
                eprintln!("ztop-agent: sampling failed: {message}");
                *last = Some(message);
            }
        }
    }
}

/// `GET /v1/snapshot`: the latest sample, without thread rows unless
/// `?threads=1`.
async fn snapshot(State(state): State<Arc<AgentState>>, query: Query<ThreadsQuery>) -> Response {
    let threads = query.wanted();
    state.note_reader(threads);
    match state.latest() {
        Some(sample) => Json(Envelope {
            protocol: PROTOCOL_VERSION,
            body: SnapshotBody {
                sample: &for_client(sample, threads),
            },
        })
        .into_response(),
        None => no_sample_yet(),
    }
}

#[derive(Debug, Serialize)]
struct SnapshotBody<'a> {
    sample: &'a Sample,
}

/// `GET /v1/processes`: the latest sample's process list, without
/// thread rows unless `?threads=1`.
async fn processes(State(state): State<Arc<AgentState>>, query: Query<ThreadsQuery>) -> Response {
    let threads = query.wanted();
    state.note_reader(threads);
    match state.latest().map(|sample| for_client(sample, threads)) {
        Some(sample) => Json(Envelope {
            protocol: PROTOCOL_VERSION,
            body: ProcessesBody {
                count: sample.processes.len(),
                processes: &sample.processes,
            },
        })
        .into_response(),
        None => no_sample_yet(),
    }
}

#[derive(Debug, Serialize)]
struct ProcessesBody<'a> {
    count: usize,
    processes: &'a [Process],
}

/// `GET /v1/history?seconds=N`: samples from the last `N` seconds,
/// oldest first, at most [`MAX_HISTORY_SECONDS`]; no parameter means
/// that maximum. The answer echoes the window it used. `points=M` asks
/// for at most `M` samples, spread evenly, and a window too large for a
/// client to read is thinned the same way (decision 0088). While
/// [`HISTORY_READERS`] answers are being built or sent, another
/// request gets 429 instead of queueing more copies of the ring (audit
/// M2, F-01).
async fn history(State(state): State<Arc<AgentState>>, query: Query<HistoryQuery>) -> Response {
    let seconds = query
        .seconds
        .unwrap_or(MAX_HISTORY_SECONDS)
        .min(MAX_HISTORY_SECONDS);
    let Ok(slot) = state.history_readers.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "1")],
            "busy: other history answers are being built, retry in a second",
        )
            .into_response();
    };
    let window = state.since(seconds).thinned(seconds, query.points);
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        axum::body::Body::new(Answer::new(seconds, window, slot)),
    )
        .into_response()
}

fn no_sample_yet() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "no sample yet: the sampler has not produced one",
    )
        .into_response()
}

/// `GET /metrics`: the latest sample for a Prometheus scraper (decision
/// 0091). A scrape does not count as someone watching the process list.
async fn metrics(State(state): State<Arc<AgentState>>) -> Response {
    let Some(sample) = state.latest() else {
        return no_sample_yet();
    };
    metrics_response(&[Host {
        name: &sample.hostname,
        sample: Some(&sample),
    }])
}

/// The answer to one scrape, for the agent and the hub.
pub fn metrics_response(hosts: &[Host]) -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, prometheus::CONTENT_TYPE)],
        prometheus::render(hosts),
    )
        .into_response()
}

/// `GET /v1/stream`: a WebSocket that carries every new sample as one
/// text message, starting with the latest one; without thread rows
/// unless `?threads=1`.
async fn stream(
    State(state): State<Arc<AgentState>>,
    query: Query<ThreadsQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let threads = query.wanted();
    upgrade.on_upgrade(move |socket| stream_loop(state, socket, threads))
}

/// The live stream for one client: the latest sample first, then one
/// message per tick. A client that cannot keep up is closed (the
/// broadcast queue overflows) rather than slowing the sampler down,
/// and so is one whose send does not finish within [`SEND_DEADLINE`].
async fn stream_loop(state: Arc<AgentState>, mut socket: WebSocket, threads: bool) {
    let mut receiver = state.sender.subscribe();
    state.note_reader(threads);
    if let Some(sample) = state.latest()
        && send_sample(&mut socket, &sample, threads).await.is_err()
    {
        return;
    }
    loop {
        match receiver.recv().await {
            Ok(sample) => {
                if threads {
                    state.note_reader(true);
                }
                if send_sample(&mut socket, &sample, threads).await.is_err() {
                    return;
                }
            }
            // The queue overflowed: this client fell behind and gets
            // dropped instead of holding the sampler back.
            Err(RecvError::Lagged(_)) => {
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
            Err(RecvError::Closed) => return,
        }
    }
}

async fn send_sample(
    socket: &mut WebSocket,
    sample: &Arc<Sample>,
    threads: bool,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(&Envelope {
        protocol: PROTOCOL_VERSION,
        body: SnapshotBody {
            sample: &for_client(sample.clone(), threads),
        },
    })
    .expect("a sample serializes");
    match tokio::time::timeout(SEND_DEADLINE, socket.send(Message::Text(text.into()))).await {
        Ok(sent) => sent,
        Err(_) => Err(axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the client stopped reading the stream",
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    /// A minimal sample built the way collectors build them: the fields
    /// without serde defaults are filled, everything else stays empty
    /// or unavailable.
    fn a_sample() -> Sample {
        use ztop_core::model::{AppleSilicon, Cpu, CpuTimes, Memory, Metric, Sensors, Unit};
        Sample {
            timestamp_ms: 0,
            hostname: "host-a".to_string(),
            system: String::new(),
            threads: Metric::unavailable(Unit::Count),
            kernel_threads: Metric::unavailable(Unit::Count),
            cpu: Cpu {
                cores: vec![CpuTimes::default()],
                busy_percent: vec![0.0],
                state_percent: vec![CpuTimes::default()],
                frequency_mhz: Vec::new(),
                offline: Vec::new(),
            },
            memory: Memory {
                total: Metric::unavailable(Unit::Bytes),
                used: Metric::unavailable(Unit::Bytes),
                free: Metric::unavailable(Unit::Bytes),
                buffers: Metric::unavailable(Unit::Bytes),
                shared: Metric::unavailable(Unit::Bytes),
                cache: Metric::unavailable(Unit::Bytes),
                swap_total: Metric::unavailable(Unit::Bytes),
                swap_used: Metric::unavailable(Unit::Bytes),
                compressed: Metric::unavailable(Unit::Bytes),
            },
            load_avg: [0.0; 3],
            uptime: Metric::unavailable(Unit::Seconds),
            processes: Vec::new(),
            disks: Vec::new(),
            net: Vec::new(),
            sensors: Sensors::default(),
            pressure: None,
            apple_silicon: AppleSilicon::default(),
            gpus: Vec::new(),
        }
    }

    fn a_process(pid: u32) -> Process {
        use ztop_core::model::ProcessIo;
        Process {
            pid,
            parent: None,
            user: "alice".to_string(),
            state: "S".to_string(),
            name: format!("worker-{pid:02}"),
            cpu_percent: 0.0,
            mem_percent: 0.0,
            virtual_bytes: 0,
            resident_bytes: 0,
            threads: 1,
            priority: None,
            nice: None,
            shared_bytes: None,
            total_time_ns: None,
            start_time_secs: None,
            processor: None,
            command: None,
            is_thread: false,
            kernel_thread: false,
            io: ProcessIo::default(),
            container: None,
        }
    }

    fn a_sample_with_processes(count: usize) -> Sample {
        let mut sample = a_sample();
        sample.processes = (0..count).map(|i| a_process(100 + i as u32)).collect();
        sample
    }

    #[test]
    fn loopback_binds_without_tls_and_wider_needs_it() {
        assert!(super::bind_rules("127.0.0.1".parse().unwrap(), false).is_ok());
        assert!(super::bind_rules("::1".parse().unwrap(), false).is_ok());
        // TEST-NET-1: never a real machine, and not loopback.
        assert!(super::bind_rules("192.0.2.10".parse().unwrap(), false).is_err());
        assert!(super::bind_rules("192.0.2.10".parse().unwrap(), true).is_ok());
        let message = super::bind_rules("192.0.2.10".parse().unwrap(), false).expect_err("refused");
        assert!(message.contains("--tls"), "{message}");
    }

    /// Regression (audit M5): a daemon that fails to start meant a
    /// panic in the agent; now it means no advertisement.
    #[test]
    fn a_failed_mdns_start_skips_advertising_instead_of_crashing() {
        let bind: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let daemon = super::advertise_with(bind, 0, || Err(mdns_sd::Error::Again));
        assert!(daemon.is_none());
    }

    /// Regression: an agent on `0.0.0.0` advertised the machine's IPv6
    /// addresses too, where nothing listens.
    #[test]
    fn only_addresses_the_agent_listens_on_are_advertised() {
        // The crate's type has no equality, so its text is compared.
        for (bind, expected) in [
            ("0.0.0.0", "IPv4"),
            ("::", "All"),
            ("192.0.2.10", "Addr(192.0.2.10)"),
            ("2001:db8::10", "Addr(2001:db8::10)"),
            // Found by a browser on this machine, which knows its own name.
            ("127.0.0.1", "All"),
            ("::1", "All"),
        ] {
            let kind = super::advertised_interfaces(bind.parse().unwrap());
            assert_eq!(format!("{kind:?}"), expected, "{bind}");
        }
    }

    /// A live register-and-browse round trip; ignored because it needs
    /// working multicast, which CI containers do not promise. Run it
    /// where Bonjour works: `cargo test -p ztop-agent -- --ignored`.
    #[tokio::test]
    #[ignore = "needs working multicast: run on a real desktop host"]
    async fn the_agent_is_discoverable_over_bonjour() {
        let bind: std::net::IpAddr = "0.0.0.0".parse().unwrap();
        let daemon = super::advertise(bind, 0).expect("a daemon");
        let browser = daemon.browse("_ztop._tcp.local.").expect("browser");
        let found = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Ok(event) = browser.recv_async().await {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = event
                    && info.get_fullname().starts_with("ztop on ")
                {
                    return info.get_addresses().iter().all(|address| address.is_ipv4());
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        let _ = daemon.stop_browse("_ztop._tcp.local.");
        let _ = daemon.shutdown();
        assert!(
            found,
            "the advertised ztop service was not browsed back, or named an IPv6 address"
        );
    }

    #[tokio::test]
    async fn control_needs_tls_the_allowance_and_the_right() {
        // A plain loopback agent: control is refused outright.
        let state = Arc::new(AgentState::default());
        let response = control(
            State(state),
            axum::http::HeaderMap::new(),
            Json(ControlBody {
                pids: vec![std::process::id()],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(body_text(response).await.contains("--tls"));

        // TLS is on but the agent does not allow control.
        let mut inner = AgentState {
            allow_control: false,
            ..AgentState::default()
        };
        inner.enforce_auth = true;
        let state = Arc::new(inner);
        let token = control_token(&state, vec!["read".to_string(), "control".to_string()]);
        let response = control(
            State(state),
            bearer(&token),
            Json(ControlBody {
                pids: vec![std::process::id()],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(body_text(response).await.contains("--allow-control"));

        // TLS and the allowance are on, but the token reads only.
        let mut inner = AgentState {
            allow_control: true,
            ..AgentState::default()
        };
        inner.enforce_auth = true;
        let state = Arc::new(inner);
        let token = control_token(&state, vec!["read".to_string()]);
        let response = control(
            State(state),
            bearer(&token),
            Json(ControlBody {
                pids: vec![std::process::id()],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(body_text(response).await.contains("not control"));
    }

    #[tokio::test]
    async fn the_signal_catalog_names_this_platforms_signals() {
        // Unpaired and enforced: the catalog needs a token like any read.
        let state = Arc::new(AgentState {
            enforce_auth: true,
            ..AgentState::default()
        });
        let response = control_catalog(State(state.clone()), axum::http::HeaderMap::new())
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // Paired: the catalog answers with this platform's names and
        // numbers, TERM among them whatever the platform numbers it.
        let token = control_token(&state, vec!["read".to_string()]);
        let response = control_catalog(State(state), bearer(&token))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("a JSON catalog");
        assert_eq!(value["protocol"], 1);
        let signals = value["signals"].as_array().expect("a signal list").clone();
        assert!(
            signals
                .iter()
                .any(|entry| entry["name"] == "TERM" && entry["number"].as_i64() == Some(15)),
            "TERM is 15 on both platforms: {signals:?}"
        );
        assert!(
            signals
                .iter()
                .any(|entry| entry["name"] == "STOP" && entry["number"].as_i64().is_some()),
            "STOP is present with this platform's number: {signals:?}"
        );
    }

    #[tokio::test]
    async fn control_answers_per_pid_when_all_the_gates_pass() {
        let mut inner = AgentState {
            allow_control: true,
            ..AgentState::default()
        };
        inner.enforce_auth = true;
        let state = Arc::new(inner);
        let token = control_token(&state, vec!["read".to_string(), "control".to_string()]);
        // Signal 0 probes permission without acting: our own pid answers
        // ok, a pid that cannot exist answers with the OS's error text.
        let response = control(
            State(state),
            bearer(&token),
            Json(ControlBody {
                pids: vec![std::process::id(), 999_999_999],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        let results = value["results"].as_array().expect("results");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["pid"], std::process::id());
        assert_eq!(results[0]["ok"], true);
        assert_eq!(results[1]["pid"], 999_999_999);
        assert_eq!(results[1]["ok"], false);
        assert!(results[1]["error"].as_str().is_some_and(|e| !e.is_empty()));
    }

    /// Regression (audit F-03): a thread id sent to `/v1/control` was
    /// signalled, which on Linux reaches the whole process. It is
    /// refused now.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn control_refuses_a_thread_id() {
        let mut inner = AgentState {
            allow_control: true,
            ..AgentState::default()
        };
        inner.enforce_auth = true;
        let state = Arc::new(inner);
        let token = control_token(&state, vec!["read".to_string(), "control".to_string()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            sender
                .send(unsafe { libc::syscall(libc::SYS_gettid) } as u32)
                .expect("tid");
            let _ = wait.recv();
        });
        let tid = receiver.recv().expect("tid");
        let response = control(
            State(state),
            bearer(&token),
            Json(ControlBody {
                pids: vec![tid],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        release.send(()).expect("release");
        worker.join().expect("join");
        let value: serde_json::Value =
            serde_json::from_str(&body_text(response).await).expect("json");
        assert_eq!(value["results"][0]["ok"], false);
        assert!(
            value["results"][0]["error"]
                .as_str()
                .is_some_and(|error| error.contains("is a thread of process")),
            "{value}"
        );
    }

    /// Regression: the token routes sat behind the same check as a
    /// snapshot, so a read-only token could list every client and
    /// revoke the owner's control token, and plain loopback serving
    /// let any local user do it with no token at all. Token management
    /// now needs the `manage` right on every transport.
    #[tokio::test]
    async fn only_a_manage_token_lists_or_revokes_tokens() {
        for enforced in [true, false] {
            let inner = AgentState {
                enforce_auth: enforced,
                ..AgentState::default()
            };
            let state = Arc::new(inner);
            let reader = control_token(&state, vec!["read".to_string()]);
            let owner = control_token(&state, vec!["read".to_string(), "control".to_string()]);
            let owner_id = state
                .auth
                .lock()
                .expect("auth")
                .list()
                .into_iter()
                .find(|record| record.rights.iter().any(|right| right == "control"))
                .expect("the owner's record")
                .id;
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind");
            let address = listener.local_addr().expect("address");
            let server_state = state.clone();
            let server = tokio::spawn(async move { super::serve_on(server_state, listener).await });
            let request = |method: &'static str, path: String, token: Option<String>| {
                tokio::task::spawn_blocking(move || {
                    raw_request(address, method, &path, token.as_deref(), None)
                })
            };
            for token in [None, Some(reader.clone())] {
                let (listed, _) = request("GET", "/v1/tokens".into(), token.clone())
                    .await
                    .expect("join");
                assert!(
                    listed == 401 || listed == 403,
                    "enforced={enforced} token={token:?}: list answered {listed}"
                );
                let (revoked, _) =
                    request("DELETE", format!("/v1/tokens/{owner_id}"), token.clone())
                        .await
                        .expect("join");
                assert!(
                    revoked == 401 || revoked == 403,
                    "enforced={enforced} token={token:?}: revoke answered {revoked}"
                );
            }
            assert!(
                state.auth.lock().expect("auth").check(&owner),
                "the owner's token must survive"
            );
            server.abort();
        }
    }

    /// Regression: a control plan's pid went straight to `kill` as a
    /// `c_int`, so 4294967295 meant `kill(-1, sig)`. The plan answers
    /// per pid with a refusal and sends nothing (signal 0 here, so a
    /// missing guard would still only probe).
    #[tokio::test]
    async fn control_refuses_pids_that_name_groups_or_everyone() {
        let mut inner = AgentState {
            allow_control: true,
            ..AgentState::default()
        };
        inner.enforce_auth = true;
        let state = Arc::new(inner);
        let token = control_token(&state, vec!["read".to_string(), "control".to_string()]);
        let response = control(
            State(state),
            bearer(&token),
            Json(ControlBody {
                pids: vec![u32::MAX, 0, 1 << 31],
                action: ztop_core::control::Control::Signal(0),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let value: serde_json::Value =
            serde_json::from_str(&body_text(response).await).expect("json");
        let results = value["results"].as_array().expect("results");
        assert_eq!(results.len(), 3);
        for result in results {
            assert_eq!(result["ok"], false, "{result}");
            assert!(
                result["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("not a process id")),
                "{result}"
            );
        }
    }

    /// Pair a fresh token with exactly `rights` into the state's auth.
    fn control_token(state: &AgentState, rights: Vec<String>) -> String {
        let code = {
            let mut auth = state.auth.lock().expect("auth");
            auth.start_pairing("tests".into(), auth::now_ms(), rights)
                .expect("code")
        };
        state
            .auth
            .lock()
            .expect("auth")
            .pair(&code, auth::now_ms())
            .expect("token")
    }

    /// Authorization headers carrying `token` as a bearer.
    fn bearer(token: &str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().expect("header value"),
        );
        headers
    }

    /// One request may name only so many pids, and nothing is sent when
    /// it names more.
    #[tokio::test]
    async fn control_refuses_a_request_with_too_many_pids() {
        let state = Arc::new(AgentState {
            enforce_auth: true,
            allow_control: true,
            ..AgentState::default()
        });
        let token = control_token(&state, vec!["read".into(), "control".into()]);
        for (count, expected) in [
            (CONTROL_PID_LIMIT, StatusCode::OK),
            (CONTROL_PID_LIMIT + 1, StatusCode::BAD_REQUEST),
        ] {
            let response = control(
                State(state.clone()),
                bearer(&token),
                Json(ControlBody {
                    pids: vec![0; count],
                    action: ztop_core::control::Control::Signal(0),
                }),
            )
            .await;
            assert_eq!(response.status(), expected, "{count} pids");
        }
    }

    /// The response body as text.
    async fn body_text(response: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn health_reports_service_protocol_and_version() {
        let response = health().await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "application/json");
    }

    #[tokio::test]
    async fn snapshot_serves_the_latest_sample() {
        let state = Arc::new(AgentState::default());
        assert_eq!(state.latest(), None);
        let sample = a_sample_with_processes(2);
        state.push(sample.clone());
        assert_eq!(state.latest().as_deref(), Some(&sample));
    }

    #[test]
    fn the_history_ring_drops_process_lists_but_the_latest_keeps_them() {
        // Regression: the ring held a full process table per sample, so
        // the agent's memory grew for an hour past the DESIGN.md budget.
        let state = AgentState::default();
        state.push(a_sample_with_processes(50));
        state.push(a_sample_with_processes(50));
        assert_eq!(state.latest().map(|s| s.processes.len()), Some(50));
        let ring = state.history.lock().expect("lock");
        assert_eq!(ring.len(), 2);
        assert!(ring.since(0).all(|s| s.processes.is_empty()));
    }

    /// A collector whose samples fail until told otherwise.
    struct Flaky {
        fail: bool,
    }

    impl ztop_core::collector::Collector for Flaky {
        fn sample(&mut self) -> Result<Sample, ztop_core::collector::CollectError> {
            if self.fail {
                Err(ztop_core::collector::CollectError::Unavailable {
                    origin: "/proc/stat",
                    what: "CPU times",
                })
            } else {
                Ok(a_sample())
            }
        }
    }

    /// Regression: `tick` dropped sampler errors without a word, so a
    /// host where every sample failed served 503 with no clue why. The
    /// failure is kept (and logged once) until a sample works again.
    #[test]
    fn a_failing_sampler_records_why_until_it_recovers() {
        let state = AgentState::default();
        let mut collector = Flaky { fail: true };
        tick(&mut collector, &state);
        tick(&mut collector, &state);
        let recorded = state.sample_error.lock().expect("lock").clone();
        assert!(
            recorded
                .as_deref()
                .is_some_and(|error| error.contains("/proc/stat")),
            "{recorded:?}"
        );
        assert_eq!(state.latest(), None);
        collector.fail = false;
        tick(&mut collector, &state);
        assert!(state.sample_error.lock().expect("lock").is_none());
        assert!(state.latest().is_some());
    }

    #[tokio::test]
    async fn snapshot_says_no_sample_yet_before_the_first_one() {
        let response = snapshot(
            State(Arc::new(AgentState::default())),
            Query(ThreadsQuery::default()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn metrics_describe_the_latest_sample_without_waking_the_process_reader() {
        let state = Arc::new(AgentState::default());
        let early = metrics(State(state.clone())).await;
        assert_eq!(early.status(), StatusCode::SERVICE_UNAVAILABLE);
        state.push(a_sample_with_processes(3));
        let response = metrics(State(state.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], prometheus::CONTENT_TYPE);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("text");
        assert!(text.contains("ztop_host_up{host=\"host-a\"} 1\n"), "{text}");
        assert!(
            text.contains("ztop_processes{host=\"host-a\"} 3\n"),
            "{text}"
        );
        assert_eq!(state.wanted(auth::now_ms()), (false, false));
    }

    #[tokio::test]
    async fn metrics_need_a_token_wherever_the_rest_does() {
        use tower::ServiceExt;
        let state = Arc::new(AgentState {
            enforce_auth: true,
            ..AgentState::default()
        });
        state.push(a_sample());
        let request = Request::builder()
            .uri("/metrics")
            .body(axum::body::Body::empty())
            .expect("request");
        let response = router(state).oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn snapshot_carries_the_protocol_version() {
        let state = Arc::new(AgentState::default());
        state.push(a_sample());
        let response = snapshot(State(state), Query(ThreadsQuery::default()))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert!(value["sample"].is_object());
    }

    #[tokio::test]
    async fn processes_list_the_latest_samples_processes() {
        let state = Arc::new(AgentState::default());
        state.push(a_sample_with_processes(3));
        let response = processes(State(state), Query(ThreadsQuery::default()))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(value["count"], 3);
        assert_eq!(value["processes"].as_array().map(Vec::len), Some(3));
    }

    #[tokio::test]
    async fn history_returns_the_requested_window() {
        let state = Arc::new(AgentState::default());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0);
        let mut older = a_sample();
        older.timestamp_ms = now.saturating_sub(10_000);
        let mut newer = a_sample();
        newer.timestamp_ms = now.saturating_sub(2_000);
        state.push(older);
        state.push(newer);
        // A one-second window keeps only the recent sample; no parameter
        // means the whole ring.
        let window = history(
            State(state.clone()),
            Query(HistoryQuery {
                seconds: Some(5),
                points: None,
            }),
        )
        .await
        .into_response();
        let bytes = axum::body::to_bytes(window.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(value["samples"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["samples"][0]["timestamp_ms"], now - 2_000);

        let all = history(State(state), Query(HistoryQuery::default()))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(all.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["samples"].as_array().map(Vec::len), Some(2));
        assert_eq!(value["seconds"], MAX_HISTORY_SECONDS);
    }

    /// Regression (audit M2): `/v1/history` had no range limit, and any
    /// number of requests could clone and serialize the ring at once.
    #[tokio::test]
    async fn history_windows_are_capped_and_concurrent_answers_bounded() {
        let state = Arc::new(AgentState::default());
        state.push(a_sample());
        let answer = history(
            State(state.clone()),
            Query(HistoryQuery {
                seconds: Some(u64::MAX),
                points: None,
            }),
        )
        .await;
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["seconds"], MAX_HISTORY_SECONDS);

        // With every reader slot taken, the next request is told to
        // retry rather than building another copy.
        let held: Vec<_> = (0..HISTORY_READERS)
            .map(|_| state.history_readers.try_acquire().expect("a free slot"))
            .collect();
        let busy = history(State(state.clone()), Query(HistoryQuery::default())).await;
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(held);
        let freed = history(State(state), Query(HistoryQuery::default())).await;
        assert_eq!(freed.status(), StatusCode::OK);
    }

    /// Regression (audit F-01): the reader slot was given back when the
    /// handler returned, before the body was written, so a client that
    /// did not read could stall any number of hour-long answers and
    /// pin their memory. The slot now lasts until the body is taken.
    #[tokio::test]
    async fn a_history_answer_holds_its_reader_slot_until_it_is_read() {
        let state = Arc::new(AgentState::default());
        state.push(a_sample());
        let mut unread = Vec::new();
        for _ in 0..HISTORY_READERS {
            let answer = history(State(state.clone()), Query(HistoryQuery::default())).await;
            assert_eq!(answer.status(), StatusCode::OK);
            unread.push(answer);
        }
        let busy = history(State(state.clone()), Query(HistoryQuery::default())).await;
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        let first = unread.remove(0);
        let text = body_text(first).await;
        assert!(text.contains("\"samples\""), "{text}");
        let after = history(State(state), Query(HistoryQuery::default())).await;
        assert_eq!(
            after.status(),
            StatusCode::OK,
            "a read answer frees its slot"
        );
    }

    fn a_thread(pid: u32, group: u32) -> Process {
        Process {
            parent: Some(group),
            is_thread: true,
            ..a_process(pid)
        }
    }

    /// Regression (audit F-03): thread rows went to every client as if
    /// they were processes. They are left out unless asked for, on the
    /// snapshot, the process list and the stream alike.
    #[tokio::test]
    async fn thread_rows_are_served_only_on_request() {
        let state = Arc::new(AgentState::default());
        let mut sample = a_sample();
        sample.processes = vec![a_process(10), a_thread(11, 10), a_process(12)];
        state.push(sample);
        let pids = |value: serde_json::Value| -> Vec<u64> {
            value
                .as_array()
                .expect("rows")
                .iter()
                .map(|row| row["pid"].as_u64().expect("pid"))
                .collect()
        };
        let json =
            |text: String| -> serde_json::Value { serde_json::from_str(&text).expect("json") };
        let plain = json(
            body_text(snapshot(State(state.clone()), Query(ThreadsQuery::default())).await).await,
        );
        assert_eq!(pids(plain["sample"]["processes"].clone()), [10, 12]);
        let asked = ThreadsQuery {
            threads: Some("1".to_string()),
        };
        let with = json(body_text(snapshot(State(state.clone()), Query(asked)).await).await);
        assert_eq!(pids(with["sample"]["processes"].clone()), [10, 11, 12]);
        let listed = json(
            body_text(processes(State(state.clone()), Query(ThreadsQuery::default())).await).await,
        );
        assert_eq!(listed["count"], 2);
        assert_eq!(pids(listed["processes"].clone()), [10, 12]);
        assert_eq!(
            for_client(state.latest().expect("latest"), false)
                .processes
                .len(),
            2,
            "the stream filters the same way"
        );
    }

    /// The sampler reads thread rows only while a client asks for them,
    /// and the whole process list every tick only while one reads it.
    #[test]
    fn the_sampler_reads_what_clients_read() {
        let state = AgentState::default();
        let now = auth::now_ms();
        assert_eq!(state.wanted(now), (false, false), "nobody has asked");
        state.note_reader(false);
        assert_eq!(state.wanted(auth::now_ms()), (false, true));
        state.note_reader(true);
        assert_eq!(state.wanted(auth::now_ms()), (true, true));
        let later = auth::now_ms() + THREADS_WANTED_FOR.as_millis() as u64 + 1;
        assert_eq!(state.wanted(later), (false, false), "asks expire");
        let _stream = state.sender.subscribe();
        assert_eq!(
            state.wanted(later),
            (false, true),
            "a live stream reads every tick"
        );
    }

    /// Regression (audit F-16): a panic ended only the sampler thread,
    /// and the agent kept serving its last sample. The supervisor now
    /// reports it, and the agent exits so its service restarts it.
    #[test]
    fn a_sampler_panic_is_reported_not_swallowed() {
        let mut reason = None;
        supervise(
            || panic!("a kernel value out of range"),
            |why| reason = Some(why),
        );
        assert_eq!(reason.as_deref(), Some("a kernel value out of range"));
    }

    #[test]
    fn the_ring_drops_its_oldest_past_the_bound() {
        let state = Arc::new(AgentState::default());
        for i in 0..FULL_RESOLUTION as u64 + 65 {
            let mut sample = a_sample();
            sample.timestamp_ms = i;
            state.push(sample);
        }
        // The ring forgets a block of samples at a time, so it may hold
        // a few more than its bound but never fewer.
        let ring = state.history.lock().expect("lock");
        assert!((FULL_RESOLUTION..FULL_RESOLUTION + 60).contains(&ring.len()));
        let held: Vec<u64> = ring.since(0).map(|s| s.timestamp_ms).collect();
        assert_eq!(held.len(), ring.len());
        assert_eq!(held.first(), Some(&60));
        assert_eq!(held.last(), Some(&(FULL_RESOLUTION as u64 + 64)));
    }

    /// A collector that hands out pre-built samples one per call, then
    /// fails forever.
    struct OneShotCollector {
        samples: Vec<Option<Sample>>,
        taken: usize,
    }

    impl OneShotCollector {
        fn of(samples: Vec<Sample>) -> Self {
            Self {
                samples: samples.into_iter().map(Some).collect(),
                taken: 0,
            }
        }
    }

    impl ztop_core::collector::Collector for OneShotCollector {
        fn sample(&mut self) -> Result<Sample, ztop_core::collector::CollectError> {
            let next = self.samples.get_mut(self.taken).and_then(Option::take);
            self.taken += 1;
            next.ok_or(ztop_core::collector::CollectError::Unavailable {
                origin: "test",
                what: "anything",
            })
        }
    }

    #[tokio::test]
    async fn a_tick_files_the_ring_and_reaches_the_stream() {
        use tokio::sync::broadcast::error::TryRecvError;
        let state = Arc::new(AgentState::default());
        let mut receiver = state.sender.subscribe();
        assert_eq!(receiver.try_recv(), Err(TryRecvError::Empty));

        let mut collector = OneShotCollector::of(vec![{
            let mut sample = a_sample();
            sample.timestamp_ms = 42;
            sample
        }]);
        super::tick(&mut collector, &state);
        assert_eq!(state.latest().map(|s| s.timestamp_ms), Some(42));
        assert_eq!(receiver.try_recv().map(|s| s.timestamp_ms), Ok(42));

        // The collector is exhausted: the tick skips, and neither the
        // ring nor the stream grows.
        super::tick(&mut collector, &state);
        assert_eq!(state.latest().map(|s| s.timestamp_ms), Some(42));
        assert_eq!(receiver.try_recv(), Err(TryRecvError::Empty));
    }

    /// The protocol's two halves against each other: the agent serves a
    /// pushed sample, and the core crate's remote collector fetches it
    /// over a real socket.
    #[tokio::test]
    async fn the_remote_collector_reads_a_live_agent() {
        use ztop_core::collector::Collector as _;
        let state = Arc::new(AgentState::default());
        state.push({
            let mut sample = a_sample();
            sample.timestamp_ms = 7_000;
            sample.hostname = "host-a".into();
            sample
        });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        // The client is blocking; run it off the async workers so the
        // server task can make progress.
        let fetched = tokio::task::spawn_blocking(move || {
            let mut collector = ztop_core::client::RemoteCollector::new(address.to_string());
            collector.sample()
        })
        .await
        .expect("join");
        let sample = fetched.expect("a sample");
        assert_eq!(sample.hostname, "host-a");
        assert_eq!(sample.timestamp_ms, 7_000);
        server.abort();
    }

    /// An agent with no sample yet answers 503; the remote collector
    /// turns that into an "unavailable" error instead of a panic or a
    /// bogus sample.
    #[tokio::test]
    async fn the_remote_collector_reports_a_warm_up_agent_as_unavailable() {
        use ztop_core::collector::Collector as _;
        let state = Arc::new(AgentState::default());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        let fetched = tokio::task::spawn_blocking(move || {
            ztop_core::client::RemoteCollector::new(address.to_string()).sample()
        })
        .await
        .expect("join");
        assert!(matches!(
            fetched,
            Err(ztop_core::collector::CollectError::Unavailable { .. })
        ));
        server.abort();
    }

    /// A raw HTTP request from a test, for exercising the middleware:
    /// direct handler calls bypass the router's layers.
    fn raw_request(
        address: std::net::SocketAddr,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<&str>,
    ) -> (u16, String) {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(address).expect("connect");
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n");
        if let Some(token) = bearer {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some(body) = body {
            request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        request.push_str("Connection: close\r\n\r\n");
        if let Some(body) = body {
            request.push_str(body);
        }
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).expect("read");
        let status: u16 = raw
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status line");
        let body = raw
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        (status, body)
    }

    /// Regression: a web page could open the live stream of an agent on
    /// plain loopback, because browsers let any page open a WebSocket to
    /// any address, and could read every other route once its own name
    /// pointed at 127.0.0.1 (decision 0087).
    #[tokio::test]
    async fn a_web_page_cannot_read_a_loopback_agent() {
        let state = Arc::new(AgentState::default());
        state.push(a_sample());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        let status = |path: &'static str, headers: String| {
            tokio::task::spawn_blocking(move || {
                use std::io::{Read, Write};
                let mut stream = std::net::TcpStream::connect(address).expect("connect");
                let request = format!("GET {path} HTTP/1.1\r\n{headers}\r\n");
                stream.write_all(request.as_bytes()).expect("write");
                let mut line = [0u8; 12];
                stream.read_exact(&mut line).expect("a status line");
                String::from_utf8_lossy(&line[9..]).into_owned()
            })
        };
        let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                       Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        let here = format!("Host: {address}\r\n");
        let page = "Origin: https://example.com\r\n";
        for (path, headers, expected) in [
            ("/v1/stream", format!("{here}{upgrade}"), "101"),
            ("/v1/stream", format!("{here}{upgrade}{page}"), "403"),
            ("/v1/processes", here.clone(), "200"),
            ("/v1/processes", format!("{here}{page}"), "403"),
            (
                "/v1/processes",
                format!("Host: example.com:{}\r\n", address.port()),
                "421",
            ),
        ] {
            let got = status(path, headers.clone()).await.expect("join");
            assert_eq!(got, expected, "{path} with {headers}");
        }
        server.abort();
    }

    /// An enforced agent over a real socket: unauthenticated reads are
    /// refused, pairing and `/healthz` stay reachable.
    #[tokio::test]
    async fn an_enforced_agent_refuses_the_unpaired_and_pairs_the_code() {
        let inner = AgentState {
            enforce_auth: true,
            ..AgentState::default()
        };
        let code = inner
            .auth
            .lock()
            .expect("auth")
            .start_pairing("the app".into(), auth::now_ms(), vec!["read".to_string()])
            .expect("code");
        let state = Arc::new(inner);
        state.push(a_sample());

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        let (health, _) = tokio::task::spawn_blocking(move || {
            raw_request(address, "GET", "/healthz", None, None)
        })
        .await
        .expect("join");
        assert_eq!(health, 200, "liveness is never gated");

        let (denied, _) = tokio::task::spawn_blocking(move || {
            raw_request(address, "GET", "/v1/snapshot", None, None)
        })
        .await
        .expect("join");
        assert_eq!(denied, 401);

        let address_string = address.to_string();
        let code_for_pair = code.clone();
        let (paired, pair_body) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "POST",
                "/v1/pair",
                None,
                Some(&format!("{{\"code\": \"{code_for_pair}\"}}")),
            )
        })
        .await
        .expect("join");
        assert_eq!(paired, 200);
        let token: serde_json::Value = serde_json::from_str(&pair_body).expect("pair body");
        let token = token["token"].as_str().expect("token").to_string();

        let address_string = address.to_string();
        let token_for_read = token.clone();
        let (read, read_body) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "GET",
                "/v1/snapshot",
                Some(&token_for_read),
                None,
            )
        })
        .await
        .expect("join");
        assert_eq!(read, 200, "the paired token reads the agent");
        assert!(serde_json::from_str::<serde_json::Value>(&read_body).is_ok());

        let address_string = address.to_string();
        let (rejected, _) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "GET",
                "/v1/snapshot",
                Some("not-the-token"),
                None,
            )
        })
        .await
        .expect("join");
        assert_eq!(rejected, 401, "a wrong token reads nothing");

        server.abort();
    }

    /// A pairing that asks for read only gets a token that cannot
    /// signal, from a code that would grant control, and the answer
    /// says so.
    #[tokio::test]
    async fn a_read_only_pairing_over_the_wire_cannot_control() {
        let inner = AgentState {
            enforce_auth: true,
            allow_control: true,
            ..AgentState::default()
        };
        let code = inner
            .auth
            .lock()
            .expect("auth")
            .start_pairing(
                "the hub".into(),
                auth::now_ms(),
                vec!["read".to_string(), "control".to_string()],
            )
            .expect("code");
        let state = Arc::new(inner);
        state.push(a_sample());
        let check = Arc::clone(&state);

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        let body = format!("{{\"code\": \"{code}\", \"read_only\": true}}");
        let (paired, pair_body) = tokio::task::spawn_blocking(move || {
            raw_request(address, "POST", "/v1/pair", None, Some(&body))
        })
        .await
        .expect("join");
        assert_eq!(paired, 200);
        let reply: serde_json::Value = serde_json::from_str(&pair_body).expect("pair body");
        assert_eq!(reply["rights"], serde_json::json!(["read"]));
        let token = reply["token"].as_str().expect("token").to_string();
        let auth = check.auth.lock().expect("auth");
        assert!(auth.check(&token));
        assert!(!auth.can_control(&token), "the hub's token may only read");
        drop(auth);

        server.abort();
    }

    /// Tokens can be listed and revoked over the wire by a token with
    /// the `manage` right, and a revoked token stops reading
    /// immediately.
    #[tokio::test]
    async fn tokens_can_be_listed_and_revoked_over_the_wire() {
        let inner = AgentState {
            enforce_auth: true,
            ..AgentState::default()
        };
        let code = inner
            .auth
            .lock()
            .expect("auth")
            .start_pairing(
                "the app".into(),
                auth::now_ms(),
                vec!["read".to_string(), "manage".to_string()],
            )
            .expect("code");
        let state = Arc::new(inner);
        state.push(a_sample());

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { super::serve_on(state, listener).await });

        let address_string = address.to_string();
        let pair_body_text = format!("{{\"code\": \"{code}\"}}");
        let (paired, pair_body) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "POST",
                "/v1/pair",
                None,
                Some(&pair_body_text),
            )
        })
        .await
        .expect("join");
        assert_eq!(paired, 200);
        let token: serde_json::Value = serde_json::from_str(&pair_body).expect("pair body");
        let token = token["token"].as_str().expect("token").to_string();

        let address_string = address.to_string();
        let token_for_list = token.clone();
        let (listed, list_body) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "GET",
                "/v1/tokens",
                Some(&token_for_list),
                None,
            )
        })
        .await
        .expect("join");
        assert_eq!(listed, 200);
        let list: serde_json::Value = serde_json::from_str(&list_body).expect("list body");
        assert_eq!(list["tokens"].as_array().expect("tokens").len(), 1);
        let id = list["tokens"][0]["id"].as_str().expect("id").to_string();

        let address_string = address.to_string();
        let token_for_read = token.clone();
        let (revoked, _) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "DELETE",
                &format!("/v1/tokens/{id}"),
                Some(&token_for_read),
                None,
            )
        })
        .await
        .expect("join");
        assert_eq!(revoked, 200);

        let address_string = address.to_string();
        let token_for_check = token.clone();
        let (after_revoke, _) = tokio::task::spawn_blocking(move || {
            raw_request(
                address_string.parse().expect("addr"),
                "GET",
                "/v1/snapshot",
                Some(&token_for_check),
                None,
            )
        })
        .await
        .expect("join");
        assert_eq!(after_revoke, 401, "a revoked token reads nothing");

        server.abort();
    }

    /// A test client that trusts exactly one certificate: the pin. This
    /// is the same check `ztop connect --tls` will make (decision 0039).
    struct Pinning {
        fingerprint: Vec<u8>,
        provider: Arc<rustls::crypto::CryptoProvider>,
    }

    impl std::fmt::Debug for Pinning {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("Pinning")
        }
    }

    impl rustls::client::danger::ServerCertVerifier for Pinning {
        fn verify_server_cert(
            &self,
            end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            use sha2::Digest;
            let hash = sha2::Sha256::digest(end_entity.as_ref());
            if hash.as_slice() == self.fingerprint.as_slice() {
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

    /// A raw HTTPS request from a test, over a pinned TLS connection.
    async fn tls_request(
        address: std::net::SocketAddr,
        fingerprint_hex: &str,
        path: &str,
    ) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let fingerprint: Vec<u8> = (0..fingerprint_hex.len() / 2)
            .map(|index| {
                u8::from_str_radix(&fingerprint_hex[index * 2..index * 2 + 2], 16)
                    .expect("hex digit")
            })
            .collect();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Pinning {
            fingerprint,
            provider: provider.clone(),
        };
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        let server_name =
            rustls::pki_types::ServerName::try_from("localhost".to_string()).expect("server name");
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tcp = tokio::net::TcpStream::connect(address).await.expect("tcp");
        // A rejected pin (or any failed handshake) reads as (0, ""): the
        // caller asserts on the status.
        let mut stream = match connector.connect(server_name, tcp).await {
            Ok(stream) => stream,
            Err(_) => return (0, String::new()),
        };

        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        stream.flush().await.expect("flush");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await.expect("read");
        let status: u16 = raw
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status line");
        let body = raw
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        (status, body)
    }

    /// An isolated material directory.
    fn a_material_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ztop-agent-tls-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// TLS serving: a fresh self-signed certificate, the printed pin,
    /// and a client that trusts exactly that pin can read the agent.
    #[tokio::test]
    async fn tls_serves_and_a_pinned_client_reads() {
        let dir = a_material_dir("serves");
        let material = tls::load_or_create(&dir).expect("material");
        assert!(material.fingerprint.starts_with("SHA256:"));
        let fingerprint_hex = material
            .fingerprint
            .strip_prefix("SHA256:")
            .expect("prefix")
            .to_string();
        assert_eq!(fingerprint_hex.len(), 64, "a SHA-256 pin is 64 hex chars");

        // The material is stable: a second load pins the same bytes.
        let again = tls::load_or_create(&dir).expect("material again");
        assert_eq!(again.fingerprint, material.fingerprint);

        // Enforced with no tokens at all: reads are refused.
        let inner = AgentState {
            enforce_auth: true,
            ..AgentState::default()
        };
        let state = Arc::new(inner);
        state.push(a_sample());

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server =
            tokio::spawn(async move { tls::serve_on_tls(state, listener, material.config).await });

        // Unauthenticated over TLS: /healthz answers, /v1/snapshot 401s.
        let address_string = address.to_string();
        let (status, _) = tls_request(
            address_string.parse().expect("addr"),
            &fingerprint_hex,
            "/healthz",
        )
        .await;
        assert_eq!(status, 200);
        let (status, _) = tls_request(
            address_string.parse().expect("addr"),
            &fingerprint_hex,
            "/v1/snapshot",
        )
        .await;
        assert_eq!(status, 401, "TLS means tokens are enforced");

        // A wrong pin cannot even complete the handshake. The first hex
        // character is replaced by a different one, so the pin always
        // differs (appending "00" rebuilt the real pin whenever its
        // tail was "00", about one run in 256).
        let flipped = if fingerprint_hex.starts_with('0') {
            "1"
        } else {
            "0"
        };
        let wrong_pin = format!("{flipped}{}", &fingerprint_hex[1..]);
        assert_ne!(wrong_pin, fingerprint_hex);
        let result = tls_request(
            address_string.parse().expect("addr"),
            &wrong_pin,
            "/healthz",
        )
        .await;
        assert_eq!(result.0, 0, "a mismatched pin kills the handshake");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ztop connect --tls` end to end: the protocol client speaks
    /// pinned TLS to the enforced agent, trades a pairing code for a
    /// token over the wire, and reads with it.
    #[tokio::test]
    async fn the_protocol_client_reads_a_tls_agent_and_pairs() {
        use ztop_core::collector::Collector as _;
        let dir = a_material_dir("client");
        let material = tls::load_or_create(&dir).expect("material");
        let pin = material.fingerprint.clone();

        let inner = AgentState {
            enforce_auth: true,
            ..AgentState::default()
        };
        let state = Arc::new(inner);
        state.push(a_sample());
        // A token from an earlier pairing stands in for the saved one.
        let saved_token = {
            let mut auth = state.auth.lock().expect("auth");
            let code = auth
                .start_pairing(
                    "earlier pairing".into(),
                    auth::now_ms(),
                    vec!["read".to_string()],
                )
                .expect("code");
            auth.pair(&code, auth::now_ms()).expect("pairs")
        };

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server_state = state.clone();
        let server =
            tokio::spawn(async move { tls::serve_on_tls(state, listener, material.config).await });
        let target = address.to_string();
        let state = server_state;

        // Without a token the reads come back as "pair first". The
        // collector is synchronous, so every call below runs on the
        // blocking pool: on the current-thread test runtime a blocking
        // client would starve the server task it talks to.
        let mut unpaired =
            ztop_core::client::RemoteCollector::tls(target.clone(), &pin, None).expect("collector");
        let error = tokio::task::spawn_blocking(move || unpaired.sample())
            .await
            .expect("join")
            .expect_err("401 without a token");
        assert!(
            error.to_string().contains("pair"),
            "the error says to pair: {error}"
        );

        // The pairing round trip runs over the same pinned TLS and
        // yields a token the agent accepts.
        let code = {
            let mut auth = state.auth.lock().expect("auth");
            auth.start_pairing(
                "pairing over the wire".into(),
                auth::now_ms(),
                vec!["read".to_string()],
            )
            .expect("code")
        };
        let code_target = target.clone();
        let code_pin = pin.clone();
        let wire_token = tokio::task::spawn_blocking(move || {
            ztop_core::client::pair_with(&code_target, &code_pin, &code)
        })
        .await
        .expect("join")
        .expect("pairs over TLS");
        assert!(!wire_token.is_empty());

        let mut with_saved =
            ztop_core::client::RemoteCollector::tls(target.clone(), &pin, Some(saved_token))
                .expect("collector");
        let sample = tokio::task::spawn_blocking(move || with_saved.sample())
            .await
            .expect("join")
            .expect("reads with the saved token");
        assert!(!sample.hostname.is_empty());

        let mut with_wire =
            ztop_core::client::RemoteCollector::tls(target.clone(), &pin, Some(wire_token))
                .expect("collector");
        tokio::task::spawn_blocking(move || with_wire.sample())
            .await
            .expect("join")
            .expect("reads with the wire token");

        // A one-byte wrong pin: the collector reports the certificate,
        // not the network. The first hex character is replaced by a
        // different one, so the wrong pin always differs (appending
        // could rebuild the real pin whenever the tail is "00").
        let flipped = if pin.as_bytes()["SHA256:".len()] == b'0' {
            "1"
        } else {
            "0"
        };
        let wrong_pin = format!("SHA256:{}{}", flipped, &pin["SHA256:".len() + 1..]);
        let mut impostor =
            ztop_core::client::RemoteCollector::tls(target.clone(), &wrong_pin, None)
                .expect("collector");
        let error = tokio::task::spawn_blocking(move || impostor.sample())
            .await
            .expect("join")
            .expect_err("a wrong pin is refused");
        assert!(
            error.to_string().contains("pin"),
            "the error says the pin mismatched: {error}"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
