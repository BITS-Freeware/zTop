// SPDX-License-Identifier: MIT OR Apache-2.0
//! The one accept loop the agent and the hub serve through, over plain
//! TCP or TLS (decision 0064). A server that answers a network has to
//! survive the network: a failed accept is logged and retried, never
//! fatal; a peer that opens a connection and then goes quiet is
//! dropped at a deadline, whether it stalls in the TLS handshake, in
//! the request head, or in the request body; and the number of
//! connections served at once is capped, so a flood waits in the
//! kernel's backlog instead of exhausting file descriptors.
//!
//! Only HTTP/1.1 is spoken. Every zTop client sends HTTP/1.1, TLS
//! offers no ALPN, and leaving out HTTP/2 also leaves out the
//! protocol sniff that read from a connection with no deadline.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The deadlines and the connection caps one server runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// A TLS handshake must finish within this.
    pub handshake: Duration,
    /// A request head must arrive in full within this, counted from
    /// when the server starts waiting for it, so an idle keep-alive
    /// connection closes at the same deadline.
    pub headers: Duration,
    /// A request, body included, must be answered within this. A
    /// WebSocket answers at once (the upgrade), so a stream is not
    /// cut by it.
    pub request: Duration,
    /// A write the peer leaves unread for this long ends the
    /// connection: a peer that sends requests and never reads the
    /// answers, or a WebSocket client that stops reading, cannot hold
    /// its slot (decision 0079).
    pub write: Duration,
    /// How many connections are served at once.
    pub connections: usize,
    /// How many of those one peer may hold: an IPv4 address, or an
    /// IPv6 /64, the block one host usually gets. A connection past it
    /// is closed at once instead of waiting for a slot.
    pub per_peer: usize,
}

