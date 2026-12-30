//! What the tests of this module share.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{Client, Config, Event};

pub(super) fn sent(client: &mut Client) -> String {
    let mut out = String::new();
    while let Some(bytes) = client.poll_transmit() {
        out.push_str(&String::from_utf8_lossy(&bytes));
    }
    out
}

pub(super) fn events(client: &mut Client) -> Vec<Event> {
    core::iter::from_fn(|| client.poll_event()).collect()
}

pub(super) fn hears(client: &mut Client, line: &str) {
    client.handle_bytes(alloc::format!("{line}\r\n").as_bytes(), client.clock());
}

/// Connect to a server that offers these capabilities and acknowledges every one we ask for.
pub(super) fn negotiated(config: Config, secure: bool, caps: &str) -> Client {
    let mut client = Client::new(config);
    negotiate(&mut client, secure, caps);
    client
}

pub(super) fn negotiate(client: &mut Client, secure: bool, caps: &str) {
    client.handle_connected(secure, client.clock());
    hears(client, &alloc::format!(":s CAP * LS :{caps}"));
    let asked: Vec<String> = sent(client)
        .lines()
        .filter_map(|line| line.strip_prefix("CAP REQ "))
        .map(|names| names.trim_start_matches(':').to_string())
        .collect();
    for names in asked {
        hears(client, &alloc::format!(":s CAP * ACK :{names}"));
    }
}

/// The same, up to the welcome, with nothing left to read.
pub(super) fn welcomed(config: Config, caps: &str) -> Client {
    let mut client = negotiated(config, true, caps);
    hears(&mut client, ":s 001 me :Welcome");
    sent(&mut client);
    events(&mut client);
    client
}
