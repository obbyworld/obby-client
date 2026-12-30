//! What is unread follows from how far we read, whichever of the two arrives last.

use obby_client::{Change, Client, Config, Event, Now, ReadMarker, TargetSummary};

const CAPS: &str = "server-time batch draft/chathistory draft/read-marker";

fn connected(caps: &str, account: Option<&str>) -> Client {
    let mut client = Client::new(Config::new("me"));
    connect(&mut client, caps, account);
    written(&mut client);
    client
}

fn connect(client: &mut Client, caps: &str, account: Option<&str>) {
    client.handle_connected(true);
    hear(
        client,
        &[
            &format!(":s CAP * LS :{caps}"),
            &format!(":s CAP * ACK :{caps}"),
            &account.map_or("PING x".into(), |account| {
                format!(":s 900 me me!u@h {account} :You are now logged in")
            }),
            ":s 001 me :Welcome",
            "@time=2026-01-01T12:00:00.000Z :me!u@h JOIN #obby",
        ],
    );
}

fn hear(client: &mut Client, lines: &[&str]) -> Vec<Event> {
    for line in lines {
        client.handle_bytes(format!("{line}\r\n").as_bytes());
    }
    core::iter::from_fn(|| client.poll_event()).collect()
}

fn written(client: &mut Client) -> Vec<String> {
    core::iter::from_fn(|| client.poll_transmit())
        .map(|line| String::from_utf8_lossy(&line).trim_end().to_string())
        .collect()
}

fn summary(client: &Client, name: &str) -> TargetSummary {
    client
        .targets()
        .into_iter()
        .find(|target| target.name == name)
        .unwrap_or_default()
}

/// Unread messages and mentions.
fn counts(client: &Client, name: &str) -> (u32, u32) {
    let summary = summary(client, name);
    (summary.unread, summary.mentions)
}

/// 2026-01-01 at noon and this many minutes.
fn noon_and(minutes: u64) -> u64 {
    1_767_268_800_000 + minutes * 60_000
}

fn moved(events: &[Event]) -> Vec<(u32, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change:
                    Change::ReadMarkerMoved {
                        unread, mentions, ..
                    },
            } => Some((*unread, *mentions)),
            _ => None,
        })
        .collect()
}

#[test]
fn only_what_came_after_the_marker_is_unread() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z :bob!u@h PRIVMSG #obby :one",
            "@time=2026-01-01T12:02:00.000Z :bob!u@h PRIVMSG #obby :me: two",
            "@time=2026-01-01T12:03:00.000Z :bob!u@h PRIVMSG #obby :three",
            "@time=2026-01-01T12:04:00.000Z :bob!u@h JOIN #obby",
        ],
    );
    assert_eq!(counts(&client, "#obby"), (3, 1), "a join is not a message");

    let events = hear(
        &mut client,
        &[":s MARKREAD #obby timestamp=2026-01-01T12:01:00.000Z"],
    );
    assert_eq!(moved(&events), [(2, 1)]);
    assert_eq!(counts(&client, "#obby"), (2, 1));

    hear(
        &mut client,
        &[":s MARKREAD #obby timestamp=2026-01-01T12:02:00.000Z"],
    );
    assert_eq!(counts(&client, "#obby"), (1, 0));
}

#[test]
fn a_deleted_message_is_no_longer_unread() {
    let mut client = connected(CAPS, Some("me"));
    let events = hear(
        &mut client,
        &[
            "@msgid=a :bob!u@h PRIVMSG #obby :me: look",
            "@msgid=b :bob!u@h PRIVMSG #obby :two",
            ":bob!u@h REDACT #obby a",
        ],
    );
    assert_eq!(moved(&events), [(1, 0)]);
    assert_eq!(counts(&client, "#obby"), (1, 0));
}

#[test]
fn the_marker_never_moves_back() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z :bob!u@h PRIVMSG #obby :one",
            ":s MARKREAD #obby timestamp=2026-01-01T12:05:00.000Z",
        ],
    );
    let events = hear(
        &mut client,
        &[
            ":s MARKREAD #obby timestamp=2026-01-01T12:00:00.000Z",
            ":s MARKREAD #obby *",
        ],
    );
    assert_eq!(moved(&events), []);
    assert_eq!(counts(&client, "#obby"), (0, 0));
    let read = ReadMarker::At {
        time_ms: noon_and(5),
    };
    assert_eq!(summary(&client, "#obby").read_marker, read);
}