impl Limits {
    /// What `serve` uses. zTop clients send one short request per
    /// connection, so ten seconds is generous for any honest peer, and
    /// the apps hold a handful of connections each, well under the
    /// per-peer cap.
    pub const DEFAULT: Limits = Limits {
        handshake: Duration::from_secs(10),
        headers: Duration::from_secs(10),
        request: Duration::from_secs(30),
        write: Duration::from_secs(30),
        connections: 256,
        per_peer: 32,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

/// The address a request came from, as a request extension. `None`
/// when the transport has no address (the tests' in-memory streams).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer(pub Option<IpAddr>);

/// The first wait after a failed accept, doubled on every failure in
/// a row up to `MAX_ACCEPT_BACKOFF`. Running out of file descriptors
/// is the usual cause, and it clears as connections close.
const FIRST_ACCEPT_BACKOFF: Duration = Duration::from_millis(50);
const MAX_ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// How often a refused connection is logged: a peer at its cap may
/// open hundreds a second, and the log should say so once, not
/// hundreds of times.
const REFUSAL_LOG_EVERY: Duration = Duration::from_secs(60);

/// An address held for a server that is still getting ready. A taken
/// port stops the server before it writes anything, and a client is
/// refused until [`HeldPort::listen`]: once the port answers, the
/// certificate is in place and `ztop pair` has someone to ask.
pub struct HeldPort(tokio::net::TcpSocket);

impl HeldPort {
    pub fn take(bind: IpAddr, port: u16) -> io::Result<Self> {
        let socket = match bind {
            IpAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
            IpAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
        };
        // A restarted server takes its port back at once, as
        // `TcpListener::bind` lets it. On Windows the option would let
        // two servers share the port.
        #[cfg(not(windows))]
        socket.set_reuseaddr(true)?;
        socket.bind((bind, port).into())?;
        Ok(Self(socket))
    }

    /// Start taking connections.
    pub fn listen(self) -> io::Result<tokio::net::TcpListener> {
        self.0.listen(1024)
    }
}

/// Serve `router` on `listener` under the default limits, over TLS
/// when `tls` is given. Returns only if the listener can no longer be
/// read at all, which a `TcpListener` never reports.
pub async fn serve(
    listener: tokio::net::TcpListener,
    tls: Option<rustls::ServerConfig>,
    router: Router,
) -> io::Result<()> {
    serve_with(listener, tls, router, Limits::DEFAULT).await
}

/// `serve` under explicit limits.
pub async fn serve_with(
    listener: tokio::net::TcpListener,
    tls: Option<rustls::ServerConfig>,
    router: Router,
    limits: Limits,
) -> io::Result<()> {
    serve_accepted(listener, tls, router, limits).await
}

/// Where connections come from: a listener in service, a channel of
/// in-memory streams in the tests. `None` means no more will come.
/// Each stream comes with its peer's address when it has one.
pub(crate) trait Incoming {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    fn next(
        &mut self,
    ) -> impl Future<Output = Option<io::Result<(Self::Stream, Option<IpAddr>)>>> + Send;
}

impl Incoming for tokio::net::TcpListener {
    type Stream = tokio::net::TcpStream;

    async fn next(&mut self) -> Option<io::Result<(Self::Stream, Option<IpAddr>)>> {
        Some(
            self.accept()
                .await
                .map(|(stream, address)| (stream, Some(address.ip()))),
        )
    }
}

/// Refuse a request that a web page made (decision 0087). No zTop client
/// runs in a browser, so a request whose `Origin` is not the server
/// itself is another site's page. A server that asks for no token, which
/// only listens on loopback, also refuses a `Host` that is not a loopback
/// name or address: that is what a page sends once its own name has been
/// pointed at this machine. `None` lets the request through; a request
/// with neither header did not come from a browser.
pub fn refuse_web_page(headers: &HeaderMap, asks_for_token: bool) -> Option<Response> {
    let host = headers.get(HOST).and_then(|host| host.to_str().ok());
    let own_origin = headers.get_all(ORIGIN).iter().all(|origin| {
        let authority = origin
            .to_str()
            .ok()
            .and_then(|origin| origin.split_once("://"))
            .map(|(_, authority)| authority);
        authority
            .zip(host)
            .is_some_and(|(authority, host)| authority.eq_ignore_ascii_case(host))
    });
    if !own_origin {
        return Some((StatusCode::FORBIDDEN, "zTop does not answer web pages").into_response());
    }
    let addressed_here = asks_for_token
        || headers
            .get_all(HOST)
            .iter()
            .all(|host| host.to_str().is_ok_and(names_loopback));
    if !addressed_here {
        return Some(
            (
                StatusCode::MISDIRECTED_REQUEST,
                "without --tls this server answers only requests for 127.0.0.1, [::1] or localhost",
            )
                .into_response(),
        );
    }
    None
}

/// Whether `authority`, a `Host` header's `name[:port]`, is this
/// machine's loopback: `localhost`, or a loopback address.
fn names_loopback(authority: &str) -> bool {
    let name = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<IpAddr>()
            .is_ok_and(|address| address.to_canonical().is_loopback())
}

/// The address one peer is counted as: an IPv4 address as it is (an
/// IPv4-mapped IPv6 address as its IPv4 one), an IPv6 address as the
/// /64 it sits in, the block one host usually gets. The per-peer
/// connection cap and the pairing guess spacing both count this way.
pub fn peer_block(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let mut octets = v6.octets();
                octets[8..].fill(0);
                IpAddr::V6(octets.into())
            }
        },
    }
}

/// The key the per-peer cap counts under; see [`peer_block`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PeerKey(IpAddr);

impl PeerKey {
    fn of(address: IpAddr) -> PeerKey {
        PeerKey(peer_block(address))
    }
}

/// Connections held per peer, shared by the accept loop and the
/// connection tasks.
#[derive(Default)]
struct PeerCounts {
    held: Mutex<HashMap<PeerKey, usize>>,
}

/// One connection's place in its peer's count; dropping it gives the
/// place back.
struct PeerPlace {
    counts: Arc<PeerCounts>,
    key: PeerKey,
}

impl PeerCounts {
    /// Take a place for `key`, or `None` when the peer already holds
    /// `cap` connections.
    fn take(counts: &Arc<PeerCounts>, key: PeerKey, cap: usize) -> Option<PeerPlace> {
        let mut held = counts.held.lock().expect("peer counts");
        let count = held.entry(key).or_insert(0);
        if *count >= cap.max(1) {
            return None;
        }
        *count += 1;
        Some(PeerPlace {
            counts: counts.clone(),
            key,
        })
    }
}

impl Drop for PeerPlace {
    fn drop(&mut self) {
        let mut held = self.counts.held.lock().expect("peer counts");
        if let Some(count) = held.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.key);
            }
        }
    }
}

