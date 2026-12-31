//! What is unread follows from how far we read, whichever of the two arrives last.

use super::{NOW, hear, register, registered, written};
use obby_client::{
    Client, Command, Config, Event, ModelChange, ReadMarker, SavedTarget, TargetSummary,
};

const CAPS: &str = "server-time batch draft/chathistory draft/read-marker";

/// A client in `#obby` since noon, logged in when it has an account.
fn connected(caps: &str, account: Option<&str>) -> Client {
    let mut client = registered(caps);
    if let Some(account) = account {
        log_in(&mut client, account);
    }
    let join = "@time=2026-01-01T12:00:00.000Z :me!u@h JOIN #obby";
    hear(&mut client, &[join]);
    written(&mut client);
    client
}

fn log_in(client: &mut Client, account: &str) {
    let login = format!(":s 900 me me!u@h {account} :You are now logged in");
    hear(client, &[&login]);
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
                    ModelChange::ReadMarkerMoved {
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
fn a_chat_past_its_retention_counts_what_we_still_hold() {
    let mut client = Client::new(Config {
        retention: 3,
        ..Config::new("me")
    });
    register(&mut client, CAPS);
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    let lines: Vec<String> = (1..=5)
        .map(|n| format!("@time=2026-01-01T12:0{n}:00.000Z :bob!u@h PRIVMSG #obby :me {n}"))
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    hear(&mut client, &lines);
    assert_eq!(counts(&client, "#obby"), (3, 3));

    let marker = ":s MARKREAD #obby timestamp=2026-01-01T12:04:00.000Z";
    let next = "@time=2026-01-01T12:06:00.000Z :bob!u@h PRIVMSG #obby :6";
    hear(&mut client, &[marker, next]);
    assert_eq!(
        counts(&client, "#obby"),
        (2, 1),
        "what we read never comes off"
    );

    let old = "@time=2026-01-01T11:00:00.000Z :bob!u@h PRIVMSG #obby :late";
    hear(&mut client, &[old]);
    assert_eq!(counts(&client, "#obby"), (2, 1));

    client.handle_disconnected();
    client.update_config(Config {
        retention: 1,
        ..Config::new("me")
    });
    assert_eq!(counts(&client, "#obby"), (1, 0));
}

#[test]
fn a_notice_from_a_server_is_nothing_to_read() {
    let mut client = connected(CAPS, Some("me"));
    let to_us = ":irc.example.org NOTICE me :we keep logs, me";
    let events = hear(&mut client, &[to_us]);
    assert!(matches!(events.as_slice(), [Event::RawLine { .. }]));
    hear(
        &mut client,
        &[":irc.example.org NOTICE #obby :restarting, me"],
    );
    assert_eq!(client.targets().len(), 1, "a server is nobody to talk to");
    assert_eq!(counts(&client, "#obby"), (0, 0));
    assert_eq!(client.messages("#obby", None, 10).len(), 1);
}

#[test]
fn two_chats_that_become_one_keep_every_message() {
    let mut client = connected(CAPS, Some("me"));
    hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z;msgid=a :bob!u@h PRIVMSG me :one",
            "@time=2026-01-01T12:02:00.000Z;msgid=b :bob_!u@h PRIVMSG me :two",
            "@time=2026-01-01T12:03:00.000Z;msgid=c :bob!u@h PRIVMSG me :three",
            ":s MARKREAD bob timestamp=2026-01-01T12:01:00.000Z",
        ],
    );
    let events = hear(&mut client, &[":bob_!u@h NICK bob"]);
    let text = |client: &Client, target: &str| -> Vec<String> {
        let held = client.messages(target, None, 10);
        held.iter().map(|message| message.text.clone()).collect()
    };
    assert_eq!(text(&client, "bob"), ["one", "two", "three"]);
    assert_eq!(counts(&client, "bob"), (2, 0));
    assert_eq!(moved(&events), [(2, 0)]);

    hear(
        &mut client,
        &[
            ":me!u@h JOIN #new",
            "@time=2026-01-01T12:01:00.000Z :amy!u@h PRIVMSG #new :new",
            "@time=2026-01-01T12:02:00.000Z :amy!u@h PRIVMSG #obby :old",
            ":s RENAME #obby #new",
        ],
    );
    assert_eq!(text(&client, "#new"), ["new", "old"]);
    assert_eq!(counts(&client, "#new"), (2, 0));
}

