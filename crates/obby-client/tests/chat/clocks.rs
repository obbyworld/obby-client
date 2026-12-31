//! Times that cannot be true: a server or a host whose clock is far ahead, and stored messages.

use super::{hear_at, written};
use obby_client::{Client, Config, Now, SavedTarget};

const CAPS: &str = "server-time message-tags batch draft/chathistory";
/// 2026-01-01T12:00:00Z
const NOON: Now = Now {
    monotonic_ms: 0,
    unix_ms: 1_767_268_800_000,
};
const TEN_YEARS_MS: u64 = 10 * 365 * 24 * 60 * 60 * 1_000;

/// Connect at noon and return what we ask history for.
fn connect(client: &mut Client) -> Vec<String> {
    client.handle_connected(true, NOON);
    let offer = format!(":s CAP * LS :{CAPS}");
    let grant = format!(":s CAP * ACK :{CAPS}");
    hear_at(client, NOON, &[&offer, &grant, ":s 001 me :Welcome"]);
    let mut lines = written(client);
    lines.retain(|line| line.starts_with("CHATHISTORY"));
    lines
}

const HEARD: &[&str] = &[
    "@time=2026-01-01T10:00:00.000Z :me!u@h JOIN #obby",
    "@time=2026-01-01T11:00:00.000Z;msgid=a :bob!u@h PRIVMSG #obby :true",
    "@time=9999-12-31T00:00:00.000Z;msgid=b :bob!u@h PRIVMSG #obby :false",
];

const ASKED: [&str; 2] = [
    "CHATHISTORY LATEST #obby timestamp=2026-01-01T10:59:59.989Z 100",
    "CHATHISTORY TARGETS timestamp=2026-01-01T10:59:59.989Z timestamp=9999-01-01T00:00:00.000Z 100",
];

#[test]
fn a_reconnect_starts_from_the_last_message_with_a_time_that_can_be_true() {
    let mut client = Client::new(Config::new("me"));
    connect(&mut client);
    let targets = [
        ":s BATCH +t draft/chathistory-targets",
        "@batch=t :s CHATHISTORY TARGETS #obby 2026-01-01T11:00:00.000Z",
        ":s BATCH -t",
    ];
    hear_at(&mut client, NOON, &targets);
    hear_at(&mut client, NOON, HEARD);
    client.handle_disconnected();
    assert_eq!(connect(&mut client), ASKED);
}

#[test]
fn a_stored_message_with_a_time_that_cannot_be_true_holds_nothing_back() {
    let mut before = Client::new(Config::new("me"));
    connect(&mut before);
    hear_at(&mut before, NOON, HEARD);
    let messages = before.messages("#obby", None, 10);
    assert_eq!(messages.len(), 2);

    let mut client = Client::new(Config::new("me"));
    client.restore(
        vec![SavedTarget {
            name: "#obby".into(),
            is_channel: true,
            messages: messages.into_iter().cloned().collect(),
            ..SavedTarget::default()
        }],
        None,
    );
    assert_eq!(connect(&mut client), ASKED);
}

#[test]
fn a_line_without_a_time_gets_the_one_of_the_host_once_its_clock_is_right_again() {
    let mut client = Client::new(Config::new("me"));
    connect(&mut client);
    client.tick(Now {
        unix_ms: NOON.unix_ms + TEN_YEARS_MS,
        ..NOON
    });
    let unstamped = [":me!u@h JOIN #obby", ":bob!u@h PRIVMSG #obby :hi"];
    hear_at(&mut client, NOON, &unstamped);
    let said = client.messages("#obby", None, 1);
    assert_eq!(said[0].key.time_ms, NOON.unix_ms);
}
