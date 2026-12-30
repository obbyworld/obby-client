//! Which relay addresses are well formed enough to hand to a media stack, which can refuse a whole
//! call over a single bad one.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::Ipv6Addr;

const MAX_URLS: usize = 4;

pub(crate) fn usable_urls(urls: &[String]) -> Vec<String> {
    urls.iter()
        .filter(|url| is_relay(url))
        .take(MAX_URLS)
        .cloned()
        .collect()
}

fn is_relay(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let is_turn = scheme.eq_ignore_ascii_case("turn") || scheme.eq_ignore_ascii_case("turns");
    let authority = match rest.split_once('?') {
        Some((authority, "transport=udp" | "transport=tcp")) if is_turn => authority,
        Some(_) => return false,
        None => rest,
    };
    (is_turn || scheme.eq_ignore_ascii_case("stun")) && is_authority(authority)
}

fn is_authority(text: &str) -> bool {
    let v6 = text.strip_prefix('[').and_then(|v6| v6.split_once(']'));
    let (is_host, port) = if let Some((v6, port)) = v6 {
        (v6.parse::<Ipv6Addr>().is_ok(), port)
    } else {
        let (host, port) = text.split_at(text.find(':').unwrap_or(text.len()));
        (is_name(host), port)
    };
    is_host && (port.is_empty() || port.strip_prefix(':').is_some_and(is_port))
}

fn is_port(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit()) && text.parse::<u16>().is_ok_and(|port| port > 0)
}

fn is_name(host: &str) -> bool {
    let is_label = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253 && host.split('.').all(is_label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_well_formed_relay_is_usable() {
        for url in [
            "turn:relay.example.org",
            "turn:relay.example.org.:3478",
            "TURNS:relay.example.org:5349?transport=tcp",
            "turn:8.8.8.8:3478?transport=udp",
            "turn:[2a01:4f8::1]:3478",
            "stun:stun.example.org:3478",
            "turn:localhost",
        ] {
            assert!(is_relay(url), "{url}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for url in [
            "",
            "turn:",
            "turn::3478",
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
            "stun:stun.example.org?transport=udp",
            "turn:relay..example.org",
            "turn:relay example.org",
            "turn:[fe80::1%25en0]",
            "turn:[::1",
            "turn:[::1]3478",
            "turn:::1",
        ] {
            assert!(!is_relay(url), "{url}");
        }
    }

    #[test]
    fn no_more_than_four_relays_are_kept() {
        let many: Vec<String> = (0..20)
            .map(|index| alloc::format!("turn:relay{index}.example.org"))
            .collect();
        assert_eq!(usable_urls(&many).len(), MAX_URLS);
    }
}
