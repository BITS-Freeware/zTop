// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pairing codes on demand, over a socket in the server's own state
//! directory (decision 0079).
//!
//! A service that printed a code at every start (`--pair`) put a live
//! code into a log on every restart, for whoever could read the log.
//! Instead a running agent or hub listens on `pair.sock` beside its
//! tokens, and `ztop pair` asks it for a code when the person wants to
//! pair a client. The state directory is 0700 and owned by the server's
//! user, and the server also checks that the peer runs as that user, so
//! only someone who could already read the tokens file can ask.
//!
//! One request per connection, one line each way: `pair` or
//! `pair manage` in, a JSON object out, `{"code", "fingerprint",
//! "valid_seconds"}` or `{"error"}`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The socket's file name inside the state directory.
pub const SOCKET_NAME: &str = "pair.sock";

/// How long one request may take, either side.
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);

/// The longest request line accepted.
const MAX_REQUEST: usize = 64;

/// Mints a code: `true` asks for the `manage` right as well. The error
/// text goes back to the person who asked.
pub type Issue = Arc<dyn Fn(bool) -> Result<String, String> + Send + Sync>;

/// The answer to a request, as `ztop pair` reads it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Offer {
    /// The pairing code.
    pub code: String,
    /// The server's TLS fingerprint, when it serves TLS.
    pub fingerprint: Option<String>,
    /// How long the code lives.
    pub valid_seconds: u64,
}

/// Where a server whose state lives in `dir` listens.
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join(SOCKET_NAME)
}

/// A server's pairing socket. A request that comes before
/// [`PairSocket::answer`] waits for it.
pub struct PairSocket {
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
}

