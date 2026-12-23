// SPDX-License-Identifier: MIT OR Apache-2.0
//! How the agent and the hub open for business.
//!
//! A server has three ways to say that it is up: its port answers, it
//! prints its fingerprint, and `ztop pair` gets a code from it. Whoever
//! waits for one of them goes on to use another, so none may come before
//! the others work. The order that gives:
//!
//! 1. Hold the port, without taking connections. When another server has
//!    it, this one stops before it has written anything.
//! 2. Write the certificate, and open the pairing socket without
//!    answering on it. A `ztop pair` that comes now waits.
//! 3. Take connections. The kernel keeps them until they are served.
//! 4. Print the fingerprint, and answer on the pairing socket.

use std::io;
use std::net::IpAddr;
use std::path::PathBuf;

use crate::pair_socket::{Issue, PairSocket};

/// What a server opens with.
pub struct Startup {
    /// The server's name in its messages: `ztop-agent`, `ztop-hub`.
    pub server: &'static str,
    /// The command that asks it for a code.
    pub pair_command: &'static str,
    pub bind: IpAddr,
    pub port: u16,
    /// Where it keeps its certificate and its pairing socket; `None`
    /// without a home directory.
    pub dir: Option<PathBuf>,
    pub tls: bool,
    /// A line to print once the server is up, ahead of its fingerprint.
    pub banner: Option<String>,
    /// Mints the codes `ztop pair` asks for; `None` leaves the socket
    /// closed.
    pub issue: Option<Issue>,
}

impl Startup {
    /// Open in the order above. Gives the listener, and the TLS
    /// configuration when `tls` is set.
    pub fn open(self) -> io::Result<(tokio::net::TcpListener, Option<rustls::ServerConfig>)> {
        let held = HeldPort::take(self.bind, self.port)?;
        let material = match (self.tls, &self.dir) {
            (false, _) => None,
            (true, Some(dir)) => Some(crate::tls::load_or_create(dir)?),
            (true, None) => {
                return Err(io::Error::other(
                    "no home directory: TLS material cannot persist",
                ));
            }
        };
        let pairing = self.issue.as_ref().zip(self.dir.as_ref());
        let pairing = pairing.and_then(|(issue, dir)| {
            let (server, command) = (self.server, self.pair_command);
            match PairSocket::open(dir) {
                Ok(Some(socket)) => Some((socket, issue.clone())),
                Ok(None) => {
                    eprintln!(
                        "{server}: another server answers `{command}` for this user; this one does not"
                    );
                    None
                }
                Err(error) => {
                    eprintln!("{server}: `{command}` is unavailable: {error}");
                    None
                }
            }
        });
        let listener = held.listen()?;
        if let Some(banner) = self.banner {
            println!("{banner}");
        }
        let fingerprint = material.as_ref().map(|material| &material.fingerprint);
        if let Some(fingerprint) = fingerprint {
            println!("TLS fingerprint: {fingerprint}");
        }
        if let Some((socket, issue)) = pairing {
            socket.answer(issue, fingerprint.cloned());
        }
        Ok((listener, material.map(|material| material.config)))
    }
}

/// An address held for a server that is still getting ready: nobody else
/// can take it, and no client gets a connection until
/// [`HeldPort::listen`].
struct HeldPort(tokio::net::TcpSocket);

impl HeldPort {
    fn take(bind: IpAddr, port: u16) -> io::Result<Self> {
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
    fn listen(self) -> io::Result<tokio::net::TcpListener> {
        self.0.listen(1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the port took connections while the server was still
    /// writing its certificate.
    #[tokio::test]
    async fn a_held_port_takes_nobody_until_the_server_is_ready() {
        for bind in ["127.0.0.1", "::1"] {
            let bind: IpAddr = bind.parse().expect("an address");
            // A machine without IPv6 has no `::1` to hold.
            let Ok(held) = HeldPort::take(bind, 0) else {
                assert!(bind.is_ipv6());
                continue;
            };
            let address = held.0.local_addr().expect("an address");
            // Linux refuses the connection; macOS leaves it unanswered.
            let early = tokio::time::timeout(
                std::time::Duration::from_millis(200),
                tokio::net::TcpStream::connect(address),
            );
            assert!(!matches!(early.await, Ok(Ok(_))), "not yet");
            let _listener = held.listen().expect("listening");
            tokio::net::TcpStream::connect(address)
                .await
                .expect("an answer");
            // A second server finds out before it has done anything.
            let taken = HeldPort::take(bind, address.port()).map(|_| ());
            assert_eq!(taken.expect_err("taken").kind(), io::ErrorKind::AddrInUse);
        }
    }
}