#[test]
fn the_host_hears_which_chats_become_one_when_the_server_folds_names_another_way() {
    let mut client = connected("server-time", None);
    hear(
        &mut client,
        &[
            ":s 005 me CHANTYPES=# CASEMAPPING=ascii :are supported",
            ":me!u@h JOIN #a[",
            ":me!u@h JOIN #a{",
            "@time=2026-01-01T12:01:00.000Z :amy!u@h PRIVMSG #a[ :one",
            "@time=2026-01-01T12:02:00.000Z :amy!u@h PRIVMSG #a{ :two",
            "@time=2026-01-01T12:01:00.000Z :bob[!u@h PRIVMSG me :one",
            "@time=2026-01-01T12:02:00.000Z :bob{!u@h PRIVMSG me :two",
        ],
    );
    client.handle_disconnected();
    register(&mut client, "server-time");
    let events = hear(
        &mut client,
        &[":s 005 me CASEMAPPING=rfc1459 :are supported"],
    );
    let merged: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change: ModelChange::ChannelRenamed { from, to } | ModelChange::NickChanged { from, to },
            } => Some((&**from, &**to)),
            _ => None,
        })
        .collect();
    assert_eq!(merged, [("#a[", "#a{"), ("bob[", "bob{")]);
    assert_eq!(moved(&events), [(2, 0), (2, 0)]);
}

#[test]
fn what_we_read_while_offline_reaches_the_server_on_the_next_link() {
    let mut client = connected(CAPS, Some("me"));
    client.handle_disconnected();
    client.send(
        Command::MarkRead {
            target: "#obby".into(),
            at_ms: noon_and(5),
        },
        NOW,
    );
    client.handle_disconnected();
    register(&mut client, CAPS);
    log_in(&mut client, "me");
    let sent = "MARKREAD #obby timestamp=2026-01-01T12:05:00.000Z";
    let lines = written(&mut client);
    assert_eq!(lines.iter().filter(|line| **line == sent).count(), 1);
    hear(&mut client, &[&format!(":s {sent}")]);
    client.handle_disconnected();
    register(&mut client, CAPS);
    log_in(&mut client, "me");
    assert!(!written(&mut client).contains(&sent.to_string()));
}

#[test]
fn what_we_read_as_one_identity_is_never_told_for_another() {
    let mut client = Client::new(Config {
        bouncer_network: Some("7".into()),
        ..Config::new("me")
    });
    client.restore(
        vec![SavedTarget {
            name: "#obby".into(),
            is_channel: true,
            ..SavedTarget::default()
        }],
        None,
    );
    client.send(
        Command::MarkRead {
            target: "#obby".into(),
            at_ms: noon_and(5),
        },
        NOW,
    );
    client.update_config(Config::new("me"));
    register(&mut client, CAPS);
    log_in(&mut client, "other");
    let lines = written(&mut client);
    assert!(
        !lines.iter().any(|line| line.contains("MARKREAD")),
        "{lines:?}"
    );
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
        &[":bob!u@h PRIVMSG me :one", ":bob!u@h PRIVMSG me :two"],
    );
    assert_eq!(written(&mut client), ["MARKREAD bob"]);

    client.handle_disconnected();
    register(&mut client, CAPS);
    log_in(&mut client, "me");
    let asked = written(&mut client);
    assert_eq!(
        asked.iter().filter(|line| **line == "MARKREAD bob").count(),
        1
    );
}

