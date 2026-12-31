//! Asking for history, catching up after a dropped link, and starting from what a host stored.

use super::{NOW, hear, hear_at, register, registered, written};
use obby_client::{
    ChatMessage, Client, Command, Config, Event, HistoryPoint, HistoryRange, MessageEdit,
    ModelChange, Now, ReadMarker, SavedTarget, SendFailure, SendOptions,
};

const CAPS: &str = "server-time message-tags batch draft/chathistory";
const LABELS: &str = "server-time message-tags batch draft/chathistory labeled-response";

/// A client in `#obby` that heard one message there, at 12:00.
fn connected(caps: &str) -> Client {
    let mut client = registered(caps);
    hear(
        &mut client,
        &[
            ":s BATCH +t draft/chathistory-targets",
            ":s BATCH -t",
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

/// The same on a server that refuses to list the chats, so that we ask about each.
fn asked_of_each(client: &mut Client, now: Now) -> Vec<String> {
    let mut lines = asked(client);
    lines.retain(|line| {
        let is_list = line.contains("TARGETS");
        if is_list {
            hear_at(
                client,
                now,
                &[":s FAIL CHATHISTORY INVALID_PARAMS TARGETS :No"],
            );
        }
        !is_list
    });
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

fn moment(clock: &str) -> HistoryPoint {
    HistoryPoint {
        msgid: None,
        time_ms: time(clock),
    }
}

fn said(msgid: &str, clock: &str) -> HistoryPoint {
    HistoryPoint {
        msgid: Some(msgid.into()),
        ..moment(clock)
    }
}

/// The stretch each page covers.
fn covered(events: &[Event]) -> Vec<(u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::HistoryPage {
                after_ms,
                before_ms,
                ..
            } => Some((*after_ms, *before_ms)),
            _ => None,
        })
        .collect()
}

fn reconnect(client: &mut Client, caps: &str) {
    client.handle_disconnected();
    register(client, caps);
}

#[test]
fn each_range_asks_for_its_side_of_a_message_or_a_moment() {
    let m1 = || said("m1", "12:30");
    let noon = || moment("12:00");
    let ranges = [
        (HistoryRange::Latest, "LATEST #obby *"),
        (
            HistoryRange::Before { at: m1() },
            "BEFORE #obby timestamp=2026-01-01T12:30:00.011Z",
        ),
        (
            HistoryRange::After { at: m1() },
            "AFTER #obby timestamp=2026-01-01T12:29:59.989Z",
        ),
        (
            HistoryRange::After { at: noon() },
            "AFTER #obby timestamp=2026-01-01T11:59:59.989Z",
        ),
        (HistoryRange::Around { at: m1() }, "AROUND #obby msgid=m1"),
        (
            HistoryRange::Between {
                from: noon(),
                to: m1(),
            },
            "BETWEEN #obby timestamp=2026-01-01T11:59:59.989Z timestamp=2026-01-01T12:30:00.011Z",
        ),
        (
            HistoryRange::Between {
                from: m1(),
                to: noon(),
            },
            "BETWEEN #obby timestamp=2026-01-01T12:30:00.011Z timestamp=2026-01-01T11:59:59.989Z",
        ),
    ];
    for (range, wire) in ranges {
        let mut client = connected(CAPS);
        client.send(
            Command::History {
                id: 1,
                target: "#obby".into(),
                range,
                limit: 50,
            },
            NOW,
        );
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
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    client.send(
        Command::History {
            id: 2,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 0,
        },
        NOW,
    );
    hear(&mut client, &[":s 005 me CHATHISTORY=0 :are supported"]);
    client.send(
        Command::History {
            id: 3,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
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
fn a_page_is_one_event_and_an_older_one_stays_out_of_the_tail_we_hold() {
    let mut client = connected(CAPS);
    let before = HistoryRange::Before {
        at: said("last", "12:00"),
    };
    client.send(
        Command::History {
            id: 7,
            target: "#obby".into(),
            range: before,
            limit: 50,
        },
        NOW,
    );
    let older = [
        ":s BATCH +h chathistory #obby",
        "@batch=h;time=2026-01-01T10:00:00.000Z;msgid=old :bob!u@h PRIVMSG #obby :older",
        ":s BATCH -h",
    ];
    let events = hear(&mut client, &older);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(ends(&events), [(Some(7), Ok(1))]);
    assert_eq!(held(&client, "#obby"), ["before"]);

    client.send(
        Command::History {
            id: 8,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    assert_eq!(
        ends(&hear_page(&mut client, "#obby", 0, 2)),
        [(Some(8), Ok(2))]
    );
    assert_eq!(held(&client, "#obby"), ["before", "page 0", "page 1"]);
}

#[test]
fn a_page_as_long_as_the_server_allows_is_full_even_when_it_says_so_after_we_asked() {
    let mut client = Client::new(Config::new("me"));
    client.restore(
        vec![SavedTarget {
            name: "#obby".into(),
            is_channel: true,
            messages: stored(&[("a", "12:00")]),
            ..SavedTarget::default()
        }],
        None,
    );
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
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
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
fn without_an_echo_history_gives_our_own_message_its_id_and_shows_it_once() {
    let mut client = connected(CAPS);
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "hello".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    hear(&mut client, &[":s PONG s :obby-sent-0-1"]);
    let key = client.messages("#obby", None, 1)[0].key;
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    let events = hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2026-01-01T09:00:00.000Z;msgid=old :me!u@h PRIVMSG #obby :hello",
            "@batch=h;time=2026-01-01T12:00:01.000Z;msgid=new :me!u@h PRIVMSG #obby :hello",
            "@batch=h;time=2026-01-01T12:00:02.000Z;msgid=more :me!u@h PRIVMSG #obby :hello",
            ":s BATCH -h",
        ],
    );
    let [Event::HistoryPage { messages, .. }] = events.as_slice() else {
        panic!("one page: {events:?}");
    };
    let is_ours: Vec<bool> = messages.iter().map(|message| message.key == key).collect();
    assert_eq!(is_ours, [false, true, false]);
    let ids = client.messages("#obby", None, 9);
    let mut ids: Vec<&str> = ids.iter().filter_map(|m| m.msgid.as_deref()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["last", "more", "new", "old"]);
}

#[test]
fn a_page_holds_its_own_edits_and_lists_the_ones_for_other_messages() {
    let mut client = connected(CAPS);
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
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
            change: ModelChange::ReadMarkerMoved { unread: 2, .. },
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
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    let hidden = [
        ":s BATCH +h chathistory #obby",
        "@batch=h;+draft/react=👍;+draft/reply=gone :amy!u@h TAGMSG #obby",
        ":s BATCH -h",
    ];
    assert_eq!(is_empty(&hear(&mut client, &hidden)), Some(false));

    client.send(
        Command::History {
            id: 2,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    let nothing = [":s BATCH +h chathistory #obby", ":s BATCH -h"];
    assert_eq!(is_empty(&hear(&mut client, &nothing)), Some(true));

    written(&mut client);
    client.send(
        Command::History {
            id: 3,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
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
        client.send(
            Command::History {
                id: 1,
                target: "#obby".into(),
                range: HistoryRange::Latest,
                limit: 50,
            },
            at(1_000),
        );
        client.send(
            Command::History {
                id: 2,
                target: "bob".into(),
                range: HistoryRange::Latest,
                limit: 50,
            },
            at(1_000),
        );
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

        client.send(
            Command::History {
                id: 3,
                target: "#obby".into(),
                range: HistoryRange::Latest,
                limit: 50,
            },
            at(1_000),
        );
        assert!(client.poll_timeout().unwrap_or_default() <= 31_000);
        client.tick(at(31_000));
        assert_eq!(
            ends(&hear(&mut client, &[])),
            [(Some(3), Err(SendFailure::Unanswered))]
        );

        client.send(
            Command::History {
                id: 4,
                target: "#obby".into(),
                range: HistoryRange::Latest,
                limit: 50,
            },
            at(31_000),
        );
        client.handle_disconnected();
        client.send(
            Command::History {
                id: 5,
                target: "#obby".into(),
                range: HistoryRange::Latest,
                limit: 50,
            },
            at(31_000),
        );
        assert_eq!(
            ends(&hear(&mut client, &[])),
            [
                (Some(4), Err(SendFailure::Disconnected)),
                (Some(5), Err(SendFailure::Disconnected))
            ]
        );
    }
    let mut client = connected("server-time");
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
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
    assert_eq!(
        lines[0],
        "CHATHISTORY LATEST #obby timestamp=2026-01-01T11:59:59.989Z 100"
    );
    assert!(
        lines[1].starts_with("CHATHISTORY TARGETS timestamp=2026-01-01T12:04:59.989Z timestamp="),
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
    client.tick(at(10_000));
    assert_eq!(
        asked(&mut client),
        [
            "CHATHISTORY LATEST bob timestamp=2026-01-01T12:04:59.989Z 100",
            "CHATHISTORY LATEST amy timestamp=2026-01-01T12:04:59.989Z 100"
        ]
    );
    let events = hear_page(&mut client, "amy", 0, 1);
    assert_eq!(ends(&events), [(None, Ok(1))]);
    assert_eq!(held(&client, "amy"), ["page 0"]);
}

#[test]
fn a_new_client_asks_who_ever_wrote_to_us() {
    let mut client = Client::new(Config::new("me"));
    client.handle_connected(true, NOW);
    hear(
        &mut client,
        &[
            &format!(":s CAP * LS :{CAPS}"),
            &format!(":s CAP * ACK :{CAPS}"),
            ":s 001 me :Welcome",
        ],
    );
    let lines = asked(&mut client);
    let since = "CHATHISTORY TARGETS timestamp=1970-01-01T00:00:00.000Z ";
    assert!(lines[0].starts_with(since), "{lines:?}");
}

#[test]
fn we_catch_up_by_the_clock_of_the_server() {
    let mut client = connected(CAPS);
    let now = Now {
        monotonic_ms: 0,
        unix_ms: time("12:30"),
    };
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "with our own time".into(),
            options: SendOptions::default(),
        },
        now,
    );
    hear(&mut client, &[":s PONG s :obby-sent-0-1"]);
    assert_eq!(held(&client, "#obby"), ["before", "with our own time"]);
    reconnect(&mut client, CAPS);
    assert_eq!(
        asked(&mut client)[0],
        "CHATHISTORY LATEST #obby timestamp=2026-01-01T11:59:59.989Z 100"
    );
}

#[test]
fn a_list_of_chats_that_is_cut_off_says_nothing_about_the_ones_it_leaves_out() {
    for (tag, is_cut) in [("", true), ("@draft/chathistory-end ", false)] {
        let mut client = connected(CAPS);
        hear(
            &mut client,
            &[
                ":s 005 me CHATHISTORY=1 :are supported",
                "@time=2026-01-01T12:05:00.000Z;msgid=dm :bob!u@h PRIVMSG me :psst",
            ],
        );
        reconnect(&mut client, CAPS);
        hear(&mut client, &[":s 005 me CHATHISTORY=1 :are supported"]);
        written(&mut client);
        hear(
            &mut client,
            &[
                &format!("{tag}:s BATCH +t draft/chathistory-targets"),
                "@batch=t :s CHATHISTORY TARGETS amy 2026-01-01T13:00:00.000Z",
                ":s BATCH -t",
            ],
        );
        client.tick(at(10_000));
        let lines = asked(&mut client);
        for more in [
            "CHATHISTORY LATEST bob ",
            "CHATHISTORY TARGETS timestamp=2026-01-01T12:59:59.999Z ",
        ] {
            let is_asked = lines.iter().any(|line| line.starts_with(more));
            assert_eq!(is_asked, is_cut, "{more} in {lines:?}");
        }
    }
}

#[test]
fn a_person_whose_page_never_came_is_found_again_on_the_next_connection() {
    let mut client = connected(CAPS);
    reconnect(&mut client, CAPS);
    hear(
        &mut client,
        &[
            ":s BATCH +t draft/chathistory-targets",
            "@batch=t :s CHATHISTORY TARGETS amy 2026-01-01T13:00:00.000Z",
            ":s BATCH -t",
            "@time=2026-01-01T14:00:00.000Z :bob!u@h PRIVMSG #obby :later",
        ],
    );
    written(&mut client);
    reconnect(&mut client, CAPS);
    let lines = asked(&mut client);
    let since = "CHATHISTORY TARGETS timestamp=2026-01-01T11:59:59.989Z ";
    assert!(
        lines.iter().any(|line| line.starts_with(since)),
        "{lines:?}"
    );
}

#[test]
fn a_list_of_chats_answers_one_question_of_ours() {
    let mut client = connected(CAPS);
    reconnect(&mut client, CAPS);
    let refusal = ":s FAIL CHATHISTORY MESSAGE_ERROR TARGETS :try again later";
    hear(&mut client, &[refusal]);
    written(&mut client);
    let list = [
        ":s BATCH +t draft/chathistory-targets",
        "@batch=t :s CHATHISTORY TARGETS amy 2026-01-01T13:00:00.000Z",
        ":s BATCH -t",
    ];
    hear(&mut client, &list);
    assert_eq!(asked(&mut client), [] as [&str; 0]);

    reconnect(&mut client, CAPS);
    written(&mut client);
    hear(&mut client, &list);
    assert_eq!(asked(&mut client).len(), 1);
}

#[test]
fn we_catch_up_with_a_thousand_chats_and_the_next_connection_asks_about_the_others() {
    let mut client = connected(CAPS);
    for n in 0..10 {
        hear(&mut client, &[&format!(":friend{n}!u@h PRIVMSG me :hi")]);
    }
    reconnect(&mut client, CAPS);
    let since = asked(&mut client).remove(1);
    hear(&mut client, &[":s BATCH +t draft/chathistory-targets"]);
    for n in 0..1_000 {
        let line = format!("@batch=t :s CHATHISTORY TARGETS n{n} 2026-01-01T13:00:00.000Z");
        hear(&mut client, &[&line]);
    }
    hear(&mut client, &[":s BATCH -t"]);
    let mut lines = 1;
    for second in 0..1_200 {
        hear_at(&mut client, at(second * 1_000), &[":s PONG s"]);
        client.tick(at(second * 1_000));
        lines += asked(&mut client).len();
    }
    assert_eq!(lines, 1_000);
    client.handle_disconnected();
    register(&mut client, CAPS);
    assert!(asked(&mut client).contains(&since));
}

fn in_many_channels() -> Client {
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
    client
}

#[test]
fn a_chat_the_host_asks_about_goes_before_the_ones_we_catch_up() {
    let mut client = in_many_channels();
    reconnect(&mut client, CAPS);
    let at_once = asked(&mut client).len();
    assert!(at_once < 31, "a burst this long gets us disconnected");

    client.send(
        Command::History {
            id: 1,
            target: "#c29".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    let mut later = Vec::new();
    for second in 1..120 {
        let now = at(second * 1_000);
        client.tick(now);
        later.extend(asked_of_each(&mut client, now));
        hear_at(&mut client, now, &[":s PONG s :still here"]);
    }
    assert_eq!(later[0], "CHATHISTORY LATEST #c29 * 50");
    assert_eq!(at_once + later.len(), 32, "each channel and the host");
}

#[test]
fn more_missed_than_one_page_leaves_a_gap_the_host_can_fill() {
    let mut client = connected(CAPS);
    hear(&mut client, &[":s 005 me CHATHISTORY=3 :are supported"]);
    reconnect(&mut client, CAPS);
    let events = hear_page(&mut client, "#obby", 5, 3);
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("13:05"))]);
    assert_eq!(covered(&events)[0].0, time("13:05"));
    let missing = HistoryRange::Between {
        from: moment("12:00"),
        to: moment("13:05"),
    };
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: missing,
            limit: 3,
        },
        NOW,
    );
    assert_eq!(gaps(&hear_page(&mut client, "#obby", 3, 2)), []);
    let whole = ["before", "page 3", "page 4", "page 5", "page 6", "page 7"];
    assert_eq!(held(&client, "#obby"), whole);
    let unread = client.targets()[0].unread;
    assert_eq!(unread, 6, "what we missed is news wherever it was");
}

#[test]
fn a_gap_comes_right_before_the_first_message_behind_it_and_its_page_closes_it() {
    let mut client = connected(CAPS);
    reconnect(&mut client, CAPS);
    let live = |minute: u8| {
        format!(
            "@time=2026-01-01T23:{minute:02}:00.000Z;msgid=l{minute} :bob!u@h PRIVMSG #obby :live"
        )
    };
    let events = hear(&mut client, &[&live(0), &live(1)]);
    assert!(
        matches!(
            events[..],
            [
                Event::HistoryGap { .. },
                Event::ModelChanged { .. },
                Event::ModelChanged { .. }
            ]
        ),
        "{events:?}"
    );
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("23:00"))]);

    let events = hear_page(&mut client, "#obby", 0, 1);
    assert_eq!(gaps(&events), []);
    let (after_ms, before_ms) = covered(&events)[0];
    assert!(after_ms < time("12:00") && time("23:01") < before_ms);
}

#[test]
fn a_whole_list_without_a_chat_closes_the_gap_we_told_of() {
    let live = "@time=2026-01-01T23:00:00.000Z;msgid=l :bob!u@h PRIVMSG me :live";
    for (is_told, listed) in [(true, "amy"), (true, "bob"), (false, "amy")] {
        let mut client = connected(CAPS);
        let before = "@time=2026-01-01T12:05:00.000Z;msgid=dm :bob!u@h PRIVMSG me :psst";
        hear(&mut client, &[before]);
        reconnect(&mut client, CAPS);
        let events = hear(&mut client, &[live][..usize::from(is_told)]);
        assert_eq!(!gaps(&events).is_empty(), is_told);

        let events = hear(
            &mut client,
            &[
                ":s BATCH +t draft/chathistory-targets",
                &format!("@batch=t :s CHATHISTORY TARGETS {listed} 2026-01-01T13:00:00.000Z"),
                ":s BATCH -t",
            ],
        );
        let is_closed = is_told && listed != "bob";
        assert_eq!(covered(&events).len(), usize::from(is_closed), "{events:?}");
        if let [
            Event::HistoryPage {
                id,
                target,
                messages,
                is_empty,
                after_ms,
                before_ms,
                ..
            },
        ] = events.as_slice()
        {
            assert_eq!((id, target.as_str()), (&None, "bob"));
            assert!(messages.is_empty() && !is_empty);
            assert!(*after_ms < time("12:05") && time("23:00") < *before_ms);
        }
        let unlisted = "@time=2026-01-01T23:30:00.000Z :bob!u@h PRIVMSG me :more";
        let is_open = listed == "bob" && !is_told;
        assert_eq!(!gaps(&hear(&mut client, &[unlisted])).is_empty(), is_open);
    }
}

#[test]
fn a_gap_in_front_of_our_own_message_is_closed_too() {
    let mut client = connected("server-time batch draft/chathistory");
    let before = "@time=2026-01-01T12:05:00.000Z :bob!u@h PRIVMSG me :psst";
    hear(&mut client, &[before]);
    reconnect(&mut client, "server-time batch draft/chathistory");
    let now = Now {
        monotonic_ms: 0,
        unix_ms: time("23:00"),
    };
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        now,
    );
    let sent = ":s PONG s :obby-sent-0-1";
    let gap = ("bob", time("12:05"), time("23:00"));
    assert_eq!(gaps(&hear_at(&mut client, now, &[sent])), [gap]);
    let list = [":s BATCH +t draft/chathistory-targets", ":s BATCH -t"];
    assert_eq!(covered(&hear(&mut client, &list)).len(), 1);
}

#[test]
fn a_server_without_history_leaves_the_gap_to_the_host() {
    let mut client = connected("server-time");
    reconnect(&mut client, "server-time");
    let live = "@time=2026-01-01T23:00:00.000Z :bob!u@h PRIVMSG #obby :live";
    let events = hear(&mut client, &[live]);
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("23:00"))]);
    assert_eq!(asked(&mut client), [] as [String; 0]);
}

