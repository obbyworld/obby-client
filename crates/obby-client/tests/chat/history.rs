//! Asking for history, catching up after a dropped link, and starting from what a host stored.

use super::{hear, register, registered, written};
use obby_client::{
    At, Change, ChatMessage, Client, Config, Event, HistoryRange, MessageEdit, Now, ReadMarker,
    SavedTarget, SendFailure,
};

const CAPS: &str = "server-time message-tags batch draft/chathistory";
const LABELS: &str = "server-time message-tags batch draft/chathistory labeled-response";

/// A client in `#obby` that heard one message there, at 12:00.
fn connected(caps: &str) -> Client {
    let mut client = registered(caps);
    hear(
        &mut client,
        &[
            "@time=2026-01-01T11:00:00.000Z :me!u@h JOIN #obby",
            "@time=2026-01-01T12:00:00.000Z;msgid=last :bob!u@h PRIVMSG #obby :before",
        ],
    );
    client
}

fn asked(client: &mut Client) -> Vec<String> {
    let mut lines = written(client);
    lines.retain(|line| line.contains("CHATHISTORY"));
    lines
}

fn at(monotonic_ms: u64) -> Now {
    Now {
        monotonic_ms,
        unix_ms: 1_767_225_600_000,
    }
}

/// `count` messages from `first` on, one a minute from 13:00, as one page.
fn page(target: &str, first: usize, count: usize) -> Vec<String> {
    let mut lines = vec![format!(":s BATCH +h chathistory {target}")];
    lines.extend((first..first + count).map(|n| {
        let (hour, minute) = (13 + n / 60, n % 60);
        format!(
            "@batch=h;time=2026-01-01T{hour}:{minute:02}:00.000Z;msgid=p{n} \
             :bob!u@h PRIVMSG {target} :page {n}"
        )
    }));
    lines.push(":s BATCH -h".to_string());
    lines
}

fn hear_page(client: &mut Client, target: &str, first: usize, count: usize) -> Vec<Event> {
    let lines = page(target, first, count);
    hear(
        client,
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

/// How each request ended: its id, and how many messages came or why none did.
fn ends(events: &[Event]) -> Vec<(Option<u64>, Result<usize, SendFailure>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::HistoryPage { id, messages, .. } => Some((*id, Ok(messages.len()))),
            Event::HistoryFailed { id, reason, .. } => Some((Some(*id), Err(reason.clone()))),
            _ => None,
        })
        .collect()
}

fn gaps(events: &[Event]) -> Vec<(&str, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::HistoryGap {
                target,
                after_ms,
                before_ms,
            } => Some((target.as_str(), *after_ms, *before_ms)),
            _ => None,
        })
        .collect()
}

fn held(client: &Client, target: &str) -> Vec<String> {
    client
        .messages(target, None, 1_000)
        .into_iter()
        .map(|message| message.text.clone())
        .collect()
}

fn time(clock: &str) -> u64 {
    obby_proto::parse_server_time(&format!("2026-01-01T{clock}:00.000Z")).unwrap_or_default()
}

fn reconnect(client: &mut Client, caps: &str) {
    client.handle_disconnected();
    register(client, caps);
}

#[test]
fn each_range_asks_for_its_side_of_a_message_or_a_moment() {
    let mut client = connected(CAPS);
    let m1 = || At::Msgid { msgid: "m1".into() };
    let noon = || At::Time {
        time_ms: time("12:00"),
    };
    let ranges = [
        (HistoryRange::Latest, "LATEST #obby *"),
        (HistoryRange::Before { at: m1() }, "BEFORE #obby msgid=m1"),
        (
            HistoryRange::After { at: noon() },
            "AFTER #obby timestamp=2026-01-01T12:00:00.000Z",
        ),
        (HistoryRange::Around { at: m1() }, "AROUND #obby msgid=m1"),
        (
            HistoryRange::Between {
                from: noon(),
                to: m1(),
            },
            "BETWEEN #obby timestamp=2026-01-01T12:00:00.000Z msgid=m1",
        ),
    ];
    for (range, wire) in ranges {
        client.history(1, "#obby", range, 50);
        assert_eq!(
            asked(&mut client),
            [format!("CHATHISTORY {wire} 50")],
            "{wire}"
        );
    }
}