#[test]
fn a_conversation_read_to_its_end_is_asked_about_once_something_new_comes() {
    let live = ["@time=2026-01-01T12:05:00.000Z;msgid=c :bob!u@h PRIVMSG me :new"];
    let page = [
        ":s BATCH +h chathistory bob",
        "@batch=h;time=2026-01-01T12:05:00.000Z;msgid=c :bob!u@h PRIVMSG me :new",
        ":s BATCH -h",
    ];
    for new in [&live[..], &page[..]] {
        let mut client = connected(CAPS, Some("me"));
        hear(
            &mut client,
            &[
                "@time=2026-01-01T12:01:00.000Z;msgid=a :bob!u@h PRIVMSG me :read",
                ":s MARKREAD bob timestamp=2026-01-01T12:01:00.000Z",
                "@time=2026-01-01T12:01:00.000Z;msgid=b :amy!u@h PRIVMSG me :unread",
                ":s MARKREAD amy *",
                "@time=2026-01-01T12:01:00.000Z :me!u@h PRIVMSG eve :nobody told us",
            ],
        );
        client.handle_disconnected();
        register(&mut client, CAPS);
        log_in(&mut client, "me");
        let mut asked = written(&mut client);
        asked.retain(|line| line.starts_with("MARKREAD"));
        assert_eq!(asked, ["MARKREAD amy", "MARKREAD eve"]);

        hear(&mut client, new);
        assert_eq!(counts(&client, "bob"), (1, 0));
        assert_eq!(written(&mut client), ["MARKREAD bob"]);
        let read = ":s MARKREAD bob timestamp=2026-01-01T12:05:00.000Z";
        assert_eq!(moved(&hear(&mut client, &[read])), [(0, 0)]);
    }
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
        hear(
            &mut client,
            &[
                "@time=2026-01-01T12:01:00.000Z :bob!u@h PRIVMSG me :one",
                "@time=2026-01-01T12:02:00.000Z :bob!u@h PRIVMSG me :two",
            ],
        );
        client.send(
            Command::MarkRead {
                target: "bob".into(),
                at_ms: noon_and(1),
            },
            NOW,
        );
        assert_eq!(moved(&hear(&mut client, &[])), [(1, 0)]);
        assert_eq!(counts(&client, "bob"), (1, 0));
        assert_eq!(written(&mut client), [] as [String; 0]);
    }
}

#[test]
fn a_marker_we_set_moves_at_once_and_is_told_until_the_server_confirms_it() {
    let mut client = connected(CAPS, Some("me"));
    let time_ms = noon_and(1) + 7;
    client.send(
        Command::MarkRead {
            target: "#obby".into(),
            at_ms: time_ms,
        },
        NOW,
    );
    client.send(
        Command::MarkRead {
            target: "#obby".into(),
            at_ms: time_ms,
        },
        NOW,
    );
    let line = "MARKREAD #obby timestamp=2026-01-01T12:01:00.007Z";
    assert_eq!(written(&mut client), [line]);
    assert_eq!(moved(&hear(&mut client, &[])), [(0, 0)]);
    let read_marker = summary(&client, "#obby").read_marker;
    assert_eq!(read_marker, ReadMarker::At { time_ms });

    let earlier = ":s MARKREAD #obby timestamp=2026-01-01T12:01:00.006Z";
    let confirmed = ":s MARKREAD #OBBY timestamp=2026-01-01T12:01:00.007Z";
    for (answer, tells_again) in [(earlier, true), (confirmed, false)] {
        assert_eq!(moved(&hear(&mut client, &[answer])), []);
        client.handle_disconnected();
        register(&mut client, CAPS);
        log_in(&mut client, "me");
        let lines = written(&mut client);
        let is_told = lines.iter().any(|sent| sent == line);
        assert_eq!(is_told, tells_again, "after {answer}: {lines:?}");
    }
}

#[test]
fn what_we_missed_in_a_conversation_is_unread_without_markers_on_the_server() {
    let caps = "server-time batch draft/chathistory";
    let mut client = connected(caps, None);
    let live = "@time=2026-01-01T12:01:00.000Z;msgid=a :bob!u@h PRIVMSG me :one";
    let nobody = [":s BATCH +t draft/chathistory-targets", ":s BATCH -t", live];
    hear(&mut client, &nobody);
    client.handle_disconnected();
    register(&mut client, caps);
    hear(
        &mut client,
        &[
            ":s BATCH +t draft/chathistory-targets",
            "@batch=t :s CHATHISTORY TARGETS bob 2026-01-01T12:02:00.000Z",
            "@batch=t :s CHATHISTORY TARGETS amy 2026-01-01T12:02:00.000Z",
            ":s BATCH -t",
            ":s BATCH +h chathistory bob",
            "@batch=h;time=2026-01-01T12:01:00.000Z;msgid=a :bob!u@h PRIVMSG me :one",
            "@batch=h;time=2026-01-01T12:02:00.000Z;msgid=b :bob!u@h PRIVMSG me :two",
            ":s BATCH -h",
            ":s BATCH +h chathistory amy",
            "@batch=h;time=2026-01-01T12:02:00.000Z;msgid=c :amy!u@h PRIVMSG me :hi",
            ":s BATCH -h",
        ],
    );
    assert_eq!(counts(&client, "bob"), (2, 0));
    assert_eq!(counts(&client, "amy"), (1, 0));
}

