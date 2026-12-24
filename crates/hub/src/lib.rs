// SPDX-License-Identifier: MIT OR Apache-2.0
//! The zTop hub: polls many agents and serves their history as one.
//!
//! A hub is a client of its agents and a server to its own clients
//! (decision 0003): it polls each configured agent on the agent's own
//! cadence, files every sample in SQLite (decision 0004) and serves
//! the agent protocol with one addition, a `host` selector, so a
//! client talks to the hub exactly as it talks to an agent and picks
//! the machine with `?host=`. `/v1/hosts` lists what the hub watches
//! and how fresh each one is; everything else keeps the agent's
//! shapes and status codes. Pairing and tokens are the hub's own
//! (a client pairs with the hub, not with every agent behind it);
//! the auth and TLS layers are the agent's, reused verbatim.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use ztop_agent::auth;
use ztop_core::collector::Collector;
use ztop_core::model::Sample;
use ztop_core::prometheus::Host;

/// How often the hub asks each agent for a sample. The agents sample
/// at the same cadence, so this keeps the hub's history one poll
/// behind the agents' rings at most.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// A sample fresher than this is `live`; past it the host is marked
/// unreachable in `/v1/hosts`. Same window the app's overview uses.
const FRESH_MS: u128 = 10_000;

/// Rows older than this are pruned: a day of 2-second samples per
/// agent is ~43k rows, comfortably small for SQLite.
const RETENTION_MS: u128 = 24 * 60 * 60 * 1000;

/// The longest history window one request may ask for, and the window
/// a request without `seconds` gets: an hour, the most the app reads.
/// Longer windows load every row into memory and serialize them in one
/// answer.
pub const MAX_HISTORY_SECONDS: u64 = 3600;

/// How often the retention prune runs.
const PRUNE_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How many history answers may be built or sent at once, the agent's
/// own bound (decision 0069); the rest are told to retry.
const HISTORY_READERS: usize = 2;

/// The largest sample the hub stores. A sample without its process
/// list is a few kilobytes even on a large machine; an agent that sends
/// far more is not stored, so one agent cannot fill the hub's disk.
pub const MAX_STORED_SAMPLE: usize = 1024 * 1024;

/// One watched agent, as the hub's config file names it:
/// `"target"` is `host:port`; `"pin"` (present = TLS, matching what
/// the agent printed) and `"token"` are optional for loopback agents
/// that serve plain HTTP unauthenticated.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct AgentConfig {
    pub name: String,
    pub target: String,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// The hub's agent list, loaded from a JSON file:
/// `{ "agents": [ ... ] }`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct HubConfig {
    pub agents: Vec<AgentConfig>,
}

impl HubConfig {
    /// Load and validate the config: names must be unique, every
    /// agent needs a target, and a pin must look like the agent's
    /// fingerprint (`SHA256:<64 hex>`).
    ///
    /// A config that holds agent tokens must be readable by its owner
    /// only: anyone who can read a token can read that agent (audit
    /// F-18).
    pub fn load(path: &Path) -> std::io::Result<HubConfig> {
        let text = std::fs::read_to_string(path)?;
        let config: HubConfig = serde_json::from_str(&text).map_err(|error| {
            std::io::Error::other(format!("{} is not a hub config: {error}", path.display()))
        })?;
        config.validate().map_err(std::io::Error::other)?;
        if config.agents.iter().any(|agent| agent.token.is_some()) {
            refuse_shared_secret_file(path)?;
        }
        Ok(config)
    }

    /// Validate an already-parsed config; exposed for tests.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for agent in &self.agents {
            if agent.name.is_empty() {
                return Err("an agent needs a name".into());
            }
            if agent.target.is_empty() {
                return Err(format!("agent {} needs a target", agent.name));
            }
            if !seen.insert(agent.name.as_str()) {
                return Err(format!("agent {} is listed twice", agent.name));
            }
            if let Some(pin) = &agent.pin
                && ztop_core::client::RemoteCollector::tls(agent.target.clone(), pin, None).is_err()
            {
                return Err(format!(
                    "agent {}: pin must look like what the agent prints: SHA256:<64 hex>",
                    agent.name
                ));
            }
        }
        Ok(())
    }
}

/// The SQLite history: the samples the hub polled, by host.
pub struct Store {
    pool: sqlx::SqlitePool,
}