#[test]
fn we_ask_for_no_more_than_the_server_serves_at_once() {
    let mut client = connected(CAPS);
    hear(&mut client, &[":s 005 me CHATHISTORY=20 :are supported"]);
    client.history(1, "#obby", HistoryRange::Latest, 50);
    client.history(2, "#obby", HistoryRange::Latest, 0);
    hear(&mut client, &[":s 005 me CHATHISTORY=0 :are supported"]);
    client.history(3, "#obby", HistoryRange::Latest, 50);
    assert_eq!(
        asked(&mut client),
        [
            "CHATHISTORY LATEST #obby * 20",
            "CHATHISTORY LATEST #obby * 1",
            "CHATHISTORY LATEST #obby * 50"
        ]
    );
}

#[test]
fn a_page_is_one_event_and_only_the_newest_page_joins_the_tail_we_hold() {
    let mut client = connected(CAPS);
    let before = HistoryRange::Before {
        at: At::Msgid {
            msgid: "last".into(),
        },
    };
    client.history(7, "#obby", before, 50);
    let older = [
        ":s BATCH +h chathistory #obby",
        "@batch=h;time=2026-01-01T10:00:00.000Z;msgid=old :bob!u@h PRIVMSG #obby :older",
        ":s BATCH -h",
    ];
    let events = hear(&mut client, &older);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(ends(&events), [(Some(7), Ok(1))]);
    assert_eq!(held(&client, "#obby"), ["before"]);

    client.history(8, "#obby", HistoryRange::Latest, 50);
    assert_eq!(
        ends(&hear_page(&mut client, "#obby", 0, 2)),
        [(Some(8), Ok(2))]
    );
    assert_eq!(held(&client, "#obby"), ["before", "page 0", "page 1"]);
}

#[test]
fn a_page_as_long_as_the_server_allows_is_full_even_when_it_says_so_after_we_asked() {
    let mut client = Client::new(Config::new("me"));
    client.restore(vec![SavedTarget {
        name: "#obby".into(),
        is_channel: true,
        messages: stored(&[("a", "12:00")]),
        ..SavedTarget::default()
    }]);
    register(&mut client, CAPS);
    assert!(
        written(&mut client)
            .iter()
            .any(|line| line.ends_with(" 100"))
    );
    let limit = ":s 005 me CHATHISTORY=50 :are supported";
    hear(&mut client, &[limit, ":me!u@h JOIN #obby"]);
    let events = hear_page(&mut client, "#obby", 0, 50);
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("13:00"))]);
}

#[test]
fn a_message_we_hold_keeps_its_place_when_a_page_repeats_it() {
    let mut client = connected(CAPS);
    let key = client.messages("#obby", None, 1)[0].key;
    client.history(1, "#obby", HistoryRange::Latest, 50);
    let events = hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2026-01-01T12:00:00.000Z;msgid=last :bob!u@h PRIVMSG #obby :before",
            ":s BATCH -h",
        ],
    );
    let [Event::HistoryPage { messages, .. }] = events.as_slice() else {
        panic!("one page: {events:?}");
    };
    assert_eq!(messages[0].key, key);
}

#[test]
fn a_page_holds_its_own_edits_and_lists_the_ones_for_other_messages() {
    let mut client = connected(CAPS);
    client.history(1, "#obby", HistoryRange::Latest, 50);
    let events = hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h;msgid=new :bob!u@h PRIVMSG #obby :in the page",
            "@batch=h;+draft/react=👍;+draft/reply=new :amy!u@h TAGMSG #obby",
            "@batch=h;+draft/react=👍;+draft/reply=last :amy!u@h TAGMSG #obby",
            "@batch=h :bob!u@h REDACT #obby long-gone :oops",
            ":s BATCH -h",
        ],
    );
    let [
        Event::HistoryPage {
            messages, edits, ..
        },
        Event::ModelChanged {
            change: Change::ReadMarkerMoved { unread: 2, .. },
        },
    ] = events.as_slice()
    else {
        panic!("one page and its count: {events:?}");
    };
    assert_eq!(messages[0].reactions["👍"].len(), 1);
    let edited: Vec<&str> = edits.iter().map(|edit| edit.msgid.as_str()).collect();
    assert_eq!(edited, ["last", "long-gone"]);
    assert!(matches!(edits[1].edit, MessageEdit::Redact { .. }));
    let tail = client.messages("#obby", None, 10);
    assert!(tail.iter().all(|message| message.reactions.len() == 1));
}