#[test]
fn a_page_says_which_stretch_it_holds_everything_of() {
    let noon = || moment("12:00");
    let night = || moment("22:00");
    let now = time("23:00") + 1;
    let (first, last) = (time("13:00"), time("13:01"));
    let between = |from, to| HistoryRange::Between { from, to };
    let cases = [
        (HistoryRange::Latest, (0, now), (first, now)),
        (
            HistoryRange::Before { at: night() },
            (0, time("22:00")),
            (first, time("22:00")),
        ),
        (
            HistoryRange::After { at: noon() },
            (time("12:00"), now),
            (time("12:00"), last),
        ),
        (
            HistoryRange::Around { at: noon() },
            (time("12:00"), last),
            (time("12:00"), last),
        ),
        (
            between(noon(), night()),
            (time("12:00"), time("22:00")),
            (time("12:00"), last),
        ),
        (
            between(night(), noon()),
            (time("12:00"), time("22:00")),
            (first, time("22:00")),
        ),
    ];
    for (range, whole, cut_off) in cases {
        for (limit, stretch) in [(3, whole), (2, cut_off)] {
            let mut client = connected(CAPS);
            let live = "@time=2026-01-01T23:00:00.000Z :bob!u@h PRIVMSG #obby :live";
            hear(&mut client, &[live]);
            client.send(
                Command::History {
                    id: 1,
                    target: "#obby".into(),
                    range: range.clone(),
                    limit,
                },
                NOW,
            );
            let events = hear_page(&mut client, "#obby", 0, 2);
            assert_eq!(covered(&events), [stretch], "{range:?} {limit}");
        }
    }
}