impl Store {
    /// Open (creating if needed) the history file and run the
    /// embedded migrations. WAL keeps a poll and a reader from
    /// blocking each other.
    pub async fn open(path: &Path) -> Result<Store, sqlx::Error> {
        // The history holds every agent's samples: the directory is
        // 0700 and the database 0600 before SQLite opens it, and SQLite
        // gives its -wal and -shm files the database's mode (audit M6).
        if let Some(parent) = path.parent() {
            ztop_core::paths::create_private_dir(parent)?;
        }
        make_private_file(path)?;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Store { pool })
    }

    /// An in-memory store, for tests. One connection only: separate
    /// pooled connections each open their own empty in-memory
    /// database, which would hide the migrated schema from them.
    pub async fn in_memory() -> Result<Store, sqlx::Error> {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Store { pool })
    }

    /// File one sample under `host`: `ts_ms` is the agent's own
    /// timestamp, kept for reference, and `received_ms` the hub's clock
    /// when the poll answered, which every window and the retention
    /// prune go by.
    pub async fn insert(
        &self,
        host: &str,
        ts_ms: u64,
        received_ms: u64,
        payload: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO samples (host, ts_ms, received_ms, payload) VALUES (?, ?, ?, ?)")
            .bind(host)
            .bind(ts_ms as i64)
            .bind(received_ms as i64)
            .bind(payload)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The newest sample for `host` by the hub's clock, or `None`
    /// before the first poll. An agent whose clock stepped backward
    /// cannot pin an older sample as the latest.
    pub async fn latest(&self, host: &str) -> Result<Option<Sample>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT payload FROM samples WHERE host = ? ORDER BY received_ms DESC, id DESC LIMIT 1",
        )
        .bind(host)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|row| serde_json::from_str(&row.0).ok()))
    }

    /// Samples for `host` the hub received in the last `seconds`
    /// seconds, in the order it received them, the same shape the
    /// agent's history serves.
    pub async fn since(&self, host: &str, seconds: u64) -> Result<Vec<Sample>, sqlx::Error> {
        let from = now_ms().saturating_sub(seconds.saturating_mul(1000)) as i64;
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT payload FROM samples WHERE host = ? AND received_ms >= ? \
             ORDER BY received_ms ASC, id ASC",
        )
        .bind(host)
        .bind(from)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| serde_json::from_str(&row.0).ok())
            .collect())
    }

    /// The stored payloads for `host` from the last `seconds` seconds,
    /// oldest first, as the JSON text the hub wrote: a history answer
    /// splices them in without parsing every sample (audit F-17). With
    /// `points`, or when all of them would be too large for a client to
    /// read, only the last sample of each even stretch of time is read
    /// (decision 0088).
    pub async fn since_raw(
        &self,
        host: &str,
        seconds: u64,
        points: Option<usize>,
    ) -> Result<Vec<String>, sqlx::Error> {
        let from = now_ms().saturating_sub(seconds.saturating_mul(1000)) as i64;
        let (count, largest): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(MAX(LENGTH(CAST(payload AS BLOB))), 0) \
             FROM samples WHERE host = ? AND received_ms >= ?",
        )
        .bind(host)
        .bind(from)
        .fetch_one(&self.pool)
        .await?;
        let spacing = ztop_agent::spacing_ms(seconds, count as usize, points, largest as usize + 1);
        let rows: Vec<(String,)> = match spacing {
            None => {
                sqlx::query_as(
                    "SELECT payload FROM samples WHERE host = ? AND received_ms >= ? \
                     ORDER BY received_ms ASC, id ASC",
                )
                .bind(host)
                .bind(from)
                .fetch_all(&self.pool)
                .await?
            }
            Some(spacing) => {
                sqlx::query_as(
                    "SELECT payload FROM samples WHERE id IN ( \
                         SELECT MAX(id) FROM samples WHERE host = ? AND received_ms >= ? \
                         GROUP BY received_ms / ?) \
                     ORDER BY received_ms ASC, id ASC",
                )
                .bind(host)
                .bind(from)
                .bind(spacing as i64)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(|row| row.0).collect())
    }

    /// Delete rows older than `older_than_ms` milliseconds; the
    /// retention task's worker. The argument is an age relative to
    /// now, not a timestamp ([`HubState::prune_expired`] passes the
    /// retention window).
    pub async fn prune(&self, older_than_ms: u64) -> Result<(), sqlx::Error> {
        let cutoff = now_ms().saturating_sub(older_than_ms) as i64;
        sqlx::query("DELETE FROM samples WHERE received_ms < ?")
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// Refuse a file other users may read: it holds tokens.
fn refuse_shared_secret_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(std::io::Error::other(format!(
                "{} holds agent tokens but other users can read it (mode {mode:03o}): \
                 run chmod 600 on it, then revoke and re-pair any token that may have been read",
                path.display()
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Create `path` empty with mode 0600 if it is missing, and take group
/// and other access away if it exists with them.
fn make_private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o700))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Milliseconds since the Unix epoch; the timestamp every sample and
/// status carries.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One agent's polling state as `/v1/hosts` reports it.
#[derive(Debug, Clone, Default)]
pub struct AgentStatus {
    pub last_ok_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// The hub's shared state: config, history, its own auth and the
/// per-agent polling statuses.
pub struct HubState {
    pub config: HubConfig,
    pub store: Store,
    pub auth: Mutex<auth::Auth>,
    /// TLS serving flips this on, exactly as the agent does.
    pub enforce_auth: bool,
    pub statuses: Mutex<HashMap<String, AgentStatus>>,
    /// The newest polled sample per agent name, process list included.
    /// Stored history rows drop the list (it is most of each sample's
    /// size); a snapshot is served from here, and from the store only
    /// before the first poll since start.
    pub latest: Mutex<HashMap<String, Sample>>,
    /// History answers being built or sent; see [`HISTORY_READERS`].
    history_readers: Arc<tokio::sync::Semaphore>,
    /// Inserts that failed in a row, so a full disk or a locked
    /// database is logged once when it starts and once when it clears,
    /// not on every poll or never.
    insert_failures: Mutex<u64>,
}

impl HubState {
    /// Build a hub over an open store; the caller chooses the auth
    /// (memory for tests, the state dir for a real serve).
    pub fn new(
        config: HubConfig,
        store: Store,
        auth: auth::Auth,
        enforce_auth: bool,
    ) -> Arc<HubState> {
        let statuses = config
            .agents
            .iter()
            .map(|agent| (agent.name.clone(), AgentStatus::default()))
            .collect();
        Arc::new(HubState {
            config,
            store,
            auth: Mutex::new(auth),
            enforce_auth,
            statuses: Mutex::new(statuses),
            latest: Mutex::new(HashMap::new()),
            history_readers: Arc::new(tokio::sync::Semaphore::new(HISTORY_READERS)),
            insert_failures: Mutex::new(0),
        })
    }

    /// Poll every agent once: one sample each, statuses and history
    /// updated. A failing agent is marked unreachable and skipped,
    /// never fatal: the hub outlives any one agent.
    pub async fn poll_once(&self) {
        for agent in &self.config.agents {
            let result = poll_agent(agent).await;
            self.record(agent, result).await;
        }
    }

    /// File one poll's outcome: a sample goes to the store and marks
    /// the agent live, a failure marks it unreachable with the
    /// reason. The one seam both the tests and the pollers use. The
    /// status lock is taken after the await, never across it.
    async fn record(&self, agent: &AgentConfig, result: Result<Sample, String>) {
        match result {
            Ok(sample) => {
                // History keeps the trend, not the process table: the
                // list is most of a sample's size and only the latest
                // one is ever shown (the agent's ring does the same).
                let stored = Sample {
                    processes: Vec::new(),
                    ..sample.clone()
                };
                match serde_json::to_string(&stored) {
                    Ok(payload) if payload.len() > MAX_STORED_SAMPLE => self.note_insert(
                        &agent.name,
                        Err(format!(
                            "the sample is {} bytes, past the {MAX_STORED_SAMPLE}-byte limit",
                            payload.len()
                        )),
                    ),
                    Ok(payload) => {
                        let inserted = self
                            .store
                            .insert(&agent.name, stored.timestamp_ms, now_ms(), &payload)
                            .await
                            .map_err(|error| error.to_string());
                        self.note_insert(&agent.name, inserted);
                    }
                    Err(error) => self.note_insert(&agent.name, Err(error.to_string())),
                }
                self.latest
                    .lock()
                    .expect("latest")
                    .insert(agent.name.clone(), sample);
                let mut statuses = self.statuses.lock().expect("statuses");
                let status = statuses.entry(agent.name.clone()).or_default();
                status.last_ok_ms = Some(now_ms());
                status.last_error = None;
            }
            Err(error) => {
                let mut statuses = self.statuses.lock().expect("statuses");
                let status = statuses.entry(agent.name.clone()).or_default();
                status.last_error = Some(error);
            }
        }
    }

    /// Log a failed insert when failures start, and the count when they
    /// clear (audit F-18: they were discarded).
    fn note_insert(&self, agent: &str, outcome: Result<(), String>) {
        let mut failures = self.insert_failures.lock().expect("insert failures");
        match outcome {
            Ok(()) => {
                if *failures > 0 {
                    eprintln!(
                        "ztop-hub: storing history works again after {} failed insert(s)",
                        *failures
                    );
                    *failures = 0;
                }
            }
            Err(error) => {
                if *failures == 0 {
                    eprintln!("ztop-hub: storing a sample from {agent} failed: {error}");
                }
                *failures += 1;
            }
        }
    }

    /// Inserts that have failed since the last one that worked.
    pub fn failed_inserts(&self) -> u64 {
        *self.insert_failures.lock().expect("insert failures")
    }

    /// Delete history past the retention window: the retention task's
    /// one call, kept here so tests run exactly what the task runs.
    pub async fn prune_expired(&self) -> Result<(), sqlx::Error> {
        self.store.prune(RETENTION_MS as u64).await
    }

    /// The state string for `name` in `/v1/hosts`.
    fn state_of(&self, name: &str) -> &'static str {
        let statuses = self.statuses.lock().expect("statuses");
        match statuses.get(name).and_then(|status| status.last_ok_ms) {
            Some(ms) if (now_ms() as i128 - ms as i128).unsigned_abs() < FRESH_MS => "live",
            Some(_) => "unreachable",
            None => "pending",
        }
    }
}

/// One poll of one agent: a synchronous pinned client run on the
/// blocking pool (decision 0040's seam). Any failure — TLS, HTTP,
/// protocol — comes back as the reason the agent is unreachable.
async fn poll_agent(agent: &AgentConfig) -> Result<Sample, String> {
    let agent = agent.clone();
    tokio::task::spawn_blocking(move || {
        let mut collector = match &agent.pin {
            Some(pin) => ztop_core::client::RemoteCollector::tls(
                agent.target.clone(),
                pin,
                agent.token.clone(),
            )
            .map_err(|error| error.to_string())?,
            None => ztop_core::client::RemoteCollector::new(agent.target.clone()),
        };
        collector.sample().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("the poll task failed: {error}"))?
}

/// The versioned envelope every `/v1` payload travels in; the same
/// shape the agent serves.
#[derive(Debug, serde::Serialize)]
struct Envelope<T> {
    protocol: u32,
    #[serde(flatten)]
    body: T,
}

/// The `host` and `seconds` query parameters the hub's read routes
/// take. `host` is the config's name for the agent, not necessarily
/// the sample's hostname.
#[derive(Debug, Default, Deserialize)]
struct HostQuery {
    host: Option<String>,
    seconds: Option<u64>,
    /// The most history samples the client has a use for.
    points: Option<usize>,
    /// `1` asks for thread rows, which are left out otherwise, as the
    /// agent does (decision 0079).
    threads: Option<String>,
}

/// Build the hub's HTTP router over `state`.
pub fn router(state: Arc<HubState>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/v1/pair", post(pair))
        .route("/v1/hosts", get(hosts))
        .route("/v1/snapshot", get(snapshot))
        .route("/v1/history", get(history))
        .route("/v1/tokens", get(tokens_list))
        .route("/v1/tokens/{id}", delete(tokens_revoke))
        .route("/metrics", get(metrics))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            enforce_auth,
        ))
        .with_state(state)
}

/// The auth gate: when the hub is enforced (`enforce_auth`), every
/// `/v1` route except `/healthz` and `/v1/pair` needs a bearer token
/// the hub's auth knows. Plain loopback serving runs unauthenticated,
/// exactly as the agent does, and a web page's request goes no further.
async fn enforce_auth(
    State(state): State<Arc<HubState>>,
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    if let Some(refusal) =
        ztop_agent::serving::refuse_web_page(request.headers(), state.enforce_auth)
    {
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
            axum::http::StatusCode::UNAUTHORIZED,
            "pair first: POST /v1/pair with the hub's pairing code",
        )
            .into_response()
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "service": "ztop-hub",
        "protocol": ztop_core::client::PROTOCOL_VERSION,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// The body of `POST /v1/pair`: the hub's shown code, and whether the
/// client wants a token that may only read.
#[derive(Debug, Deserialize)]
struct PairBody {
    code: String,
    #[serde(default)]
    read_only: bool,
}

/// `POST /v1/pair`: trade the hub's pairing code for a hub token.
/// The response is the agent's shape; the token only opens the hub.
async fn pair(
    State(state): State<Arc<HubState>>,
    peer: Option<axum::Extension<ztop_agent::serving::Peer>>,
    Json(body): Json<PairBody>,
) -> Response {
    let mut auth = state.auth.lock().expect("auth");
    ztop_agent::pair_response_from(
        &mut auth,
        &body.code,
        "ztop-hub",
        peer.and_then(|peer| peer.0.0),
        body.read_only,
    )
}

/// `GET /v1/hosts`: what the hub watches, unreachable hosts last.
async fn hosts(State(state): State<Arc<HubState>>) -> Response {
    let mut hosts: Vec<serde_json::Value> = state
        .config
        .agents
        .iter()
        .map(|agent| {
            let status = state
                .statuses
                .lock()
                .expect("statuses")
                .get(&agent.name)
                .cloned()
                .unwrap_or_default();
            json!({
                "name": agent.name,
                "target": agent.target,
                "state": state.state_of(&agent.name),
                "last_ms": status.last_ok_ms,
                "error": status.last_error,
            })
        })
        .collect();
    hosts.sort_by_key(|host| {
        (
            host["state"].as_str().unwrap_or_default().to_string(),
            host["name"].as_str().unwrap_or_default().to_string(),
        )
    });
    Json(json!({
        "protocol": ztop_core::client::PROTOCOL_VERSION,
        "hosts": hosts,
    }))
    .into_response()
}

/// `GET /v1/snapshot?host=name`: the agent's latest sample through
/// the hub. Unknown host is 404, known host with no poll yet is 503,
/// both with the agent's wording.
async fn snapshot(State(state): State<Arc<HubState>>, query: Query<HostQuery>) -> Response {
    // No selector means the first agent: a client that does not know
    // about fleets (the TUI's connect) gets exactly what it would
    // have gotten from one agent.
    let host = query.host.as_deref().map(str::to_owned);
    let host = match host {
        Some(host) => host,
        None => match state.config.agents.first() {
            Some(agent) => agent.name.clone(),
            None => {
                return (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "the hub watches no agents: add some to agents.json",
                )
                    .into_response();
            }
        },
    };
    if !state.config.agents.iter().any(|agent| agent.name == host) {
        return (
            axum::http::StatusCode::NOT_FOUND,
            format!("no agent named {host}: GET /v1/hosts lists them"),
        )
            .into_response();
    }
    let in_memory = state.latest.lock().expect("latest").get(&host).cloned();
    let latest = match in_memory {
        Some(sample) => Ok(Some(sample)),
        None => state.store.latest(&host).await,
    };
    let threads = matches!(query.threads.as_deref(), Some("1" | "true"));
    match latest {
        Ok(Some(sample)) => Json(Envelope {
            protocol: ztop_core::client::PROTOCOL_VERSION,
            body: json!({ "sample": *ztop_agent::for_client(sample, threads) }),
        })
        .into_response(),
        Ok(None) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "no sample yet: the hub has not polled this agent",
        )
            .into_response(),
        Err(error) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("history read failed: {error}"),
        )
            .into_response(),
    }
}