#[test]
fn only_a_reply_with_nothing_in_it_is_the_end_of_history() {
    let mut client = connected(LABELS);
    let is_empty = |events: &[Event]| {
        events.iter().find_map(|event| match event {
            Event::HistoryPage { is_empty, .. } => Some(*is_empty),
            _ => None,
        })
    };
    client.history(1, "#obby", HistoryRange::Latest, 50);
    let hidden = [
        ":s BATCH +h chathistory #obby",
        "@batch=h;+draft/react=👍;+draft/reply=gone :amy!u@h TAGMSG #obby",
        ":s BATCH -h",
    ];
    assert_eq!(is_empty(&hear(&mut client, &hidden)), Some(false));

    client.history(2, "#obby", HistoryRange::Latest, 50);
    let nothing = [":s BATCH +h chathistory #obby", ":s BATCH -h"];
    assert_eq!(is_empty(&hear(&mut client, &nothing)), Some(true));

    written(&mut client);
    client.history(3, "#obby", HistoryRange::Latest, 50);
    let label = asked(&mut client)[0]
        .split([' ', '='])
        .nth(1)
        .map(ToString::to_string)
        .unwrap_or_default();
    let events = hear(&mut client, &[&format!("@label={label} :s ACK")]);
    assert_eq!(ends(&events), [(Some(3), Ok(0))]);
    assert_eq!(is_empty(&events), Some(true));
}

#[test]
fn every_request_ends_once_whatever_the_server_does() {
    let refused = |code: &str| SendFailure::Refused {
        code: code.into(),
        text: "no".into(),
    };
    for caps in [CAPS, LABELS] {
        let mut client = connected(caps);
        client.tick(at(1_000));
        client.history(1, "#obby", HistoryRange::Latest, 50);
        client.history(2, "bob", HistoryRange::Latest, 50);
        let named = ":s FAIL CHATHISTORY INVALID_TARGET LATEST BOB :no";
        assert_eq!(
            ends(&hear(&mut client, &[named])),
            [(Some(2), Err(refused("INVALID_TARGET")))]
        );
        let unnamed = ":s FAIL CHATHISTORY NEED_MORE_PARAMS :no";
        assert_eq!(
            ends(&hear(&mut client, &[unnamed])),
            [(Some(1), Err(refused("NEED_MORE_PARAMS")))]
        );

        client.history(3, "#obby", HistoryRange::Latest, 50);
        assert!(client.poll_timeout().unwrap_or_default() <= 31_000);
        client.tick(at(31_000));
        assert_eq!(
            ends(&hear(&mut client, &[])),
            [(Some(3), Err(SendFailure::Unanswered))]
        );

        client.history(4, "#obby", HistoryRange::Latest, 50);
        client.handle_disconnected();
        client.history(5, "#obby", HistoryRange::Latest, 50);
        assert_eq!(
            ends(&hear(&mut client, &[])),
            [
                (Some(4), Err(SendFailure::Disconnected)),
                (Some(5), Err(SendFailure::Disconnected))
            ]
        );
    }
    let mut client = connected("server-time");
    client.history(1, "#obby", HistoryRange::Latest, 50);
    let missing = SendFailure::MissingCapability {
        capability: "draft/chathistory".into(),
    };
    assert_eq!(
        ends(&hear(&mut client, &[])),
        [(Some(1), Err(missing.clone()))]
    );
}

