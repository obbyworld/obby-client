//! Which relay addresses a call may use.
//!
//! A host hands these to its media stack, which connects to them at once. An address on the user's
//! own network would make a call probe that network on the server's behalf, so we refuse those
//! unless the IRC server is on it too.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr};

const MAX_URLS: usize = 4;

/// The relay addresses out of a list that a host may connect to.
pub(crate) fn usable_urls(urls: &[String], server_is_local: bool) -> Vec<String> {
    urls.iter()
        .filter(|url| match host_of(url).map(reach_of) {
            Some(Reach::Public) => true,
            Some(Reach::Local) => server_is_local,
            Some(Reach::Nowhere) | None => false,
        })
        .take(MAX_URLS)
        .cloned()
        .collect()
}

/// True when a host name or address is on this machine or the network around it.
pub(crate) fn is_local(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let reach = match bare.parse::<Ipv6Addr>() {
        Ok(address) => reach_of_v6(address),
        Err(_) => reach_of(bare),
    };
    reach == Reach::Local
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Public,
    Local,
    /// Nothing a relay can be at, or a spelling we cannot read for certain.
    Nowhere,
}

/// The host of a `turn:` or `turns:` address, or nothing when any part of it is not well formed.
fn host_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("turn") && !scheme.eq_ignore_ascii_case("turns") {
        return None;
    }
    let authority = match rest.split_once('?') {
        Some((authority, "transport=udp" | "transport=tcp")) => authority,
        Some(_) => return None,
        None => rest,
    };
    let after_v6 = authority.find(']').map(|end| end + 1);
    let (host, port) = match after_v6 {
        Some(end) => authority.split_at_checked(end)?,
        None => authority.split_at_checked(authority.find(':').unwrap_or(authority.len()))?,
    };
    (port.is_empty() || is_port(port.strip_prefix(':')?)).then_some(host)
}

fn is_port(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit()) && text.parse::<u16>().is_ok_and(|port| port > 0)
}

fn reach_of(host: &str) -> Reach {
    if let Some(v6) = host.strip_prefix('[') {
        return v6
            .strip_suffix(']')
            .and_then(|v6| v6.parse().ok())
            .map_or(Reach::Nowhere, reach_of_v6);
    }
    match host.parse::<Ipv4Addr>() {
        Ok(address) => reach_of_v4(address),
        Err(_) => reach_of_name(host),
    }
}

fn reach_of_name(host: &str) -> Reach {
    let host = host.strip_suffix('.').unwrap_or(host);
    let is_label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if host.len() > 253 || !host.split('.').all(is_label) {
        return Reach::Nowhere;
    }
    let Some((_, last)) = host.rsplit_once('.') else {
        // `2130706433` and `0x7f000001` both reach 127.0.0.1 through a system resolver
        return if host.starts_with(|c: char| c.is_ascii_digit()) {
            Reach::Nowhere
        } else {
            Reach::Local
        };
    };
    if last.starts_with(|c: char| c.is_ascii_digit()) {
        return Reach::Nowhere;
    }
    let is_local = ["localhost", "local", "internal", "lan", "arpa"]
        .iter()
        .any(|name| last.eq_ignore_ascii_case(name));
    if is_local {
        Reach::Local
    } else {
        Reach::Public
    }
}

fn reach_of_v4(address: Ipv4Addr) -> Reach {
    let [a, b, ..] = address.octets();
    if a == 0 || a >= 224 {
        return Reach::Nowhere;
    }
    let is_shared = a == 100 && (64..128).contains(&b);
    let is_benchmark = a == 198 && (18..20).contains(&b);
    if address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || is_shared
        || is_benchmark
    {
        Reach::Local
    } else {
        Reach::Public
    }
}