/// `GET /metrics`: every machine's latest sample for a Prometheus
/// scraper, under the names the hub's config gives them (decision 0091).
/// A machine that stopped answering reports only that it is down.
async fn metrics(State(state): State<Arc<HubState>>) -> Response {
    let names: Vec<(&str, bool)> = state
        .config
        .agents
        .iter()
        .map(|agent| (agent.name.as_str(), state.state_of(&agent.name) == "live"))
        .collect();
    let latest = state.latest.lock().expect("latest");
    let hosts: Vec<Host> = names
        .into_iter()
        .map(|(name, live)| Host {
            name,
            sample: latest.get(name).filter(|_| live),
        })
        .collect();
    ztop_agent::metrics_response(&hosts)
}

/// `GET /v1/history?host=name&seconds=N&points=M`: the hub's stored
/// samples for that host, oldest first, thinned as the agent does it.
async fn history(State(state): State<Arc<HubState>>, query: Query<HostQuery>) -> Response {
    let Some(host) = query.host.as_deref() else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            "which host: add ?host=name (GET /v1/hosts lists them)",
        )
            .into_response();
    };
    if !state.config.agents.iter().any(|agent| agent.name == host) {
        return (
            axum::http::StatusCode::NOT_FOUND,
            format!("no agent named {host}: GET /v1/hosts lists them"),
        )
            .into_response();
    }
    let seconds = query
        .seconds
        .unwrap_or(MAX_HISTORY_SECONDS)
        .min(MAX_HISTORY_SECONDS);
    let Ok(slot) = state.history_readers.clone().try_acquire_owned() else {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "1")],
            "busy: other history answers are being built, retry in a second",
        )
            .into_response();
    };
    let payloads = match state.store.since_raw(host, seconds, query.points).await {
        Ok(payloads) => payloads,
        Err(error) => {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("history read failed: {error}"),
            )
                .into_response();
        }
    };
    match tokio::task::spawn_blocking(move || splice_history(seconds, &payloads)).await {
        Ok(bytes) => (
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            ztop_agent::serving::held_body(bytes, slot),
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "history answer failed to build",
        )
            .into_response(),
    }
}