#[test]
fn a_reconnect_asks_each_channel_what_it_missed_and_the_server_who_wrote_to_us() {
    let mut client = connected(CAPS);
    hear(
        &mut client,
        &[
            "@time=2026-01-01T11:00:00.000Z :me!u@h JOIN #quiet",
            "@time=2026-01-01T12:05:00.000Z;msgid=dm :bob!u@h PRIVMSG me :psst",
        ],
    );
    reconnect(&mut client, CAPS);
    let lines = asked(&mut client);
    assert_eq!(lines[0], "CHATHISTORY LATEST #obby msgid=last 100");
    assert!(
        lines[1].starts_with("CHATHISTORY TARGETS timestamp=2026-01-01T12:05:00.000Z timestamp="),
        "{lines:?}"
    );
    assert_eq!(
        lines.len(),
        2,
        "a channel we never heard has nowhere to resume"
    );

    hear(
        &mut client,
        &[
            ":s BATCH +t draft/chathistory-targets",
            "@batch=t :s CHATHISTORY TARGETS #obby 2026-01-01T13:00:00.000Z",
            "@batch=t :s CHATHISTORY TARGETS bob 2026-01-01T13:00:00.000Z",
            "@batch=t :s CHATHISTORY TARGETS amy 2026-01-01T13:00:00.000Z",
            ":s BATCH -t",
        ],
    );
    assert_eq!(
        asked(&mut client),
        [
            "CHATHISTORY LATEST bob msgid=dm 100",
            "CHATHISTORY LATEST amy timestamp=2026-01-01T12:05:00.000Z 100"
        ]
    );
    let events = hear_page(&mut client, "amy", 0, 1);
    assert_eq!(ends(&events), [(None, Ok(1))]);
    assert_eq!(held(&client, "amy"), ["page 0"]);
}

#[test]
fn we_catch_up_from_the_last_thing_somebody_said() {
    let mut client = connected(CAPS);
    hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z;msgid=join :amy!u@h JOIN #obby",
            "@time=2026-01-01T12:02:00.000Z;msgid=topic :amy!u@h TOPIC #obby :hi",
            ":me!u@h JOIN #new",
            "@time=2026-01-01T12:00:00.000Z;msgid=only :bob!u@h JOIN #new",
            "@time=2026-01-01T12:03:00.000Z;msgid=quit :amy!u@h QUIT :bye",
        ],
    );
    reconnect(&mut client, CAPS);
    let lines = asked(&mut client);
    assert_eq!(
        lines[0], "CHATHISTORY LATEST #new timestamp=2026-01-01T12:00:00.000Z 100",
        "a server may not know the id of a row that is no message"
    );
    assert_eq!(lines[1], "CHATHISTORY LATEST #obby msgid=last 100");
}

#[test]
fn a_chat_the_host_asks_about_goes_before_the_ones_we_catch_up() {
    let mut client = connected(CAPS);
    for n in 0..30 {
        hear(
            &mut client,
            &[
                &format!(":me!u@h JOIN #c{n}"),
                &format!("@msgid=m{n} :bob!u@h PRIVMSG #c{n} :hi"),
            ],
        );
    }
    reconnect(&mut client, CAPS);
    let at_once = asked(&mut client).len();
    assert!(at_once < 31, "a burst this long gets us disconnected");

    client.history(1, "#c29", HistoryRange::Latest, 50);
    let mut later = Vec::new();
    for second in 1..120 {
        client.tick(at(second * 1_000));
        later.extend(asked(&mut client));
        hear(&mut client, &[":s PONG s :still here"]);
    }
    assert_eq!(later[0], "CHATHISTORY LATEST #c29 * 50");
    assert_eq!(at_once + later.len(), 33, "each channel, bob, and the host");
}

#[test]
fn more_missed_than_one_page_leaves_a_gap_the_host_can_fill() {
    let mut client = connected(CAPS);
    hear(&mut client, &[":s 005 me CHATHISTORY=3 :are supported"]);
    reconnect(&mut client, CAPS);
    let live = "@time=2026-01-01T23:00:00.000Z;msgid=live :bob!u@h PRIVMSG #obby :live";
    hear(&mut client, &[live]);
    let events = hear_page(&mut client, "#obby", 5, 3);
    assert_eq!(
        gaps(&events),
        [("#obby", time("12:00"), time("13:05"))],
        "what we heard while we waited does not hide it"
    );
    client.history(1, "#obby", HistoryRange::Latest, 3);
    assert_eq!(gaps(&hear_page(&mut client, "#obby", 60, 3)), []);
}

#[test]
fn a_page_that_reaches_what_we_hold_leaves_no_gap() {
    let mut client = connected(CAPS);
    hear(&mut client, &[":s 005 me CHATHISTORY=3 :are supported"]);
    reconnect(&mut client, CAPS);
    assert_eq!(gaps(&hear_page(&mut client, "#obby", 0, 2)), []);

    reconnect(&mut client, CAPS);
    let mut whole = page("#obby", 60, 3);
    whole[0] = "@draft/chathistory-end :s BATCH +h chathistory #obby".into();
    let whole: Vec<&str> = whole.iter().map(String::as_str).collect();
    assert_eq!(gaps(&hear(&mut client, &whole)), []);
}