fn reach_of_v6(address: Ipv6Addr) -> Reach {
    if address.is_loopback() {
        return Reach::Local;
    }
    let embedded = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        reach_of_v4(Ipv4Addr::new(a, b, c, d))
    };
    match address.segments() {
        // an address that carries an IPv4 one reaches wherever that one does
        [0, 0, 0, 0, 0, 0 | 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
            embedded(high, low)
        }
        [0x2002, high, low, ..] => embedded(high, low),
        // unique local, link-local and the old site-local, and the local translation prefix
        [0xfc00..=0xfdff | 0xfe80..=0xfeff, ..] | [0x64, 0xff9b, 1, ..] => Reach::Local,
        // global unicast, without the Teredo range that hides an address in it
        [0x2001, 0, ..] => Reach::Nowhere,
        [0x2000..=0x3fff, ..] => Reach::Public,
        _ => Reach::Nowhere,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn usable(url: &str, server_is_local: bool) -> bool {
        !usable_urls(&[url.to_string()], server_is_local).is_empty()
    }

    #[test]
    fn a_public_relay_is_usable() {
        for url in [
            "turn:relay.example.org",
            "turn:relay.example.org:3478",
            "TURNS:relay.example.org:5349?transport=tcp",
            "turn:8.8.8.8:3478?transport=udp",
            "turn:[2a01:4f8::1]:3478",
        ] {
            assert!(usable(url, false), "{url}");
        }
    }

    #[test]
    fn a_local_relay_is_usable_only_beside_a_local_server() {
        for url in [
            "turn:127.0.0.1:3478",
            "turn:10.1.2.3",
            "turn:172.16.0.1",
            "turn:192.168.1.1:3478?transport=tcp",
            "turn:169.254.169.254:80",
            "turn:100.64.0.1",
            "turn:[::1]:3478",
            "turn:[fe80::1]",
            "turn:[fd00::1]",
            "turn:[::ffff:127.0.0.1]",
            "turn:[64:ff9b::192.168.1.1]",
            "turn:[2002:7f00:1::]",
            "turn:localhost:3478",
            "turn:LOCALHOST.",
            "turn:evil.localhost",
            "turn:printer.local",
            "turn:router",
        ] {
            assert!(!usable(url, false), "{url}");
            assert!(usable(url, true), "{url}");
        }
    }

    #[test]
    fn anything_that_is_not_plainly_a_relay_is_refused_everywhere() {
        for url in [
            "",
            "turn:",
            "turn::3478",
            "stun:stun.example.org",
            "https://relay.example.org",
            "turn://relay.example.org",
            "turn:user@relay.example.org",
            "turn:relay.example.org/path",
            "turn:relay.example.org:0",
            "turn:relay.example.org:65536",
            "turn:relay.example.org:+80",
            "turn:relay.example.org:3478:1",
            "turn:relay.example.org?transport=udp&x=1",
            "turn:relay.example.org?",
            "turn:relay..example.org",
            "turn:relay example.org",
            "turn:2130706433",
            "turn:0x7f000001",
            "turn:127.1",
            "turn:0177.0.0.1",
            "turn:0.0.0.0",
            "turn:224.0.0.1",
            "turn:255.255.255.255",
            "turn:[::]",
            "turn:[ff02::1]",
            "turn:[fe80::1%25en0]",
            "turn:[::1",
            "turn:::1",
        ] {
            assert!(!usable(url, true), "{url}");
        }
    }

    #[test]
    fn no_more_than_four_relays_are_kept() {
        let many: Vec<String> = (0..20)
            .map(|index| alloc::format!("turn:relay{index}.example.org"))
            .collect();
        assert_eq!(usable_urls(&many, false).len(), MAX_URLS);
    }

    #[test]
    fn a_server_is_local_by_name_or_by_address() {
        for host in ["localhost", "127.0.0.1", "192.168.1.20", "::1", "[fe80::1]"] {
            assert!(is_local(host), "{host}");
        }
        for host in ["irc.example.org", "8.8.8.8", "2a01:4f8::1", ""] {
            assert!(!is_local(host), "{host}");
        }
    }
}