#[test]
fn an_answer_goes_to_the_request_it_is_for() {
    let mut client = connected(LABELS);
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        at(0),
    );
    let label = asked(&mut client)[0]
        .split([' ', '='])
        .nth(1)
        .map(ToString::to_string)
        .unwrap_or_default();
    client.tick(at(30_000));
    client.send(
        Command::History {
            id: 2,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        at(30_000),
    );
    let mut late = page("#obby", 0, 1);
    late[0] = format!("@label={label} {}", late[0]);
    let late: Vec<&str> = late.iter().map(String::as_str).collect();
    assert_eq!(
        ends(&hear_at(&mut client, at(30_000), &late)),
        [(Some(1), Err(SendFailure::Unanswered)), (None, Ok(1))],
        "we stopped waiting for the first one"
    );

    let mut client = connected(CAPS);
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 1,
        },
        at(0),
    );
    client.tick(at(30_000));
    client.send(
        Command::History {
            id: 2,
            target: "#obby".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        at(30_000),
    );
    let mut events = hear_page(&mut client, "#obby", 1, 1);
    events.extend(hear_page(&mut client, "#obby", 0, 2));
    let failed = (Some(1), Err(SendFailure::Unanswered));
    assert_eq!(
        ends(&events),
        [failed, (None, Ok(1)), (Some(2), Ok(2))],
        "without a label the first answer is for the first request"
    );

    let mut client = in_many_channels();
    reconnect(&mut client, CAPS);
    client.send(
        Command::History {
            id: 1,
            target: "#c29".into(),
            range: HistoryRange::Latest,
            limit: 50,
        },
        NOW,
    );
    let mut second = 0;
    while !asked_of_each(&mut client, at(second * 1_000))
        .iter()
        .any(|line| line.contains("#c29 timestamp"))
    {
        second += 1;
        client.tick(at(second * 1_000));
    }
    let first = hear_page(&mut client, "#c29", 0, 1);
    let ids = [first, hear_page(&mut client, "#c29", 1, 1)].map(|events| ends(&events)[0].0);
    assert_eq!(ids, [Some(1), None], "in the order the requests went out");
}