/// The accept loop itself. A slot is taken before each accept, so at
/// the cap the loop stops accepting until a connection ends. A peer at
/// its own cap has the new connection closed at once, so one address
/// cannot take every slot.
pub(crate) async fn serve_accepted<I: Incoming + Send>(
    mut incoming: I,
    tls: Option<rustls::ServerConfig>,
    router: Router,
    limits: Limits,
) -> io::Result<()> {
    let acceptor = tls.map(|config| tokio_rustls::TlsAcceptor::from(Arc::new(config)));
    let router = router.layer(middleware::from_fn_with_state(
        limits.request,
        answer_within,
    ));
    let slots = Arc::new(Semaphore::new(limits.connections.max(1)));
    let peers = Arc::new(PeerCounts::default());
    let mut backoff: Option<Duration> = None;
    let mut last_refusal_log: Option<Instant> = None;
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return Ok(());
        };
        let (stream, address) = match incoming.next().await {
            None => return Ok(()),
            Some(Ok(accepted)) => {
                if backoff.take().is_some() {
                    eprintln!("ztop: accepting connections again");
                }
                accepted
            }
            Some(Err(error)) => {
                let wait = match backoff {
                    None => {
                        eprintln!("ztop: accepting a connection failed: {error}; retrying");
                        FIRST_ACCEPT_BACKOFF
                    }
                    Some(previous) => (previous * 2).min(MAX_ACCEPT_BACKOFF),
                };
                backoff = Some(wait);
                drop(slot);
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        let place = match address {
            None => None,
            Some(address) => {
                match PeerCounts::take(&peers, PeerKey::of(address), limits.per_peer) {
                    Some(place) => Some(place),
                    None => {
                        if last_refusal_log.is_none_or(|at| at.elapsed() >= REFUSAL_LOG_EVERY) {
                            eprintln!(
                                "ztop: {address} holds {} connections, the most one peer may; closing its new ones",
                                limits.per_peer
                            );
                            last_refusal_log = Some(Instant::now());
                        }
                        // Dropping the stream closes it, and the slot
                        // goes back with it.
                        continue;
                    }
                }
            }
        };
        let acceptor = acceptor.clone();
        let router = router.clone();
        tokio::spawn(async move {
            // Held for the life of the connection: their drop frees
            // the slot and the peer's place.
            let _slot = slot;
            let _place = place;
            // Every write, TLS included, must make progress.
            let stream = Progressing::new(stream, limits.write);
            let router = router.layer(Extension(Peer(address)));
            match acceptor {
                None => serve_connection(stream, router, limits).await,
                Some(acceptor) => {
                    let handshake =
                        tokio::time::timeout(limits.handshake, acceptor.accept(stream)).await;
                    if let Ok(Ok(stream)) = handshake {
                        serve_connection(stream, router, limits).await;
                    }
                }
            }
        });
    }
}

/// HTTP/1.1 on one connection, with the header deadline armed. Ends
/// when the peer closes, a deadline passes, or a WebSocket upgrade
/// hands the connection to its handler.
async fn serve_connection<S>(stream: S, router: Router, limits: Limits)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper_util::service::TowerToHyperService::new(router);
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(limits.headers)
        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