#[test]
fn a_restart_changes_no_count_in_a_channel_we_never_read() {
    let mut client = connected(CAPS, Some("me"));
    let events = hear(
        &mut client,
        &[
            ":s MARKREAD #obby *",
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2025-12-31T12:00:00.000Z;msgid=a :bob!u@h PRIVMSG #obby :before we came",
            ":s BATCH -h",
            "@time=2026-01-01T12:01:00.000Z;msgid=b :bob!u@h PRIVMSG #obby :live",
        ],
    );
    assert_eq!(moved(&events), [(0, 0)]);
    let before = counts(&client, "#obby");
    let messages = client.messages("#obby", None, 9);
    let saved = SavedTarget {
        name: "#obby".into(),
        is_channel: true,
        read_marker: ReadMarker::NeverRead,
        messages: messages.into_iter().cloned().collect(),
        ..SavedTarget::default()
    };
    let mut client = Client::new(Config::new("me"));
    client.restore(vec![saved], None);
    assert_eq!(counts(&client, "#obby"), before);
}

#[test]
fn a_message_that_moves_when_we_came_counts_what_history_has_since_then() {
    let mut client = registered(CAPS);
    let events = hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z :me!u@h JOIN #obby",
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2026-01-01T12:00:10.000Z;msgid=b :bob!u@h PRIVMSG #obby :before, me",
            ":s BATCH -h",
            "@time=2026-01-01T12:00:05.000Z;msgid=a :bob!u@h PRIVMSG #obby :live",
        ],
    );
    let told = events.iter().rev().find_map(|event| match event {
        Event::ModelChanged {
            change: ModelChange::MessageAdded {
                unread, mentions, ..
            },
        } => Some((*unread, *mentions)),
        _ => None,
    });
    assert_eq!(told, Some((2, 1)));
    assert_eq!(counts(&client, "#obby"), (2, 1));
}

#[test]
fn a_reconnect_tells_the_host_what_history_has_since_we_met_somebody() {
    let mut client = registered(CAPS);
    hear(
        &mut client,
        &[
            "@time=2026-01-01T12:01:00.000Z;msgid=a :bob!u@h PRIVMSG me :live",
            ":s BATCH +h chathistory bob",
            "@batch=h;time=2026-01-01T12:02:00.000Z;msgid=b :bob!u@h PRIVMSG me :later",
            ":s BATCH -h",
        ],
    );
    client.handle_disconnected();
    client.handle_connected(true, NOW);
    let ls = format!(":s CAP * LS :{CAPS}");
    let ack = format!(":s CAP * ACK :{CAPS}");
    let events = hear(&mut client, &[&ls, &ack, ":s 001 me :hi"]);
    assert_eq!(moved(&events), [(2, 0)]);
    assert_eq!(counts(&client, "bob"), (2, 0));
}

#[test]
fn a_join_tells_the_host_what_history_has_since_then() {
    let mut client = registered(CAPS);
    client.restore(
        vec![SavedTarget {
            name: "#obby".into(),
            is_channel: true,
            ..SavedTarget::default()
        }],
        None,
    );
    hear(
        &mut client,
        &[
            "@time=1970-01-01T00:00:00.000Z :bob!u@h PRIVMSG #obby :live",
            ":s BATCH +h chathistory #obby",
            "@batch=h;time=2026-01-01T12:02:00.000Z :bob!u@h PRIVMSG #obby :later",
            ":s BATCH -h",
        ],
    );
    assert_eq!(counts(&client, "#obby"), (1, 0));
    let join = "@time=2026-01-01T12:01:00.000Z :me!u@h JOIN #obby";
    assert_eq!(moved(&hear(&mut client, &[join])), [(2, 0)]);
    assert_eq!(counts(&client, "#obby"), (2, 0));
}

