// SPDX-License-Identifier: MIT OR Apache-2.0
//! The agent's Bonjour advertisement (decision 0044), and the watch that
//! starts it afresh when the library behind it has piled up records
//! (decision 0104).

use std::convert::Infallible;
use std::net::IpAddr;
use std::time::Duration;

use mdns_sd::ServiceDaemon;

/// How often the watch looks at what the Bonjour library holds.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// The most records it may hold. It looks through them each time a
/// message arrives, so the cost of an idle agent grows with them. The
/// agent's own are a few for each network interface.
const RECORDS_AT_MOST: i64 = 5_000;

/// How long the library may take to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// What counts as a record: those heard from the network, and those of
/// the agent's own service with every name it had to give up.
const RECORD_COUNTS: [&str; 8] = [
    "cached-ptr",
    "cached-srv",
    "cached-txt",
    "cached-addr",
    "cached-nsec",
    "dns-registry-probe",
    "dns-registry-active",
    "dns-registry-name-change",
];

/// Advertise the agent on `bind:port` for as long as this is polled.
pub(crate) async fn keep_advertising(bind: IpAddr, port: u16) -> Infallible {
    let mut daemon = advertise(bind, port);
    loop {
        tokio::time::sleep(CHECK_EVERY).await;
        daemon = match daemon {
            Some(running) => refresh(running, RECORDS_AT_MOST, || advertise(bind, port)).await,
            // The last start failed; the network may be there by now.
            None => advertise(bind, port),
        };
    }
}

/// `daemon`, or a new one from `start` when it holds more than `limit`
/// records or its thread has ended.
async fn refresh(
    daemon: ServiceDaemon,
    limit: i64,
    start: impl FnOnce() -> Option<ServiceDaemon>,
) -> Option<ServiceDaemon> {
    match records_held(&daemon).await {
        Ok(Some(records)) if records > limit => {
            eprintln!(
                "ztop-agent: Bonjour holds {records} records; starting the advertisement afresh"
            );
            // The old one takes its service back before the new one
            // announces it, or browsers would drop the new one.
            match daemon.shutdown() {
                Ok(stopped) => {
                    let _ = tokio::time::timeout(ANSWER_WITHIN, stopped.recv_async()).await;
                }
                Err(mdns_sd::Error::DaemonShutdown) => {}
                // Its queue is full: leave it for the next check.
                Err(_) => return Some(daemon),
            }
            start()
        }
        Ok(_) => Some(daemon),
        Err(_) => {
            eprintln!("ztop-agent: Bonjour stopped; starting the advertisement afresh");
            start()
        }
    }
}

/// How many records `daemon` holds, `None` when it does not say in time,
/// or an error when its thread has ended.
async fn records_held(daemon: &ServiceDaemon) -> Result<Option<i64>, mdns_sd::Error> {
    let answer = match daemon.get_metrics() {
        Ok(answer) => answer,
        Err(mdns_sd::Error::DaemonShutdown) => return Err(mdns_sd::Error::DaemonShutdown),
        Err(_) => return Ok(None),
    };
    Ok(tokio::time::timeout(ANSWER_WITHIN, answer.recv_async())
        .await
        .ok()
        .and_then(Result::ok)
        .map(|counts| {
            RECORD_COUNTS
                .iter()
                .filter_map(|name| counts.get(*name))
                .sum()
        }))
}

/// Which of the machine's addresses the advertisement may name: only
/// those the listener accepts. An agent on `0.0.0.0` hears nothing over
/// IPv6, and a client that tried an advertised IPv6 address behind a
/// firewall that drops packets waited until it timed out.
/// `::` accepts IPv4 as well where the system maps it, so it keeps every
/// address. So does a loopback bind: the advertisement still has to
/// leave on a real interface for a browser on this machine to see it.
fn advertised_interfaces(bind: IpAddr) -> mdns_sd::IfKind {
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
fn advertise(bind: IpAddr, port: u16) -> Option<ServiceDaemon> {
    advertise_with(bind, port, ServiceDaemon::new)
}

/// [`advertise`] with the daemon's constructor passed in, so a test can
/// make it fail. Before this (audit M5) a failed first start was
/// retried with `.expect("fresh daemon")`, which usually failed the
/// same way and crashed the agent; under launchd's `KeepAlive` that was
/// a restart loop.
fn advertise_with(
    bind: IpAddr,
    port: u16,
    new_daemon: impl FnOnce() -> Result<ServiceDaemon, mdns_sd::Error>,
) -> Option<ServiceDaemon> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The library names its counts in text: one that was renamed would
    /// read as zero, and the watch would never act.
    #[tokio::test]
    async fn every_count_the_watch_adds_up_exists() {
        let daemon = ServiceDaemon::new().expect("a daemon");
        let counts = daemon
            .get_metrics()
            .expect("asked")
            .recv_async()
            .await
            .expect("the counts");
        for name in RECORD_COUNTS {
            assert!(counts.contains_key(name), "{name} is missing: {counts:?}");
        }
        let _ = daemon.shutdown();
    }

    /// Regression (decision 0104): records piled up in the library for
    /// days, and each message then cost more, until an idle agent took
    /// most of a core.
    #[tokio::test]
    async fn an_advertisement_with_too_many_records_starts_afresh() {
        let first = ServiceDaemon::new().expect("a daemon");
        let kept = refresh(first.clone(), RECORDS_AT_MOST, || panic!("not needed")).await;
        assert!(kept.is_some());
        assert!(first.get_metrics().is_ok(), "still running");

        // Any count is over a limit below zero.
        let second = refresh(first.clone(), -1, || ServiceDaemon::new().ok())
            .await
            .expect("a new daemon");
        assert!(second.get_metrics().is_ok(), "the new one runs");
        assert!(
            matches!(first.get_metrics(), Err(mdns_sd::Error::DaemonShutdown)),
            "the old one ended"
        );

        // One whose thread has ended is replaced as well.
        let third = refresh(first, RECORDS_AT_MOST, || Some(second)).await;
        let _ = third.expect("the replacement").shutdown();
    }

    /// Regression (audit M5): a daemon that fails to start meant a
    /// panic in the agent; now it means no advertisement.
    #[test]
    fn a_failed_mdns_start_skips_advertising_instead_of_crashing() {
        let bind: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let daemon = advertise_with(bind, 0, || Err(mdns_sd::Error::Again));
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
            let kind = advertised_interfaces(bind.parse().unwrap());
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
        let daemon = advertise(bind, 0).expect("a daemon");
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
}