/// Answer a request within the limit, or with 408: the body is read
/// inside the handler, so this is what stops a peer that drips one.
async fn answer_within(State(limit): State<Duration>, request: Request, next: Next) -> Response {
    match tokio::time::timeout(limit, next.run(request)).await {
        Ok(response) => response,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

/// A stream whose writes must make progress. A write, flush or
/// shutdown that stays pending for `limit` fails with `TimedOut`,
/// which ends the connection: hyper stops reading while an answer is
/// unwritten, so without this a peer that never reads held its slot
/// forever. Reads pass through untouched; the header and request
/// deadlines cover them.
struct Progressing<S> {
    inner: S,
    limit: Duration,
    /// Armed when a write first stays pending, disarmed by any write
    /// that completes.
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S> Progressing<S> {
    fn new(inner: S, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            stalled: None,
        }
    }

    /// The inner write finished: the peer is reading.
    fn progressed<T>(&mut self, result: io::Result<T>) -> Poll<io::Result<T>> {
        self.stalled = None;
        Poll::Ready(result)
    }

    /// The inner write is pending: wait, but no longer than `limit`
    /// from when it first stalled.
    fn pending<T>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<T>> {
        let limit = self.limit;
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match stalled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the peer stopped reading",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Progressing<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Progressing<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(result) => this.progressed(result),
            Poll::Pending => this.pending(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write_vectored(cx, bufs) {
            Poll::Ready(result) => this.progressed(result),
            Poll::Pending => this.pending(cx),
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_flush(cx) {
            Poll::Ready(result) => this.progressed(result),
            Poll::Pending => this.pending(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_shutdown(cx) {
            Poll::Ready(result) => this.progressed(result),
            Poll::Pending => this.pending(cx),
        }
    }
}

/// The size of each frame a [`held_body`] hands to hyper.
const HELD_BODY_FRAME: usize = 64 * 1024;

/// A response body that keeps `permit` until hyper has taken its last
/// frame, which for a large body is after most of it has been written:
/// hyper asks for the next frame only once its write buffer has room.
/// A limit on answers being built then also limits answers waiting on
/// a slow reader, whose memory they pin (decision 0079).
pub fn held_body(bytes: Vec<u8>, permit: OwnedSemaphorePermit) -> axum::body::Body {
    axum::body::Body::new(HeldBody {
        rest: Bytes::from(bytes),
        permit: Some(permit),
    })
}

struct HeldBody {
    rest: Bytes,
    permit: Option<OwnedSemaphorePermit>,
}

impl hyper::body::Body for HeldBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if this.rest.is_empty() {
            this.permit = None;
            return Poll::Ready(None);
        }
        let take = this.rest.len().min(HELD_BODY_FRAME);
        Poll::Ready(Some(Ok(hyper::body::Frame::data(this.rest.split_to(take)))))
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        hyper::body::SizeHint::with_exact(self.rest.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::sync::mpsc;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                name.parse::<axum::http::HeaderName>().expect("a name"),
                value.parse().expect("a value"),
            );
        }
        headers
    }

    fn refusal(pairs: &[(&str, &str)], asks_for_token: bool) -> Option<StatusCode> {
        refuse_web_page(&headers(pairs), asks_for_token).map(|response| response.status())
    }

    /// Regression: the port took connections while the server was still
    /// writing its certificate.
    #[tokio::test]
    async fn a_held_port_refuses_until_the_server_is_ready() {
        for bind in ["127.0.0.1", "::1"] {
            let bind: IpAddr = bind.parse().expect("an address");
            // A machine without IPv6 has no `::1` to hold.
            let Ok(held) = HeldPort::take(bind, 0) else {
                assert!(bind.is_ipv6());
                continue;
            };
            let address = held.0.local_addr().expect("an address");
            let early = tokio::net::TcpStream::connect(address).await;
            assert_eq!(
                early.expect_err("not yet").kind(),
                io::ErrorKind::ConnectionRefused
            );
            let _listener = held.listen().expect("listening");
            tokio::net::TcpStream::connect(address)
                .await
                .expect("an answer");
            // A second server finds out before it has done anything.
            let taken = HeldPort::take(bind, address.port()).map(|_| ());
            assert_eq!(taken.expect_err("taken").kind(), io::ErrorKind::AddrInUse);
        }
    }

    #[test]
    fn clients_are_answered_and_web_pages_are_not() {
        for host in [
            "127.0.0.1:7100",
            "127.8.9.10",
            "localhost:7100",
            "LOCALHOST",
            "[::1]:7100",
            "[::ffff:127.0.0.1]:7100",
        ] {
            assert_eq!(refusal(&[("host", host)], false), None, "{host}");
            let origin = format!("http://{host}");
            assert_eq!(
                refusal(&[("host", host), ("origin", &origin)], false),
                None,
                "a client library may name the server as its own origin"
            );
        }
        // Not HTTP/1.1 and not a browser: nothing to judge by.
        assert_eq!(refusal(&[], false), None);

        // Another site's page, a sandboxed page, and a page served from
        // another port of this machine.
        for origin in [
            "https://example.com",
            "null",
            "http://127.0.0.1:3000",
            "http://localhost:7100",
        ] {
            for asks_for_token in [false, true] {
                assert_eq!(
                    refusal(
                        &[("host", "127.0.0.1:7100"), ("origin", origin)],
                        asks_for_token
                    ),
                    Some(StatusCode::FORBIDDEN),
                    "{origin}"
                );
            }
        }
    }

    #[test]
    fn a_server_without_tokens_answers_only_loopback_names() {
        for host in [
            "example.com:7100",
            "localhost.example.com",
            "127.0.0.1.example.com:7100",
            "0.0.0.0:7100",
            "192.0.2.1:7100",
            "[2001:db8::1]:7100",
            "",
        ] {
            let origin = format!("http://{host}");
            let expected = Some(StatusCode::MISDIRECTED_REQUEST);
            assert_eq!(refusal(&[("host", host)], false), expected, "{host}");
            assert_eq!(
                refusal(&[("host", host), ("origin", &origin)], false),
                expected,
                "{host}"
            );
            // With tokens, a client may use any name that reaches it.
            assert_eq!(refusal(&[("host", host)], true), None, "{host}");
        }
        assert_eq!(
            refusal(&[("host", "localhost"), ("host", "example.com")], false),
            Some(StatusCode::MISDIRECTED_REQUEST)
        );
    }

    type Accepted = io::Result<(DuplexStream, Option<IpAddr>)>;

    impl Incoming for mpsc::UnboundedReceiver<Accepted> {
        type Stream = DuplexStream;

        async fn next(&mut self) -> Option<Accepted> {
            self.recv().await
        }
    }

    /// The body `/big` answers with: far more than a small in-memory
    /// pipe holds, so a peer that never reads leaves the write pending.
    const BIG: usize = 256 * 1024;

    fn a_router() -> Router {
        Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route("/echo", post(|body: String| async move { body }))
            .route("/big", get(|| async { "x".repeat(BIG) }))
            .route(
                "/peer",
                get(|Extension(peer): Extension<Peer>| async move { format!("{:?}", peer.0) }),
            )
    }

    /// Short deadlines, so a test that waits for one waits briefly.
    fn tight() -> Limits {
        Limits {
            handshake: Duration::from_millis(200),
            headers: Duration::from_millis(200),
            request: Duration::from_millis(300),
            write: Duration::from_millis(300),
            connections: 8,
            per_peer: 8,
        }
    }

    type Sender = mpsc::UnboundedSender<Accepted>;

    fn a_server(tls: Option<rustls::ServerConfig>, limits: Limits) -> Sender {
        a_server_of(a_router(), tls, limits)
    }

    fn a_server_of(router: Router, tls: Option<rustls::ServerConfig>, limits: Limits) -> Sender {
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(serve_accepted(receiver, tls, router, limits));
        sender
    }

    /// Hand the server a fresh connection and return the client's end.
    fn connect(sender: &Sender) -> DuplexStream {
        connect_from(sender, None)
    }

    /// `connect` from a given peer address.
    fn connect_from(sender: &Sender, address: Option<IpAddr>) -> DuplexStream {
        let (client, server) = tokio::io::duplex(4 * 1024);
        sender.send(Ok((server, address))).expect("server running");
        client
    }

    const GET_HEALTHZ: &[u8] = b"GET /healthz HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n";

    /// Everything the server sends until it closes, or `None` when it
    /// is still holding the connection open after `within`.
    async fn read_until_closed(client: &mut DuplexStream, within: Duration) -> Option<String> {
        let mut raw = Vec::new();
        match tokio::time::timeout(within, client.read_to_end(&mut raw)).await {
            Ok(_) => Some(String::from_utf8_lossy(&raw).into_owned()),
            Err(_) => None,
        }
    }

    /// A failed accept (out of file descriptors, a connection reset
    /// before it was taken) used to end the whole server. Now it is
    /// retried, and the next connection is served.
    #[tokio::test]
    async fn the_server_keeps_accepting_after_an_accept_error() {
        let sender = a_server(None, tight());
        sender
            .send(Err(io::Error::other("too many open files")))
            .expect("server running");
        let mut client = connect(&sender);
        client.write_all(GET_HEALTHZ).await.expect("write");
        let answer = read_until_closed(&mut client, Duration::from_secs(5))
            .await
            .expect("answered after the failed accept");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    /// A peer that connects and sends nothing is dropped at the
    /// header deadline instead of holding the connection forever.
    #[tokio::test]
    async fn a_silent_client_is_dropped() {
        let sender = a_server(None, tight());
        let mut client = connect(&sender);
        let answer = read_until_closed(&mut client, Duration::from_secs(3)).await;
        assert!(answer.is_some(), "a silent connection must be closed");
    }

    /// Half a request head, then nothing: the slow-headers attack.
    #[tokio::test]
    async fn a_half_sent_request_head_is_dropped() {
        let sender = a_server(None, tight());
        let mut client = connect(&sender);
        client
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: t\r\n")
            .await
            .expect("write");
        let answer = read_until_closed(&mut client, Duration::from_secs(3))
            .await
            .expect("a stalled head must be closed");
        assert!(!answer.contains("200"), "{answer}");
    }

    /// A body promised and then dripped (or never sent) is answered
    /// 408 at the request deadline.
    #[tokio::test]
    async fn a_stalled_request_body_is_answered_408() {
        let sender = a_server(None, tight());
        let mut client = connect(&sender);
        client
            .write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 10\r\n\r\nx")
            .await
            .expect("write");
        let mut raw = vec![0u8; 1024];
        let read = tokio::time::timeout(Duration::from_secs(3), client.read(&mut raw))
            .await
            .expect("answered before the test gives up")
            .expect("read");
        let answer = String::from_utf8_lossy(&raw[..read]);
        assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    }

    /// A peer that opens a TLS connection and never says hello is
    /// dropped at the handshake deadline.
    #[tokio::test]
    async fn a_stalled_tls_handshake_is_dropped() {
        let dir = std::env::temp_dir().join(format!(
            "ztop-serving-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let material = crate::tls::load_or_create(&dir).expect("material");
        let sender = a_server(Some(material.config), tight());
        let mut client = connect(&sender);
        let answer = read_until_closed(&mut client, Duration::from_secs(3)).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(answer.is_some(), "a silent TLS peer must be closed");
    }

    /// At the cap, a new connection waits for a slot rather than being
    /// served alongside, and is served as soon as one frees.
    #[tokio::test]
    async fn connections_past_the_cap_wait_for_a_free_slot() {
        let limits = Limits {
            headers: Duration::from_secs(30),
            connections: 1,
            ..tight()
        };
        let sender = a_server(None, limits);
        let holder = connect(&sender);
        // Give the server time to take the first connection.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut waiting = connect(&sender);
        waiting.write_all(GET_HEALTHZ).await.expect("write");
        assert_eq!(
            read_until_closed(&mut waiting, Duration::from_millis(300)).await,
            None,
            "the second connection must wait while the first holds the only slot"
        );
        drop(holder);
        let answer = read_until_closed(&mut waiting, Duration::from_secs(5))
            .await
            .expect("served once the slot frees");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    /// Regression (audit F-01): a peer that pipelines requests and
    /// never reads the answers left hyper waiting on a write forever,
    /// holding a slot; enough of them locked every client out. Now a
    /// write the peer leaves unread ends the connection at the write
    /// deadline, and a new client is served while the stalled peers
    /// are still connected.
    #[tokio::test]
    async fn peers_that_never_read_are_dropped_and_others_are_served() {
        let limits = Limits {
            headers: Duration::from_secs(30),
            request: Duration::from_secs(30),
            connections: 2,
            ..tight()
        };
        let sender = a_server(None, limits);
        let mut stalled = Vec::new();
        for _ in 0..limits.connections {
            let mut peer = connect(&sender);
            for _ in 0..4 {
                peer.write_all(b"GET /big HTTP/1.1\r\nHost: t\r\n\r\n")
                    .await
                    .expect("write");
            }
            // Kept open and never read.
            stalled.push(peer);
        }
        // Give the server time to take both and fill their pipes.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut client = connect(&sender);
        client.write_all(GET_HEALTHZ).await.expect("write");
        let answer = read_until_closed(&mut client, Duration::from_secs(5))
            .await
            .expect("served once the stalled peers are dropped");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        // The stalled peers were closed. This is checked without
        // reading from them, because a read would let the stalled
        // write progress and keep the connection alive.
        for mut peer in stalled {
            let closed = tokio::time::timeout(Duration::from_secs(5), async {
                while peer.write(&[]).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
            assert!(closed.is_ok(), "a peer that never read must be closed");
        }
    }

    /// A WebSocket client that stops reading used to block the
    /// handler's send forever. The write deadline fails the send, so
    /// the handler ends and the slot frees.
    #[tokio::test]
    async fn a_websocket_client_that_stops_reading_is_closed() {
        use axum::extract::ws::{Message, WebSocketUpgrade};
        let (ended, mut ended_rx) = mpsc::unbounded_channel::<()>();
        let router = Router::new().route(
            "/ws",
            get(move |upgrade: WebSocketUpgrade| {
                let ended = ended.clone();
                async move {
                    upgrade.on_upgrade(move |mut socket| async move {
                        let chunk = "x".repeat(16 * 1024);
                        while socket
                            .send(Message::Text(chunk.clone().into()))
                            .await
                            .is_ok()
                        {}
                        let _ = ended.send(());
                    })
                }
            }),
        );
        let sender = a_server_of(router, None, tight());
        let mut client = connect(&sender);
        client
            .write_all(
                b"GET /ws HTTP/1.1\r\nHost: t\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                  Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .await
            .expect("write");
        // Never read: the handler's sends fill the pipe and stall.
        tokio::time::timeout(Duration::from_secs(5), ended_rx.recv())
            .await
            .expect("the stalled stream's handler must end")
            .expect("ended");
        drop(client);
    }

    /// One address may hold `per_peer` connections; the next is closed
    /// at once, and another address is still served.
    #[tokio::test]
    async fn one_peer_cannot_take_every_slot() {
        let limits = Limits {
            headers: Duration::from_secs(30),
            per_peer: 2,
            ..tight()
        };
        let sender = a_server(None, limits);
        let a: IpAddr = "192.0.2.1".parse().expect("address");
        let b: IpAddr = "192.0.2.2".parse().expect("address");
        let _held = [
            connect_from(&sender, Some(a)),
            connect_from(&sender, Some(a)),
        ];
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut third = connect_from(&sender, Some(a));
        assert_eq!(
            read_until_closed(&mut third, Duration::from_secs(1)).await,
            Some(String::new()),
            "a third connection from the same peer is closed unanswered"
        );
        let mut other = connect_from(&sender, Some(b));
        other.write_all(GET_HEALTHZ).await.expect("write");
        let answer = read_until_closed(&mut other, Duration::from_secs(5))
            .await
            .expect("another peer is served");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    /// An IPv6 peer counts by its /64 and an IPv4-mapped address as
    /// its IPv4 one, so neither form multiplies a peer's share.
    #[test]
    fn peers_count_by_ipv4_address_or_ipv6_block() {
        let key = |text: &str| PeerKey::of(text.parse().expect("address"));
        assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:2:ffff::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
        assert_eq!(key("::ffff:192.0.2.7"), key("192.0.2.7"));
        assert_ne!(key("192.0.2.7"), key("192.0.2.8"));
    }

    /// Handlers see the peer's address.
    #[tokio::test]
    async fn handlers_see_the_peer_address() {
        let sender = a_server(None, tight());
        let mut client = connect_from(&sender, Some("192.0.2.9".parse().expect("address")));
        client
            .write_all(b"GET /peer HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
            .await
            .expect("write");
        let answer = read_until_closed(&mut client, Duration::from_secs(5))
            .await
            .expect("answered");
        assert!(answer.ends_with("Some(192.0.2.9)"), "{answer}");
    }

    /// A held body gives its permit back once its last frame is taken,
    /// not when the handler returns.
    #[tokio::test]
    async fn a_held_body_keeps_its_permit_until_it_is_read() {
        let permits = Arc::new(Semaphore::new(1));
        let permit = permits.clone().try_acquire_owned().expect("free");
        let body = held_body(vec![7u8; 3 * HELD_BODY_FRAME + 5], permit);
        assert_eq!(permits.available_permits(), 0, "held while unread");
        let bytes = axum::body::to_bytes(body, usize::MAX).await.expect("read");
        assert_eq!(bytes.len(), 3 * HELD_BODY_FRAME + 5);
        assert_eq!(permits.available_permits(), 1, "returned once read");
    }

    #[test]
    fn the_default_limits_are_the_documented_ones() {
        assert_eq!(Limits::default(), Limits::DEFAULT);
        assert_eq!(Limits::DEFAULT.handshake, Duration::from_secs(10));
        assert_eq!(Limits::DEFAULT.headers, Duration::from_secs(10));
        assert_eq!(Limits::DEFAULT.write, Duration::from_secs(30));
        assert_eq!(Limits::DEFAULT.connections, 256);
        assert_eq!(Limits::DEFAULT.per_peer, 32);
    }
}