/// The history envelope with the stored payloads spliced in as they
/// are. Each is checked to be one JSON value (without building it), so
/// a damaged row is skipped, as before, rather than breaking the
/// answer.
fn splice_history(seconds: u64, payloads: &[String]) -> Vec<u8> {
    let mut out = format!(
        "{{\"protocol\":{},\"seconds\":{seconds},\"samples\":[",
        ztop_core::client::PROTOCOL_VERSION
    )
    .into_bytes();
    let mut first = true;
    for payload in payloads {
        if serde_json::from_str::<serde::de::IgnoredAny>(payload).is_err() {
            continue;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        out.extend_from_slice(payload.as_bytes());
    }
    out.extend_from_slice(b"]}");
    out
}

/// `GET /v1/tokens`: the hub's accepted clients, oldest first.
async fn tokens_list(
    State(state): State<Arc<HubState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let auth = state.auth.lock().expect("auth");
    if let Some(refusal) = ztop_agent::refuse_unless_manager(&auth, &headers) {
        return refusal;
    }
    let tokens = auth.list();
    Json(json!({
        "protocol": ztop_core::client::PROTOCOL_VERSION,
        "tokens": tokens,
    }))
    .into_response()
}

/// `DELETE /v1/tokens/{id}`: revoke a hub token.
async fn tokens_revoke(
    State(state): State<Arc<HubState>>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let mut auth = state.auth.lock().expect("auth");
    if let Some(refusal) = ztop_agent::refuse_unless_manager(&auth, &headers) {
        return refusal;
    }
    let revoked = auth.revoke(&id);
    if revoked {
        Json(json!({
            "protocol": ztop_core::client::PROTOCOL_VERSION,
            "revoked": id,
        }))
        .into_response()
    } else {
        (axum::http::StatusCode::NOT_FOUND, "no such token").into_response()
    }
}

/// The hub's bind rules: loopback needs no TLS, anything wider does
/// — the same rule as the agent, the hub being the wider door.
fn bind_rules(bind: std::net::IpAddr, tls: bool) -> Result<(), String> {
    let loopback = match bind {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    };
    if loopback || tls {
        Ok(())
    } else {
        Err(format!(
            "binding {bind} exposes the hub beyond this machine: pass --tls"
        ))
    }
}

/// Serve the hub: load the config and history, start the pollers and
/// answer clients until the process is stopped. With `pair`, print a
/// pairing code for clients. With `tls`, serve HTTPS with the same
/// self-signed certificate scheme as the agent and enforce tokens.
/// With `pair_on_request`, `ztop pair --hub` run as this user asks the
/// running hub for a code (decision 0079).
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    bind: std::net::IpAddr,
    port: u16,
    agents_path: &Path,
    db_path: &Path,
    pair: bool,
    allow_manage: bool,
    tls: bool,
    pair_on_request: bool,
) -> std::io::Result<()> {
    bind_rules(bind, tls).map_err(std::io::Error::other)?;
    let config = HubConfig::load(agents_path)?;
    let store = Store::open(db_path)
        .await
        .map_err(|error| std::io::Error::other(format!("opening the history failed: {error}")))?;
    let mut auth = match ztop_core::paths::state_dir() {
        Some(dir) => {
            auth::Auth::at(dir.join("hub").join("tokens.json")).map_err(std::io::Error::other)?
        }
        None => auth::Auth::in_memory(),
    };
    if pair {
        let mut rights = vec!["read".to_string()];
        if allow_manage {
            rights.push(auth::RIGHT_MANAGE.to_string());
        }
        match auth.start_pairing(
            "pairing from the command line".into(),
            auth::now_ms(),
            rights,
        ) {
            Ok(code) => ztop_agent::notice::announce_pairing_code(
                &code,
                "ztop-hub",
                ztop_core::paths::state_dir()
                    .map(|dir| dir.join("hub"))
                    .as_deref(),
            ),
            Err(error) => eprintln!("ztop-hub: pairing is unavailable: {error}"),
        }
    }
    let watching = config.agents.len();
    let state = HubState::new(config, store, auth, tls);
    spawn_pollers(state.clone());
    // Hub tokens only read: the hub has no control to grant.
    let issue = pair_on_request.then(|| {
        let held = state.clone();
        ztop_agent::pair_socket::issuer(
            move |rights| ztop_agent::pair_socket::start_on(&held.auth, rights),
            false,
            allow_manage,
        )
    });
    let (listener, config) = ztop_agent::startup::Startup {
        server: "ztop-hub",
        pair_command: "ztop pair --hub",
        bind,
        port,
        dir: ztop_core::paths::state_dir().map(|dir| dir.join("hub")),
        tls,
        banner: Some(format!(
            "ztop-hub: watching {watching} agent(s) on {bind}:{port}"
        )),
        issue,
    }
    .open()?;
    ztop_agent::serving::serve(listener, config, router(state)).await
}