#[test]
fn a_catch_up_that_fails_leaves_a_gap_and_one_cut_short_starts_over() {
    let mut client = connected(CAPS);
    reconnect(&mut client, CAPS);
    let live = "@time=2026-01-01T23:00:00.000Z;msgid=live :bob!u@h PRIVMSG #obby :live";
    hear(&mut client, &[live]);
    written(&mut client);
    reconnect(&mut client, CAPS);
    assert_eq!(
        asked(&mut client)[0],
        "CHATHISTORY LATEST #obby msgid=last 100",
        "the page before never came, so we still miss what it held"
    );
    let events = hear(
        &mut client,
        &[":s FAIL CHATHISTORY MESSAGE_ERROR LATEST #obby :History too large to deliver"],
    );
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("23:00"))]);
    assert_eq!(ends(&events), [], "the host did not ask");
}

/// Messages as a host kept them from an earlier run, each with its text as its id.
fn stored(messages: &[(&str, &str)]) -> Vec<ChatMessage> {
    let mut client = Client::new(Config::new("me"));
    for (text, clock) in messages {
        let line =
            format!("@time=2026-01-01T{clock}:00.000Z;msgid={text} :bob!u@h PRIVMSG me :{text}");
        hear(&mut client, &[&line]);
    }
    let held = client.messages("bob", None, 1_000);
    held.into_iter().cloned().collect()
}

#[test]
fn a_restored_client_shows_its_chats_and_catches_up_from_them() {
    let mut client = Client::new(Config::new("me"));
    client.restore(vec![
        SavedTarget {
            name: "#a[1]".into(),
            is_channel: true,
            key: Some("secret".into()),
            topic: Some("welcome".into()),
            read_marker: ReadMarker::At {
                time_ms: time("12:00"),
            },
            messages: stored(&[("a", "12:00"), ("b", "12:01")]),
        },
        SavedTarget {
            name: "^room".into(),
            is_channel: true,
            ..SavedTarget::default()
        },
        SavedTarget {
            name: "bob".into(),
            messages: stored(&[("dm", "12:02")]),
            ..SavedTarget::default()
        },
    ]);
    let targets = client.targets();
    let names: Vec<(&str, bool, u32)> = targets
        .iter()
        .map(|target| (target.name.as_str(), target.is_channel, target.unread))
        .collect();
    assert_eq!(
        names,
        [("#a[1]", true, 1), ("^room", true, 0), ("bob", false, 1)]
    );
    assert_eq!(held(&client, "#a[1]"), ["a", "b"]);

    register(&mut client, CAPS);
    let lines = written(&mut client);
    assert!(
        lines.contains(&"JOIN #a[1] secret".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"JOIN ^room".to_string()), "{lines:?}");
    assert!(lines.contains(&"CHATHISTORY LATEST #a[1] msgid=b 100".to_string()));

    hear(
        &mut client,
        &[
            ":s 005 me CASEMAPPING=ascii CHANTYPES=#^ :are supported",
            ":me!u@h JOIN #a[1]",
            "@time=2026-01-01T12:00:00.000Z;msgid=c :bob!u@h PRIVMSG #a[1] :c",
        ],
    );
    assert_eq!(
        held(&client, "#a[1]"),
        ["a", "c", "b"],
        "a new message never takes the place of a stored one"
    );
    assert_eq!(client.targets().len(), 3);
}

#[test]
fn the_tail_we_keep_is_short_whatever_a_host_restores() {
    let mut client = Client::new(Config {
        retention: 3,
        ..Config::new("me")
    });
    client.restore(vec![SavedTarget {
        name: "bob".into(),
        messages: stored(&[
            ("a", "12:00"),
            ("b", "12:01"),
            ("c", "12:02"),
            ("d", "12:03"),
        ]),
        ..SavedTarget::default()
    }]);
    assert_eq!(held(&client, "bob"), ["b", "c", "d"]);
    assert_eq!(Config::new("me").retention, 500);
}