#[test]
fn a_server_that_has_not_said_differs_from_one_that_has_no_marker() {
    let mut client = connected(CAPS, Some("me"));
    assert_eq!(summary(&client, "#obby").read_marker, ReadMarker::NotTold);
    let events = hear(&mut client, &[":s MARKREAD #obby *"]);
    assert_eq!(moved(&events), [(0, 0)], "a host waits for this answer");
    assert_eq!(summary(&client, "#obby").read_marker, ReadMarker::NeverRead);
}

#[test]
fn what_we_missed_is_unread_and_what_was_said_before_we_came_is_not() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2025-12-31T12:00:00.000Z;msgid=a :bob!u@h PRIVMSG #obby :before we came",
            "@batch=h;time=2026-01-01T12:30:00.000Z;msgid=b :bob!u@h PRIVMSG #obby :me, missed",
            ":s BATCH -h",
        ],
    );
    assert_eq!(counts(&client, "#obby"), (1, 1));
}

#[test]
fn a_conversation_we_never_read_is_all_unread() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            ":s BATCH +h chathistory bob",
            "@batch=h;time=2025-12-31T12:00:00.000Z;msgid=a :bob!u@h PRIVMSG me :hi me",
            "@batch=h;time=2025-12-31T12:01:00.000Z;msgid=b :me!u@h PRIVMSG bob :hi",
            ":s BATCH -h",
        ],
    );
    assert_eq!(counts(&client, "bob"), (0, 0), "nobody told us yet");
    hear(&mut client, &[":s MARKREAD bob *"]);
    assert_eq!(counts(&client, "bob"), (1, 1), "our own words never count");
}

#[test]
fn we_ask_once_per_connection_how_far_we_read_a_conversation() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            ":bob!u@h PRIVMSG me :one",
            ":bob!u@h PRIVMSG me :two",
            ":irc.example.org NOTICE me :we keep no marker for a server",
        ],
    );
    assert_eq!(written(&mut client), ["MARKREAD bob"]);

    client.handle_disconnected();
    connect(&mut client, CAPS, Some("me"));
    let asked = written(&mut client);
    assert_eq!(
        asked.iter().filter(|line| **line == "MARKREAD bob").count(),
        1
    );
}

#[test]
fn one_refusal_stops_us_from_asking_until_the_next_connection() {
    let mut client = connected(CAPS, Some("me"));
    hear(&mut client, &[":bob!u@h PRIVMSG me :one"]);
    written(&mut client);
    hear(
        &mut client,
        &[
            ":s FAIL MARKREAD INTERNAL_ERROR bob :An account is required",
            ":alice!u@h PRIVMSG me :two",
        ],
    );
    assert_eq!(written(&mut client), [] as [String; 0]);
}

#[test]
fn without_a_marker_on_the_server_we_keep_our_own() {
    for (caps, account) in [("server-time", Some("me")), (CAPS, None)] {
        let mut client = connected(caps, account);
        client.tick(Now {
            monotonic_ms: 1,
            unix_ms: noon_and(1),
        });
        hear(
            &mut client,
            &[
                "@time=2026-01-01T12:01:00.000Z :bob!u@h PRIVMSG me :one",
                "@time=2026-01-01T12:02:00.000Z :bob!u@h PRIVMSG me :two",
            ],
        );
        client.mark_read("bob", noon_and(1));
        assert_eq!(moved(&hear(&mut client, &[])), [(1, 0)]);
        assert_eq!(counts(&client, "bob"), (1, 0));
        assert_eq!(written(&mut client), [] as [String; 0]);
    }
}

#[test]
fn a_marker_we_set_moves_once_the_server_confirms_it() {
    let mut client = connected(CAPS, Some("me"));
    client.mark_read("#obby", noon_and(1) + 7);
    assert_eq!(
        written(&mut client),
        ["MARKREAD #obby timestamp=2026-01-01T12:01:00.007Z"]
    );
    assert_eq!(summary(&client, "#obby").read_marker, ReadMarker::NotTold);
}