/// Start one poller per agent plus the retention prune. Each poller
/// owns its agent's config; a slow or dead agent delays only its own
/// history, never the others'.
fn spawn_pollers(state: Arc<HubState>) {
    for agent in state.config.agents.clone() {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                let result = poll_agent(&agent).await;
                state.record(&agent, result).await;
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        });
    }
    let prune_state = state.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = prune_state.prune_expired().await {
                eprintln!("ztop-hub: the retention prune failed: {error}");
            }
            tokio::time::sleep(PRUNE_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use ztop_core::model::{AppleSilicon, Cpu, CpuTimes, Memory, Metric, Sensors, Unit};

    /// A minimal sample the way collectors build them, with the
    /// host's name and a distinctive load stamped in.
    fn a_sample(hostname: &str, ts_ms: u64, load: f64) -> Sample {
        Sample {
            timestamp_ms: ts_ms,
            hostname: hostname.to_string(),
            system: String::new(),
            threads: Metric::unavailable(Unit::Count),
            kernel_threads: Metric::unavailable(Unit::Count),
            cpu: Cpu {
                cores: vec![CpuTimes::default()],
                busy_percent: vec![load],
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
            load_avg: [load, load, load],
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

    fn two_agents() -> HubConfig {
        serde_json::from_str(
            r#"{"agents":[
            {"name":"host-a","target":"127.0.0.1:7151"},
            {"name":"host-b","target":"127.0.0.1:7152"}
        ]}"#,
        )
        .expect("config")
    }

    async fn hub_with(config: HubConfig, enforce: bool) -> Arc<HubState> {
        let store = Store::in_memory().await.expect("store");
        HubState::new(config, store, auth::Auth::in_memory(), enforce)
    }

    /// A hub state reassembled around a fresh store, for tests that
    /// seed history by hand.
    fn reseed(state: &Arc<HubState>, store: Store) -> Arc<HubState> {
        Arc::new(HubState {
            config: state.config.clone(),
            store,
            auth: Mutex::new(auth::Auth::in_memory()),
            enforce_auth: false,
            statuses: Mutex::new(HashMap::new()),
            latest: Mutex::new(HashMap::new()),
            history_readers: Arc::new(tokio::sync::Semaphore::new(HISTORY_READERS)),
            insert_failures: Mutex::new(0),
        })
    }

    async fn get(router: Router, uri: &str) -> axum::response::Response {
        router
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response")
    }

    async fn text(response: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn config_rejects_duplicates_bad_targets_and_bad_pins() {
        assert!(HubConfig::load(Path::new("/nonexistent/hub.json")).is_err());
        let dup: HubConfig = serde_json::from_str(
            r#"{"agents":[{"name":"x","target":"a:1"},{"name":"x","target":"b:2"}]}"#,
        )
        .expect("parses");
        assert!(dup.validate().is_err());
        let no_target: HubConfig =
            serde_json::from_str(r#"{"agents":[{"name":"x","target":""}]}"#).expect("parses");
        assert!(no_target.validate().is_err());
        let pin: HubConfig = serde_json::from_str(
            r#"{"agents":[{"name":"x","target":"a:1","pin":"SHA256:short"}]}"#,
        )
        .expect("parses");
        assert!(pin.validate().is_err());
        let good: HubConfig = serde_json::from_str(
            r#"{"agents":[{"name":"x","target":"a:1","pin":"SHA256:00aa11bb22cc33dd44ee55ff66aa77bb88cc99dd00ee11ff22aa33bb44cc55dd"}]}"#,
        )
        .expect("parses");
        assert!(good.validate().is_ok());
    }

    /// Regression (audit M6): the history database was created with the
    /// default umask while holding every agent's samples.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_history_file_and_its_directory_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ztop-hub-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("hub").join("history.db");
        let store = Store::open(&db).await.expect("opens");
        store.insert("host-a", 1, 1, "{}").await.expect("insert");
        let mode =
            |path: &Path| std::fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join("hub")), 0o700);
        for entry in std::fs::read_dir(dir.join("hub")).expect("list") {
            let path = entry.expect("entry").path();
            assert_eq!(mode(&path) & 0o077, 0, "{}", path.display());
        }
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn store_round_trips_and_prunes() {
        let store = Store::in_memory().await.expect("store");
        let base = now_ms();
        for (age, load) in [(3000u64, 1.0), (2000, 2.0)] {
            let sample = a_sample("host-a", base - age, load);
            store
                .insert(
                    "host-a",
                    base - age,
                    base - age,
                    &serde_json::to_string(&sample).unwrap(),
                )
                .await
                .expect("insert");
        }
        let b = a_sample("host-b", base - 3000, 3.0);
        store
            .insert(
                "host-b",
                base - 3000,
                base - 3000,
                &serde_json::to_string(&b).unwrap(),
            )
            .await
            .expect("insert");
        assert_eq!(
            store
                .latest("host-a")
                .await
                .expect("latest")
                .map(|s| s.timestamp_ms),
            Some(base - 2000)
        );
        assert_eq!(store.latest("ghost").await.expect("latest"), None);
        assert_eq!(store.since("host-a", 1000).await.expect("since").len(), 2);
        store.prune(2500).await.expect("prune");
        assert_eq!(
            store.since("host-a", u64::MAX).await.expect("since").len(),
            1
        );
        assert_eq!(
            store.since("host-b", u64::MAX).await.expect("since").len(),
            0
        );
    }

    /// Regression: the retention task passed an absolute cutoff
    /// (`now - 24h`) to `prune`, which expects an age and subtracted it
    /// from now again, so the cutoff landed a day after 1970 and
    /// nothing was ever deleted. The unit test above passed an age and
    /// never saw it. This goes through the exact call the task makes.
    #[tokio::test]
    async fn the_retention_task_deletes_rows_past_the_window() {
        let state = hub_with(two_agents(), false).await;
        let now = now_ms();
        let three_days = 3 * 24 * 60 * 60 * 1000;
        for ts in [now - three_days, now - 1000] {
            let sample = a_sample("host-a", ts, 1.0);
            state
                .store
                .insert("host-a", ts, ts, &serde_json::to_string(&sample).unwrap())
                .await
                .expect("insert");
        }
        state.prune_expired().await.expect("prune");
        let left = state.store.since("host-a", u64::MAX).await.expect("since");
        assert_eq!(left.len(), 1, "the 3-day-old row must be gone");
        assert_eq!(left[0].timestamp_ms, now - 1000);
    }

    /// Regression (audit M4): rows were filed, windowed and pruned by
    /// the agent's timestamp but compared with the hub's clock, so an
    /// agent with a skewed clock got wrong windows, and one stepped
    /// backward pinned a stale "latest".
    #[tokio::test]
    async fn windows_and_latest_follow_the_hubs_clock_not_the_agents() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        let day = 24 * 60 * 60 * 1000;
        // An agent a day behind: by its own clock this sample is a day
        // old, but the hub just received it.
        state
            .record(&agent, Ok(a_sample("host-a", now_ms() - day, 1.0)))
            .await;
        let recent = state.store.since("host-a", 60).await.expect("since");
        assert_eq!(recent.len(), 1, "a just-received sample is in the window");
        state.prune_expired().await.expect("prune");
        assert_eq!(
            state.store.since("host-a", 60).await.expect("since").len(),
            1,
            "retention does not delete what arrived a moment ago"
        );
        // The agent's clock steps back another day; the newer poll
        // must still be the latest.
        state
            .record(&agent, Ok(a_sample("host-a", now_ms() - 2 * day, 2.0)))
            .await;
        let latest = state.store.latest("host-a").await.expect("latest");
        assert_eq!(latest.map(|sample| sample.load_avg[0]), Some(2.0));
    }

    fn a_process(pid: u32) -> ztop_core::model::Process {
        ztop_core::model::Process {
            pid,
            parent: None,
            user: "alice".to_string(),
            state: "S".to_string(),
            name: format!("worker-{pid}"),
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
            io: ztop_core::model::ProcessIo::default(),
            container: None,
        }
    }

    /// Regression: each polled sample was stored verbatim, process
    /// list included (66 KB for a 142-process host, about 2.9 GB per
    /// agent per day). Stored rows now drop the list; the latest
    /// sample keeps it, so a snapshot through the hub still shows
    /// processes.
    #[tokio::test]
    async fn stored_history_drops_process_lists_but_the_snapshot_keeps_them() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        let mut sample = a_sample("host-a", now_ms(), 1.0);
        sample.processes = (100..110).map(a_process).collect();
        state.record(&agent, Ok(sample)).await;
        let stored = state.store.since("host-a", 60).await.expect("since");
        assert_eq!(stored.len(), 1);
        assert!(
            stored[0].processes.is_empty(),
            "history rows keep no process list"
        );
        let response = get(router(state), "/v1/snapshot?host=host-a").await;
        assert_eq!(response.status(), StatusCode::OK);
        let value: serde_json::Value = serde_json::from_str(&text(response).await).expect("json");
        assert_eq!(
            value["sample"]["processes"].as_array().map(Vec::len),
            Some(10)
        );
    }

    /// `GET /v1/history` with no `seconds` loaded every stored row into
    /// memory. The window is capped at an hour, the most the app asks
    /// for, and the answer says which window it served.
    #[tokio::test]
    async fn history_windows_are_capped() {
        let state = hub_with(two_agents(), false).await;
        let now = now_ms();
        for ts in [now - 2 * 60 * 60 * 1000, now - 1000] {
            let sample = a_sample("host-a", ts, 1.0);
            state
                .store
                .insert("host-a", ts, ts, &serde_json::to_string(&sample).unwrap())
                .await
                .expect("insert");
        }
        for uri in [
            "/v1/history?host=host-a",
            "/v1/history?host=host-a&seconds=999999",
        ] {
            let response = get(router(state.clone()), uri).await;
            assert_eq!(response.status(), StatusCode::OK);
            let value: serde_json::Value =
                serde_json::from_str(&text(response).await).expect("json");
            assert_eq!(value["seconds"], MAX_HISTORY_SECONDS, "{uri}");
            assert_eq!(value["samples"].as_array().map(Vec::len), Some(1), "{uri}");
        }
    }

    #[tokio::test]
    async fn snapshot_defaults_to_the_first_agent_and_knows_the_fleet() {
        let state = hub_with(two_agents(), false).await;
        // No selector: the first agent, before any poll — the exact
        // answer one agent would have given.
        let response = get(router(state.clone()), "/v1/snapshot").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = text(response).await;
        assert!(body.contains("no sample yet"), "{body}");
        let response = get(router(state.clone()), "/v1/snapshot?host=ghost").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = text(response).await;
        assert!(body.contains("no agent named ghost"), "{body}");
    }

    #[tokio::test]
    async fn snapshot_serves_the_polled_sample() {
        let state = hub_with(two_agents(), false).await;
        let store = Store::in_memory().await.expect("store");
        let sample = a_sample("host-a", now_ms(), 42.0);
        store
            .insert(
                "host-a",
                sample.timestamp_ms,
                sample.timestamp_ms,
                &serde_json::to_string(&sample).unwrap(),
            )
            .await
            .expect("insert");
        let state = reseed(&state, store);
        let response = get(router(state), "/v1/snapshot?host=host-a").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["protocol"], ztop_core::client::PROTOCOL_VERSION);
        assert_eq!(value["sample"]["hostname"], "host-a");
        assert_eq!(value["sample"]["load_avg"][0], 42.0);
    }

    /// Regression: as for the agent, a page whose name points at
    /// 127.0.0.1 could read a hub on plain loopback (decision 0087).
    #[tokio::test]
    async fn a_web_page_cannot_read_a_loopback_hub() {
        let state = hub_with(two_agents(), false).await;
        for (header, value, expected) in [
            ("host", "127.0.0.1:7101", StatusCode::OK),
            ("host", "example.com:7101", StatusCode::MISDIRECTED_REQUEST),
            ("origin", "https://example.com", StatusCode::FORBIDDEN),
        ] {
            let request = Request::builder()
                .uri("/v1/hosts")
                .header(header, value)
                .body(Body::empty())
                .expect("request");
            let response = router(state.clone())
                .oneshot(request)
                .await
                .expect("response");
            assert_eq!(response.status(), expected, "{header}: {value}");
        }
    }

    #[tokio::test]
    async fn metrics_cover_the_fleet_and_drop_a_machine_that_went_quiet() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        state
            .record(&agent, Ok(a_sample("its-own-name", now_ms(), 1.5)))
            .await;
        let load = "ztop_load_average{host=\"host-a\",window=\"1m\"} 1.5\n";
        let body = text(get(router(state.clone()), "/metrics").await).await;
        assert!(body.contains("ztop_host_up{host=\"host-a\"} 1\n"), "{body}");
        assert!(body.contains("ztop_host_up{host=\"host-b\"} 0\n"), "{body}");
        assert!(body.contains(load) && !body.contains("its-own-name"));
        // Long after its last answer, the old readings are gone.
        state
            .statuses
            .lock()
            .expect("statuses")
            .get_mut("host-a")
            .expect("host-a")
            .last_ok_ms = Some(now_ms() - 10 * FRESH_MS as u64);
        let body = text(get(router(state), "/metrics").await).await;
        assert!(body.contains("ztop_host_up{host=\"host-a\"} 0\n"), "{body}");
        assert!(!body.contains("ztop_load_average"), "{body}");
    }

    #[tokio::test]
    async fn snapshot_says_no_sample_yet_before_the_first_poll() {
        let state = hub_with(two_agents(), false).await;
        let response = get(router(state), "/v1/snapshot?host=host-b").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// Regression (audit F-17): hub history had no bound on answers in
    /// flight. Two may be built or sent at once; a third is told to
    /// retry until one has been read.
    #[tokio::test]
    async fn history_answers_in_flight_are_bounded() {
        let state = hub_with(two_agents(), false).await;
        let sample = a_sample("host-a", now_ms(), 1.0);
        state
            .store
            .insert(
                "host-a",
                sample.timestamp_ms,
                now_ms(),
                &serde_json::to_string(&sample).unwrap(),
            )
            .await
            .expect("insert");
        let mut unread = Vec::new();
        for _ in 0..HISTORY_READERS {
            let response = get(router(state.clone()), "/v1/history?host=host-a").await;
            assert_eq!(response.status(), StatusCode::OK);
            unread.push(response);
        }
        let busy = get(router(state.clone()), "/v1/history?host=host-a").await;
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = text(unread.remove(0)).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["samples"][0]["hostname"], "host-a");
        let after = get(router(state), "/v1/history?host=host-a").await;
        assert_eq!(after.status(), StatusCode::OK);
    }

    /// Regression: an hour of large samples was read into memory whole
    /// and sent in one answer that no client accepts (decision 0088).
    #[tokio::test]
    async fn a_history_answer_is_thinned_to_what_a_client_reads() {
        let state = hub_with(two_agents(), false).await;
        let now = now_ms();
        let filler = "x".repeat(400 * 1024);
        for index in 0..100u64 {
            let payload = format!(r#"{{"at":{index},"filler":"{filler}"}}"#);
            state
                .store
                .insert("host-a", 0, now - 200_000 + index * 2_000, &payload)
                .await
                .expect("insert");
        }
        let answer = |query: &'static str| {
            let router = router(state.clone());
            async move {
                let body = text(get(router, query).await).await;
                let value: serde_json::Value = serde_json::from_str(&body).expect("json");
                let at: Vec<u64> = value["samples"]
                    .as_array()
                    .expect("samples")
                    .iter()
                    .map(|sample| sample["at"].as_u64().expect("at"))
                    .collect();
                (body.len(), at)
            }
        };
        let (bytes, at) = answer("/v1/history?host=host-a&seconds=300").await;
        assert!(
            bytes <= ztop_core::client::MAX_HISTORY_BYTES,
            "{bytes} bytes"
        );
        assert!(at.len() > 30, "{at:?}");
        assert!(at.is_sorted());
        assert_eq!(at.last(), Some(&99), "the newest sample is always sent");

        let (_, at) = answer("/v1/history?host=host-a&seconds=300&points=10").await;
        assert!((6..=10).contains(&at.len()), "{at:?}");
        assert_eq!(at.last(), Some(&99));
    }

    /// Stored payloads are spliced into the answer as they are; a row
    /// that is not one JSON value is skipped, as parsing skipped it.
    #[test]
    fn history_splices_stored_payloads_and_skips_damaged_ones() {
        let payloads = vec![
            r#"{"a":1}"#.to_string(),
            "{broken".to_string(),
            r#"{"b":[2,3]}"#.to_string(),
        ];
        let bytes = splice_history(60, &payloads);
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            value,
            serde_json::json!({"protocol": 1, "seconds": 60, "samples": [{"a": 1}, {"b": [2, 3]}]})
        );
        let empty: serde_json::Value =
            serde_json::from_slice(&splice_history(5, &[])).expect("json");
        assert_eq!(empty["samples"], serde_json::json!([]));
    }

    /// Regression (audit F-18): insert errors were discarded, so a full
    /// disk lost history silently. They are counted (and logged when
    /// they start), and an oversized sample is not stored.
    #[tokio::test]
    async fn failed_and_oversized_inserts_are_counted_not_dropped_silently() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        let mut huge = a_sample("host-a", now_ms(), 1.0);
        huge.system = "x".repeat(MAX_STORED_SAMPLE + 1);
        state.record(&agent, Ok(huge)).await;
        assert_eq!(state.failed_inserts(), 1);
        assert!(
            state
                .store
                .since("host-a", 60)
                .await
                .expect("read")
                .is_empty()
        );
        sqlx::query("DROP TABLE samples")
            .execute(&state.store.pool)
            .await
            .expect("drop");
        state
            .record(&agent, Ok(a_sample("host-a", now_ms(), 1.0)))
            .await;
        assert_eq!(state.failed_inserts(), 2);
    }

    /// Regression (audit F-18): an agents file with tokens was loaded
    /// whatever its mode. One other users can read is refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_config_with_tokens_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ztop-hub-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let with_token = dir.join("with-token.json");
        std::fs::write(
            &with_token,
            r#"{"agents":[{"name":"a","target":"host-a:7100","token":"t"}]}"#,
        )
        .expect("write");
        let without = dir.join("without.json");
        std::fs::write(
            &without,
            r#"{"agents":[{"name":"a","target":"127.0.0.1:7100"}]}"#,
        )
        .expect("write");
        for path in [&with_token, &without] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        let refused = HubConfig::load(&with_token).expect_err("a shared file with tokens");
        assert!(refused.to_string().contains("chmod 600"), "{refused}");
        assert!(
            HubConfig::load(&without).is_ok(),
            "no tokens, nothing to hide"
        );
        std::fs::set_permissions(&with_token, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
        assert!(HubConfig::load(&with_token).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Thread rows from an agent that still sends them are left out of
    /// the hub's snapshot unless asked for (audit F-03).
    #[tokio::test]
    async fn the_snapshot_leaves_out_thread_rows_unless_asked() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        let mut sample = a_sample("host-a", now_ms(), 1.0);
        let mut thread = a_process(11);
        thread.is_thread = true;
        sample.processes = vec![a_process(10), thread];
        state.record(&agent, Ok(sample)).await;
        let count = |body: String| -> usize {
            let value: serde_json::Value = serde_json::from_str(&body).expect("json");
            value["sample"]["processes"].as_array().expect("rows").len()
        };
        let plain = text(get(router(state.clone()), "/v1/snapshot?host=host-a").await).await;
        assert_eq!(count(plain), 1);
        let asked = text(get(router(state), "/v1/snapshot?host=host-a&threads=1").await).await;
        assert_eq!(count(asked), 2);
    }

    #[tokio::test]
    async fn history_serves_the_stored_window() {
        let state = hub_with(two_agents(), false).await;
        let base = now_ms();
        for (offset, load) in [(3000u64, 1.0), (2000, 2.0), (500, 3.0)] {
            let sample = a_sample("host-a", base - offset, load);
            state
                .store
                .insert(
                    "host-a",
                    sample.timestamp_ms,
                    sample.timestamp_ms,
                    &serde_json::to_string(&sample).unwrap(),
                )
                .await
                .expect("insert");
        }
        let response = get(router(state.clone()), "/v1/history?host=host-a&seconds=1").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["seconds"], 1);
        assert_eq!(value["samples"].as_array().expect("samples").len(), 1);
        let response = get(router(state.clone()), "/v1/history?host=host-a").await;
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["samples"].as_array().expect("samples").len(), 3);
    }

    #[tokio::test]
    async fn hosts_lists_the_fleet_with_states() {
        let state = hub_with(two_agents(), false).await;
        state.statuses.lock().expect("statuses").insert(
            "host-a".into(),
            AgentStatus {
                last_ok_ms: Some(now_ms()),
                last_error: None,
            },
        );
        state.statuses.lock().expect("statuses").insert(
            "host-b".into(),
            AgentStatus {
                last_ok_ms: None,
                last_error: Some("unreachable".into()),
            },
        );
        let response = get(router(state), "/v1/hosts").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        let hosts = value["hosts"].as_array().expect("hosts");
        assert_eq!(hosts.len(), 2);
        let a = hosts
            .iter()
            .find(|h| h["name"] == "host-a")
            .expect("host-a");
        let b = hosts
            .iter()
            .find(|h| h["name"] == "host-b")
            .expect("host-b");
        assert_eq!(a["state"], "live");
        assert_eq!(b["state"], "pending");
        assert_eq!(b["error"], "unreachable");
    }

    #[tokio::test]
    async fn enforced_hub_rejects_unpaired_reads_and_pairs() {
        let state = hub_with(two_agents(), true).await;
        let response = get(router(state.clone()), "/v1/hosts").await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = get(router(state.clone()), "/healthz").await;
        assert_eq!(response.status(), StatusCode::OK);
        // Pair with the hub's own code, then read with the token.
        let code = state
            .auth
            .lock()
            .expect("auth")
            .start_pairing("tests".into(), auth::now_ms(), vec!["read".into()])
            .expect("code");
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/pair")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"code":"{code}"}}"#)))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        let token = value["token"].as_str().expect("token").to_string();
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/v1/hosts")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// Regression: the hub copied the agent's token routes behind the
    /// read check, so a read-only token (or anyone on an unenforced
    /// loopback hub) could list and revoke every token. Only a token
    /// with the `manage` right may.
    #[tokio::test]
    async fn only_a_manage_token_lists_or_revokes_hub_tokens() {
        for enforced in [true, false] {
            let state = hub_with(two_agents(), enforced).await;
            let mut tokens = Vec::new();
            for rights in [
                vec!["read".to_string()],
                vec!["read".to_string(), "manage".to_string()],
            ] {
                let mut auth = state.auth.lock().expect("auth");
                let code = auth
                    .start_pairing("tests".into(), auth::now_ms(), rights)
                    .expect("code");
                tokens.push(auth.pair(&code, auth::now_ms()).expect("token"));
            }
            let (reader, manager) = (tokens[0].clone(), tokens[1].clone());
            let request = |method: &str, uri: &str, token: Option<&str>| {
                let mut builder = Request::builder().method(method).uri(uri);
                if let Some(token) = token {
                    builder = builder.header("authorization", format!("Bearer {token}"));
                }
                builder.body(Body::empty()).expect("request")
            };
            for token in [None, Some(reader.as_str())] {
                let response = router(state.clone())
                    .oneshot(request("GET", "/v1/tokens", token))
                    .await
                    .expect("response");
                assert!(
                    matches!(
                        response.status(),
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                    ),
                    "enforced={enforced}: list answered {}",
                    response.status()
                );
            }
            let response = router(state.clone())
                .oneshot(request("GET", "/v1/tokens", Some(&manager)))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK);
            let value: serde_json::Value =
                serde_json::from_str(&text(response).await).expect("json");
            let id = value["tokens"]
                .as_array()
                .expect("tokens")
                .iter()
                .find(|record| record["rights"].as_array().is_some_and(|r| r.len() == 1))
                .expect("the reader's record")["id"]
                .as_str()
                .expect("id")
                .to_string();
            let response = router(state.clone())
                .oneshot(request(
                    "DELETE",
                    &format!("/v1/tokens/{id}"),
                    Some(&reader),
                ))
                .await
                .expect("response");
            assert!(matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ));
            let response = router(state.clone())
                .oneshot(request(
                    "DELETE",
                    &format!("/v1/tokens/{id}"),
                    Some(&manager),
                ))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!state.auth.lock().expect("auth").check(&reader));
        }
    }

    /// End to end: two real agent servers (in-process, synthetic
    /// samples), a hub polling both over real HTTP, and a client
    /// reading through the hub — snapshot, history, hosts, and a dead
    /// agent that leaves the rest of the fleet standing.
    #[tokio::test]
    async fn the_hub_polls_two_agents_and_serves_the_fleet() {
        // Two real agent states with fresh samples, each on its own
        // ephemeral loopback port.
        let mut ports = Vec::new();
        for hostname in ["host-a", "host-b"] {
            let agent_state = std::sync::Arc::new(ztop_agent::AgentState::default());
            agent_state.push(a_sample(hostname, now_ms(), 7.0));
            agent_state.push(a_sample(hostname, now_ms() + 1000, 8.0));
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind");
            let port = listener.local_addr().expect("addr").port();
            ports.push(port);
            tokio::spawn(ztop_agent::serve_on(agent_state, listener));
        }
        // The hub watches both.
        let config: HubConfig = serde_json::from_value(json!({
            "agents": [
                {"name": "host-a", "target": format!("127.0.0.1:{}", ports[0])},
                {"name": "host-b", "target": format!("127.0.0.1:{}", ports[1])},
            ]
        }))
        .expect("config");
        config.validate().expect("valid");
        let store = Store::in_memory().await.expect("store");
        let state = HubState::new(config, store, auth::Auth::in_memory(), false);
        state.poll_once().await;
        let fleet = router(state.clone());
        // Snapshots through the hub carry each agent's own sample.
        for hostname in ["host-a", "host-b"] {
            let response = get(fleet.clone(), &format!("/v1/snapshot?host={hostname}")).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = text(response).await;
            let value: serde_json::Value = serde_json::from_str(&body).expect("json");
            assert_eq!(value["sample"]["hostname"], hostname);
            assert_eq!(value["sample"]["load_avg"][0], 8.0);
        }
        // History accumulated from the polls.
        let response = get(fleet.clone(), "/v1/history?host=host-a&seconds=60").await;
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["samples"].as_array().expect("samples").len(), 1);
        // The fleet listing shows both live.
        let response = get(fleet.clone(), "/v1/hosts").await;
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        for host in value["hosts"].as_array().expect("hosts") {
            assert_eq!(host["state"], "live", "{host}");
        }
        // A dead agent: point one name at a port nobody listens on.
        let dead: HubConfig = serde_json::from_value(json!({
            "agents": [
                {"name": "host-a", "target": format!("127.0.0.1:{}", ports[0])},
                {"name": "host-b", "target": "127.0.0.1:1"},
            ]
        }))
        .expect("config");
        let store = Store::in_memory().await.expect("store");
        let dead_state = HubState::new(dead, store, auth::Auth::in_memory(), false);
        dead_state.poll_once().await;
        let dead_router = router(dead_state.clone());
        let response = get(dead_router.clone(), "/v1/hosts").await;
        let body = text(response).await;
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        let hosts = value["hosts"].as_array().expect("hosts");
        let a = hosts
            .iter()
            .find(|h| h["name"] == "host-a")
            .expect("host-a");
        let b = hosts
            .iter()
            .find(|h| h["name"] == "host-b")
            .expect("host-b");
        assert_eq!(a["state"], "live");
        assert_eq!(b["state"], "pending");
        assert!(b["error"].as_str().is_some_and(|e| !e.is_empty()));
        // The live agent still reads fine while the dead one 503s.
        let response = get(dead_router.clone(), "/v1/snapshot?host=host-a").await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = get(dead_router, "/v1/snapshot?host=host-b").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn only_loopback_goes_without_tls() {
        for (bind, tls, allowed) in [
            ("127.0.0.1", false, true),
            ("::1", false, true),
            ("0.0.0.0", false, false),
            ("::", false, false),
            ("0.0.0.0", true, true),
        ] {
            let verdict = bind_rules(bind.parse().expect("an address"), tls);
            assert_eq!(verdict.is_ok(), allowed, "{bind} with tls {tls}");
        }
    }

    /// Requests that cannot be answered say what to ask for instead.
    #[tokio::test]
    async fn unanswerable_requests_say_why() {
        let state = hub_with(two_agents(), false).await;
        for (path, status, hint) in [
            ("/v1/history", StatusCode::BAD_REQUEST, "?host=name"),
            (
                "/v1/history?host=nobody",
                StatusCode::NOT_FOUND,
                "/v1/hosts",
            ),
            (
                "/v1/snapshot?host=nobody",
                StatusCode::NOT_FOUND,
                "/v1/hosts",
            ),
        ] {
            let response = get(router(state.clone()), path).await;
            assert_eq!(response.status(), status, "{path}");
            let answer = text(response).await;
            assert!(answer.contains(hint), "{path}: {answer}");
        }
        let empty = hub_with(HubConfig { agents: Vec::new() }, false).await;
        let response = get(router(empty), "/v1/snapshot").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(text(response).await.contains("agents.json"));
    }

    /// A store that stops working is a 500 for readers and a counted
    /// failure for the pollers, and the count clears when it works again.
    #[tokio::test]
    async fn a_broken_store_is_reported_and_recovers() {
        let state = hub_with(two_agents(), false).await;
        let agent = state.config.agents[0].clone();
        sqlx::query("ALTER TABLE samples RENAME TO aside")
            .execute(&state.store.pool)
            .await
            .expect("rename");
        let sample = a_sample("host-a", now_ms(), 1.0);
        state.record(&agent, Ok(sample.clone())).await;
        assert_eq!(state.failed_inserts(), 1);
        let response = get(router(state.clone()), "/v1/history?host=host-a").await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        // The newest sample does not come from the store.
        let response = get(router(state.clone()), "/v1/snapshot?host=host-a").await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = get(router(state.clone()), "/v1/snapshot?host=host-b").await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        sqlx::query("ALTER TABLE aside RENAME TO samples")
            .execute(&state.store.pool)
            .await
            .expect("rename");
        state.record(&agent, Ok(sample)).await;
        assert_eq!(state.failed_inserts(), 0);
    }
}