fn say_to_us(client: &mut Client, words: &[&str], masks: &[&str]) -> Vec<Event> {
    written(client);
    let owned = |texts: &[&str]| texts.iter().map(ToString::to_string).collect();
    client.send(
        Command::SetHighlights {
            words: owned(words),
        },
        NOW,
    );
    client.send(
        Command::SetIgnored {
            masks: owned(masks),
        },
        NOW,
    );
    assert_eq!(written(client), [] as [&str; 0]);
    hear(client, &[])
}

#[test]
fn a_word_of_the_reader_mentions_them_until_they_take_it_back() {
    let mut client = connected(CAPS, None);
    say_to_us(&mut client, &["red panda"], &[]);
    hear(&mut client, &[":bob!u@h PRIVMSG #obby :a Red Panda!"]);
    assert_eq!(counts(&client, "#obby"), (1, 1));

    // the words are of the reader and not of the connection
    client.handle_disconnected();
    register(&mut client, CAPS);
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    hear(&mut client, &[":bob!u@h PRIVMSG #obby :red panda"]);
    assert_eq!(counts(&client, "#obby"), (2, 2));

    say_to_us(&mut client, &[], &[]);
    hear(&mut client, &[":bob!u@h PRIVMSG #obby :red panda"]);
    assert_eq!(counts(&client, "#obby"), (3, 2));
}

#[test]
fn an_ignored_message_arrives_and_does_not_count() {
    let mut client = connected(CAPS, None);
    let lines = [
        ":eve!e@spam.example PRIVMSG #obby :me, look",
        ":bob!b@home.example PRIVMSG #obby :hello",
        ":eve!e@spam.example PRIVMSG me :me",
    ];
    hear(&mut client, &lines);
    assert_eq!(counts(&client, "#obby"), (2, 1));
    let ignored = |client: &Client| -> Vec<bool> {
        let held = client.messages("#obby", None, 9);
        held.iter().map(|message| message.ignored).collect()
    };

    // what we hold is marked again, both ways
    let events = say_to_us(&mut client, &[], &["*!*@spam.example"]);
    assert_eq!(moved(&events), [(1, 0), (0, 0)]);
    assert_eq!(counts(&client, "#obby"), (1, 0));
    assert_eq!(ignored(&client), [true, false]);
    let events = say_to_us(&mut client, &[], &[]);
    assert_eq!(moved(&events), [(2, 1), (1, 1)]);
    assert_eq!(ignored(&client), [false, false]);

    say_to_us(&mut client, &[], &["eve"]);
    let events = hear(&mut client, &[lines[0]]);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::ModelChanged {
            change: ModelChange::MessageAdded { message, unread: 1, mentions: 0, .. },
        } if message.ignored
    )));

    // nobody ignores themselves
    say_to_us(&mut client, &[], &["*"]);
    hear(&mut client, &[":me!u@h PRIVMSG #obby :mine"]);
    assert_eq!(ignored(&client), [true, true, true, false]);
}

#[test]
fn a_stored_message_is_ignored_by_the_masks_of_now() {
    let mut said = connected(CAPS, None);
    say_to_us(&mut said, &[], &["eve"]);
    let lines = [":eve!e@h PRIVMSG #obby :one", ":bob!b@h PRIVMSG #obby :two"];
    hear(&mut said, &lines);
    let messages = said.messages("#obby", None, 9);
    let saved = SavedTarget {
        name: "#obby".into(),
        is_channel: true,
        messages: messages.into_iter().cloned().collect(),
        ..SavedTarget::default()
    };
    let mut client = Client::new(Config::new("me"));
    say_to_us(&mut client, &[], &["bob"]);
    client.restore(vec![saved], None);
    let held = client.messages("#obby", None, 9);
    let ignored: Vec<_> = held.iter().map(|message| message.ignored).collect();
    assert_eq!(ignored, [false, true]);
}