#[test]
fn a_channel_that_gets_another_name_is_still_caught_up_with() {
    let mut client = in_many_channels();
    reconnect(&mut client, CAPS);
    let mut second = 0;
    let mut asked_next = |client: &mut Client| loop {
        second += 1;
        client.tick(at(second * 1_000));
        let lines = asked_of_each(client, at(second * 1_000));
        let names = lines.iter().filter_map(|line| line.split(' ').nth(2));
        let names: Vec<String> = names.map(ToString::to_string).collect();
        if !names.is_empty() {
            return names;
        }
    };
    let first = asked_next(&mut client);
    assert_eq!(first[0], "#c0");
    assert!(!first.contains(&"#c9".to_string()), "it still waits");
    hear(
        &mut client,
        &[":s RENAME #c0 #first", ":s RENAME #c9 #last"],
    );
    let mut later = Vec::new();
    while !later.contains(&"#last".to_string()) {
        later.extend(asked_next(&mut client));
        assert!(!later.contains(&"#c9".to_string()));
    }
    for name in ["#first", "#last"] {
        let page = hear_page(&mut client, name, 0, 1);
        let (after_ms, _) = covered(&page)[0];
        assert!(after_ms > 0, "{name} is the answer to what we asked");
    }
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
        "CHATHISTORY LATEST #obby timestamp=2026-01-01T11:59:59.989Z 100",
        "the page before never came, so we still miss what it held"
    );
    let events = hear(
        &mut client,
        &[
            ":s FAIL CHATHISTORY MESSAGE_ERROR TARGETS :Not now",
            ":s FAIL CHATHISTORY MESSAGE_ERROR LATEST #obby :History too large to deliver",
        ],
    );
    assert_eq!(ends(&events), [], "the host did not ask");
    let later = "@time=2026-01-01T23:30:00.000Z;msgid=later :bob!u@h PRIVMSG #obby :later";
    let events = hear(&mut client, &[later]);
    assert_eq!(gaps(&events), [("#obby", time("12:00"), time("23:30"))]);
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
    client.restore(
        vec![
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
        ],
        None,
    );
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
        lines.contains(&"JOIN #a[1],^room secret".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(
            &"CHATHISTORY LATEST #a[1] timestamp=2026-01-01T12:00:59.989Z 100".to_string()
        )
    );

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
    client.restore(
        vec![SavedTarget {
            name: "bob".into(),
            messages: stored(&[
                ("a", "12:00"),
                ("b", "12:01"),
                ("c", "12:02"),
                ("d", "12:03"),
            ]),
            ..SavedTarget::default()
        }],
        None,
    );
    assert_eq!(held(&client, "bob"), ["b", "c", "d"]);
    assert_eq!(Config::new("me").retention, 500);
}