#[cfg(unix)]
impl PairSocket {
    /// Open `dir/pair.sock`. One that another live server already answers
    /// on is left to it (`Ok(None)`); a stale one, left by a server that
    /// was killed, is replaced.
    pub fn open(dir: &Path) -> io::Result<Option<Self>> {
        use std::os::unix::fs::PermissionsExt;
        ztop_core::paths::create_private_dir(dir)?;
        let path = socket_path(dir);
        if path.exists() {
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return Ok(None);
            }
            std::fs::remove_file(&path)?;
        }
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Some(Self { listener }))
    }

    /// Answer requests with `issue`, in the background, for as long as
    /// the runtime runs.
    pub fn answer(self, issue: Issue, fingerprint: Option<String>) {
        tokio::spawn(async move {
            loop {
                let stream = match self.listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(error) => {
                        eprintln!("ztop: the pairing socket failed to accept: {error}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                let issue = issue.clone();
                let fingerprint = fingerprint.clone();
                tokio::spawn(async move {
                    let _ =
                        tokio::time::timeout(REQUEST_DEADLINE, answer(stream, issue, fingerprint))
                            .await;
                });
            }
        });
    }
}

#[cfg(not(unix))]
impl PairSocket {
    pub fn open(_dir: &Path) -> io::Result<Option<Self>> {
        Ok(None)
    }

    pub fn answer(self, _issue: Issue, _fingerprint: Option<String>) {}
}

/// Answer one request, from this user only.
#[cfg(unix)]
async fn answer(mut stream: tokio::net::UnixStream, issue: Issue, fingerprint: Option<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let me = unsafe { libc::geteuid() };
    match stream.peer_cred() {
        Ok(peer) if peer.uid() == me => {}
        _ => return,
    }
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() <= MAX_REQUEST {
        match stream.read(&mut byte).await {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            _ => break,
        }
    }
    let reply = match std::str::from_utf8(&line).map(str::trim) {
        Ok("pair") => offer(&issue, false, fingerprint),
        Ok("pair manage") => offer(&issue, true, fingerprint),
        _ => serde_json::json!({ "error": "unknown request: send `pair` or `pair manage`" }),
    };
    let mut text = reply.to_string();
    text.push('\n');
    let _ = stream.write_all(text.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn offer(issue: &Issue, manage: bool, fingerprint: Option<String>) -> serde_json::Value {
    match issue(manage) {
        Ok(code) => serde_json::json!(Offer {
            code,
            fingerprint,
            valid_seconds: crate::auth::PAIRING_TTL.as_secs(),
        }),
        Err(error) => serde_json::json!({ "error": error }),
    }
}

/// The code issuer for a server: read, plus control when
/// `allow_control`, plus manage when asked and `allow_manage`. `start`
/// starts a pairing with the given rights on the server's own auth.
pub fn issuer(
    start: impl Fn(Vec<String>) -> Result<String, crate::auth::AuthError> + Send + Sync + 'static,
    allow_control: bool,
    allow_manage: bool,
) -> Issue {
    Arc::new(move |manage| {
        if manage && !allow_manage {
            return Err(
                "this server was not started with --allow-manage, so its codes cannot grant token management"
                    .to_string(),
            );
        }
        let mut rights = vec!["read".to_string()];
        if allow_control {
            rights.push("control".to_string());
        }
        if manage {
            rights.push(crate::auth::RIGHT_MANAGE.to_string());
        }
        start(rights).map_err(|error| error.to_string())
    })
}

/// Start a pairing on `auth` with `rights`, labelled as `ztop pair`'s.
pub fn start_on(
    auth: &std::sync::Mutex<crate::auth::Auth>,
    rights: Vec<String>,
) -> Result<String, crate::auth::AuthError> {
    auth.lock().expect("auth").start_pairing(
        "pairing from ztop pair".to_string(),
        crate::auth::now_ms(),
        rights,
    )
}

/// Ask the server whose state lives in `dir` for a code: what
/// `ztop pair` runs. Blocking; for a command line, not a runtime.
#[cfg(unix)]
pub fn request(dir: &Path, manage: bool) -> Result<Offer, String> {
    use std::io::{BufRead, Read, Write};
    let path = socket_path(dir);
    let mut stream = std::os::unix::net::UnixStream::connect(&path).map_err(|error| {
        format!(
            "no running server answers on {}: {error}. Start it first (with --tls for a remote client)",
            path.display()
        )
    })?;
    stream
        .set_read_timeout(Some(REQUEST_DEADLINE))
        .and_then(|()| stream.set_write_timeout(Some(REQUEST_DEADLINE)))
        .map_err(|error| error.to_string())?;
    let line = if manage { "pair manage\n" } else { "pair\n" };
    stream
        .write_all(line.as_bytes())
        .map_err(|error| format!("asking for a code failed: {error}"))?;
    let mut answer = String::new();
    std::io::BufReader::new(stream.take(64 * 1024))
        .read_line(&mut answer)
        .map_err(|error| format!("reading the code failed: {error}"))?;
    let value: serde_json::Value = serde_json::from_str(&answer)
        .map_err(|_| "the server answered something other than a code".to_string())?;
    if let Some(error) = value["error"].as_str() {
        return Err(error.to_string());
    }
    serde_json::from_value(value)
        .map_err(|_| "the server answered no understandable code".to_string())
}

#[cfg(not(unix))]
pub fn request(_dir: &Path, _manage: bool) -> Result<Offer, String> {
    Err("on-demand pairing needs a Unix socket".to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn scratch(name: &str) -> PathBuf {
        // Short: a socket path has a length limit.
        let dir = std::env::temp_dir().join(format!("zps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn shared_auth() -> Arc<Mutex<crate::auth::Auth>> {
        Arc::new(Mutex::new(crate::auth::Auth::in_memory()))
    }

    /// `ztop pair` gets a working code from a running server, with the
    /// rights the server allows and nothing more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_running_server_hands_out_codes_on_request() {
        let dir = scratch("codes");
        let auth = shared_auth();
        let held = auth.clone();
        let issue = issuer(move |rights| start_on(&held, rights), false, false);
        let socket = PairSocket::open(&dir).expect("open").expect("ours");
        // A request that comes early waits for the server.
        let asked = dir.clone();
        let early = tokio::task::spawn_blocking(move || request(&asked, false));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!early.is_finished());
        socket.answer(issue, Some("SHA256:ab".to_string()));
        let offer = early.await.expect("join").expect("a code");
        assert_eq!(offer.fingerprint.as_deref(), Some("SHA256:ab"));
        assert_eq!(offer.valid_seconds, 300);
        let token = auth
            .lock()
            .expect("auth")
            .pair(&offer.code, crate::auth::now_ms())
            .expect("the code pairs");
        assert!(!auth.lock().expect("auth").can_control(&token));
        assert!(!auth.lock().expect("auth").can_manage(&token));

        let asked = dir.clone();
        let refused = tokio::task::spawn_blocking(move || request(&asked, true))
            .await
            .expect("join")
            .expect_err("manage is not allowed");
        assert!(refused.contains("--allow-manage"), "{refused}");

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(socket_path(&dir))
            .expect("socket")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "the socket is the owner's alone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A socket left by a killed server is replaced; one a live server
    /// answers on is left alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_socket_is_replaced_and_a_live_one_kept() {
        let dir = scratch("stale");
        ztop_core::paths::create_private_dir(&dir).expect("dir");
        drop(std::os::unix::net::UnixListener::bind(socket_path(&dir)).expect("stale"));
        let auth = shared_auth();
        let held = auth.clone();
        let issue = issuer(move |rights| start_on(&held, rights), true, true);
        let socket = PairSocket::open(&dir).expect("replaces the stale socket");
        socket.expect("ours").answer(issue, None);
        let second = PairSocket::open(&dir).expect("looks");
        assert!(second.is_none(), "a live one is kept");
        let asked = dir.clone();
        let offer = tokio::task::spawn_blocking(move || request(&asked, true))
            .await
            .expect("join")
            .expect("a manage code");
        let token = auth
            .lock()
            .expect("auth")
            .pair(&offer.code, crate::auth::now_ms())
            .expect("pairs");
        assert!(auth.lock().expect("auth").can_manage(&token));
        assert!(auth.lock().expect("auth").can_control(&token));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_server_is_a_clear_error() {
        let dir = scratch("none");
        let error = request(&dir, false).expect_err("nothing listens");
        assert!(error.contains("no running server"), "{error}");
    }
}
