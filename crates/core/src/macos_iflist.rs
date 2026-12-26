// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reads the network interfaces out of macOS's `NET_RT_IFLIST2` dump.
//!
//! `macos_io` asks the kernel for the dump. Reading it is plain work on
//! bytes, kept apart so that its tests and its fuzz target run on every
//! machine, not just macOS (decision 0057).

use crate::model::NetIf;

/// One `if_msghdr2` message's counter set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IfCounters {
    pub index: u32,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
}

/// Parses the raw `NET_RT_IFLIST2` dump into per-interface entries.
///
/// A message carries its interface's name. `name_of` resolves the index
/// of one that does not, which costs a walk through every interface, and
/// a message with no name either way is skipped, as are the
/// non-interface messages and any bytes after a truncated final message.
/// The parser is pure so a fabricated byte dump tests it without
/// hardware.
pub fn parse_iflist2(data: &[u8], name_of: impl Fn(u32) -> Option<String>) -> Vec<NetIf> {
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        // Every route message starts with a u16 length in host order.
        let len = u16::from_ne_bytes([rest[0], rest[1]]) as usize;
        if len < 4 || len > rest.len() {
            break;
        }
        let (message, tail) = rest.split_at(len);
        rest = tail;
        // Byte 3 is the message type; RTM_IFINFO2 is 0x12.
        if message[3] != 0x12 {
            continue;
        }
        let Some(counters) = if_msghdr2_counters(message) else {
            continue;
        };
        let Some(name) = link_name(message).or_else(|| name_of(counters.index)) else {
            continue;
        };
        out.push(NetIf {
            name,
            rx_bytes: counters.rx_bytes,
            rx_packets: counters.rx_packets,
            tx_bytes: counters.tx_bytes,
            tx_packets: counters.tx_packets,
            rx_rate: None,
            tx_rate: None,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Extracts the `if_data64` counters of one `if_msghdr2` message.
///
/// Layout verified against the live sysctl with a C probe on arm64
/// macOS: `u16 msglen`, `u8 version`, `u8 type`, `u16 addrs`, pad,
/// `i32 flags`, `u16 index`, four `i32` send fields, then the
/// 128-byte `if_data64` at byte 32 — its packet counters at +24/+40
/// and byte counters at +64/+72, i.e. absolute 56/72/96/104. Explicit
/// byte offsets keep the parser pure and testable against a fabricated
/// dump; 112 bytes is the minimum a counter-bearing message can have.
fn if_msghdr2_counters(message: &[u8]) -> Option<IfCounters> {
    if message.len() < 112 {
        return None;
    }
    let index = u16::from_ne_bytes(message[12..14].try_into().ok()?) as u32;
    let word = |at: usize| -> Option<u64> {
        let bytes = message.get(at..at + 8)?;
        Some(u64::from_ne_bytes(bytes.try_into().ok()?))
    };
    Some(IfCounters {
        index,
        rx_bytes: word(96)?,
        rx_packets: word(56)?,
        tx_bytes: word(104)?,
        tx_packets: word(72)?,
    })
}

/// The interface name in an `if_msghdr2` message: the `sockaddr_dl` that
/// follows the 160-byte header. Its family is at byte 1, the length of
/// the name at byte 5, and the name itself starts at byte 8.
fn link_name(message: &[u8]) -> Option<String> {
    const AF_LINK: u8 = 18;
    let address = message.get(160..)?;
    if *address.get(1)? != AF_LINK {
        return None;
    }
    let length = usize::from(*address.get(5)?);
    let name = std::str::from_utf8(address.get(8..8 + length)?).ok()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(index: u32) -> Option<String> {
        match index {
            1 => Some("lo0".into()),
            7 => Some("en0".into()),
            _ => None,
        }
    }

    /// An `RTM_IFINFO2` message in the layout the live sysctl produces:
    /// 160 bytes total, version 5, type 0x12, a u16 interface index at
    /// byte 12, and the `if_data64` u64 counters at 56/72/96/104.
    fn ifmsg(index: u32, rx: u64, rxp: u64, tx: u64, txp: u64) -> Vec<u8> {
        let mut m = vec![0u8; 160];
        m[0..2].copy_from_slice(&(160u16).to_ne_bytes());
        m[2] = 5; // route message version
        m[3] = 0x12; // RTM_IFINFO2
        m[12..14].copy_from_slice(&((index as u16).to_ne_bytes()));
        m[56..64].copy_from_slice(&rxp.to_ne_bytes()); // ifi_ipackets
        m[72..80].copy_from_slice(&txp.to_ne_bytes()); // ifi_opackets
        m[96..104].copy_from_slice(&rx.to_ne_bytes()); // ifi_ibytes
        m[104..112].copy_from_slice(&tx.to_ne_bytes()); // ifi_obytes
        m
    }

    #[test]
    fn iflist2_parses_interface_messages_and_skips_others() {
        let mut data = ifmsg(1, 100, 10, 200, 20);
        data.extend(ifmsg(7, 5_000, 500, 4_000, 400));
        // A route message (type 0x01) of the right length is skipped.
        let mut other = vec![0u8; 48];
        other[0..2].copy_from_slice(&(48u16).to_ne_bytes());
        other[3] = 0x01;
        data.extend(other);
        let parsed = parse_iflist2(&data, names);
        assert_eq!(parsed.len(), 2, "the route message is not an interface");
        assert_eq!(parsed[0].name, "en0");
        assert_eq!(parsed[0].rx_bytes, 5_000);
        assert_eq!(parsed[0].tx_packets, 400);
        assert_eq!(parsed[1].name, "lo0");
        assert_eq!(parsed[1].rx_bytes, 100);
        assert!(parsed[1].rx_rate.is_none(), "the parser fills no rates");
    }

    /// The same message with the interface's `sockaddr_dl` behind it.
    fn named_ifmsg(index: u32, name: &[u8]) -> Vec<u8> {
        let mut m = ifmsg(index, 1, 2, 3, 4);
        let mut address = vec![20, 18, index as u8, 0, 6, name.len() as u8, 0, 0];
        address.extend(name);
        address.resize(20, 0);
        m.extend(address);
        let length = m.len() as u16;
        m[0..2].copy_from_slice(&length.to_ne_bytes());
        m
    }

    #[test]
    fn iflist2_takes_the_name_a_message_carries() {
        let unasked = |index| -> Option<String> { panic!("asked for {index}") };
        let parsed = parse_iflist2(&named_ifmsg(12, b"utun4"), unasked);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "utun4");
        assert_eq!(parsed[0].rx_bytes, 1);

        // No name, a length past the end, or another address family:
        // the index is looked up instead.
        let mut long = named_ifmsg(7, b"en0");
        long[165] = 200;
        let mut other = named_ifmsg(7, b"en9");
        other[161] = 2;
        for message in [named_ifmsg(7, b""), long, other] {
            assert_eq!(parse_iflist2(&message, names)[0].name, "en0");
        }
    }

    #[test]
    fn iflist2_truncated_and_unresolvable_are_skipped() {
        // A message whose index resolves to no name is skipped, and a
        // final message shorter than its declared length stops the walk.
        let mut data = ifmsg(99, 9, 9, 9, 9);
        let mut last = ifmsg(1, 1, 2, 3, 4);
        last.pop();
        data.extend(last);
        assert!(parse_iflist2(&data, names).is_empty());
    }
}
