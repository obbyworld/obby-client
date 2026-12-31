//! A message sent with an id ends exactly once, whatever the server supports.

use super::{NOW, hear, hear_at, registered, written};
use obby_client::{
    ChatMessage, Client, Command, Event, HistoryPoint, HistoryRange, ModelChange, Now, Refusal,
    SendFailure, SendKind, SendOptions,
};

const EVERYTHING: &str = "message-tags batch labeled-response echo-message \
     draft/multiline=max-bytes=4096,max-lines=15";

/// A client in `#obby` that holds these capabilities, with nothing left to read or write.
fn connected(caps: &str) -> Client {
    let mut client = registered(caps);
    let isupport = ":s 005 me CHANTYPES=# CASEMAPPING=ascii STATUSMSG=@+ :are supported";
    hear(&mut client, &[isupport, ":me!u@h JOIN #obby"]);
    written(&mut client);
    client
}

fn say(client: &mut Client, id: u64, text: &str) -> Vec<String> {
    client.send(
        Command::Send {
            id,
            target: "#obby".into(),
            text: text.into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    written(client)
}

/// The value of the label on a line we wrote.
fn label(line: &str) -> String {
    let (_, rest) = line.split_once("label=").unwrap_or_default();
    rest.split([';', ' '])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn at(monotonic_ms: u64) -> Now {
    Now {
        monotonic_ms,
        unix_ms: 1_788_688_800_000,
    }
}

/// How each message ended, by id, leaving everything else out.
fn ends(events: &[Event]) -> Vec<(u64, Option<SendFailure>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::SendConfirmed { id } => Some((*id, None)),
            Event::SendFailed { id, reason } => Some((*id, Some(reason.clone()))),
            _ => None,
        })
        .collect()
}

/// The text of each row that landed, with the message we sent that it came from.
fn landed(events: &[Event]) -> Vec<(&str, Option<u64>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change:
                    ModelChange::MessageAdded {
                        message, send_id, ..
                    },
            } => Some((message.text.as_str(), *send_id)),
            _ => None,
        })
        .collect()
}

fn log(client: &Client) -> Vec<&ChatMessage> {
    client.messages("#obby", None, 100)
}

#[test]
fn a_message_that_lands_names_the_send_it_came_from() {
    for caps in [
        EVERYTHING,
        "echo-message",
        "message-tags batch labeled-response",
        "server-time",
    ] {
        let mut client = connected(caps);
        let sent = say(&mut client, 7, "hello");
        let (label, token) = (label(&sent[0]), sent.last().unwrap().replace("PING ", ""));
        let answers = [
            ":bob!u@h PRIVMSG #obby hello".to_string(),
            match caps {
                "server-time" => format!(":s PONG s :{token}"),
                "echo-message" => ":me!u@h PRIVMSG #obby hello".to_string(),
                EVERYTHING => format!("@label={label} :me!u@h PRIVMSG #obby hello"),
                _ => format!("@label={label} :s ACK"),
            },
        ];
        let events = hear(&mut client, &[&answers[0], &answers[1]]);
        assert_eq!(
            landed(&events),
            [("hello", None), ("hello", Some(7))],
            "{caps}"
        );
        assert_eq!(events.last(), Some(&Event::SendConfirmed { id: 7 }));
    }
}

#[test]
fn a_message_to_ourselves_lands_once() {
    for is_echo_first in [true, false] {
        let mut client = connected(EVERYTHING);
        client.send(
            Command::Send {
                id: 1,
                target: "me".into(),
                text: "note".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
        let label = label(&written(&mut client)[0]);
        let echo = format!("@label={label};msgid=m1 :me!u@h PRIVMSG me note");
        let mut lines = [echo.as_str(), "@msgid=m1 :me!u@h PRIVMSG me note"];
        if !is_echo_first {
            lines.reverse();
        }
        let events = hear(&mut client, &lines);
        assert_eq!(landed(&events), [("note", Some(1))]);
        assert_eq!(ends(&events), [(1, None)]);
        assert_eq!(client.messages("me", None, 10).len(), 1);
    }
}

#[test]
fn an_echo_counts_when_it_says_the_same_whatever_was_stripped_from_it() {
    let mut client = connected("echo-message");
    say(&mut client, 1, "\u{2}bold\u{2} \u{3}04red  ");
    let events = hear(&mut client, &[":me!u@h PRIVMSG #obby :something else"]);
    assert_eq!(ends(&events), [], "another session of ours said that");
    let events = hear(&mut client, &[":me!u@h PRIVMSG #obby :bold red"]);
    assert_eq!(ends(&events), [(1, None)]);
}

#[test]
fn where_the_server_echoes_only_the_echo_confirms() {
    for answer in [":s ACK", ":s 301 me bob :gone"] {
        let mut client = connected(EVERYTHING);
        client.send(
            Command::Send {
                id: 1,
                target: "bob".into(),
                text: "hi".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
        let label = label(&written(&mut client)[0]);
        let events = hear(&mut client, &[&format!("@label={label} {answer}")]);
        assert_eq!(ends(&events), [(1, Some(SendFailure::Unanswered))]);
        assert_eq!(landed(&events), []);
    }
}

#[test]
fn a_refusal_is_about_the_message_when_its_code_and_chat_say_so() {
    let mut client = connected("echo-message");
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    client.send(
        Command::Send {
            id: 2,
            target: "@#obby".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let others = [
        ":s 404 me #other :No",
        ":s 402 me #obby :No such server",
        ":s 442 me #obby :You're not on that channel",
        ":s 461 me #obby :Not enough parameters",
    ];
    assert_eq!(ends(&hear(&mut client, &others)), []);
    let not_operator = ":s 482 me #obby :No";
    let events = hear(&mut client, &[not_operator, ":s 404 me #obby :No"]);
    let refused = |code: &str| {
        let (code, text) = (code.into(), "No".into());
        Some(SendFailure::Refused { code, text })
    };
    assert_eq!(ends(&events), [(2, refused("482")), (1, refused("404"))]);
    assert_eq!(ends(&hear(&mut client, &[not_operator])), []);
}

#[test]
fn each_refusal_is_for_one_part_and_never_for_a_later_message() {
    for caps in ["echo-message", "server-time"] {
        let mut client = connected(caps);
        client.send(
            Command::Send {
                id: 1,
                target: "#obby".into(),
                text: "one\ntwo".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
        client.send(
            Command::Send {
                id: 2,
                target: "#obby".into(),
                text: "three".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
        let refused = ":s 404 me #obby :Muted";
        let events = hear(
            &mut client,
            &[
                refused,
                refused,
                ":s PONG s :obby-sent-0-1",
                ":me!u@h PRIVMSG #obby :three",
                ":s PONG s :obby-sent-1-1",
            ],
        );
        let ends = ends(&events);
        assert_eq!(ends.len(), 2, "{caps} {ends:?}");
        assert_eq!(ends[1], (2, None), "{caps}");
    }
}

#[test]
fn an_answer_gives_the_messages_after_it_more_time() {
    let mut client = connected(EVERYTHING);
    let first = label(&say(&mut client, 1, "one")[0]);
    say(&mut client, 2, "two");
    let echo = format!("@label={first} :me!u@h PRIVMSG #obby one");
    hear_at(&mut client, at(29_000), &[&echo]);
    client.tick(at(30_000));
    let asked = written(&mut client);
    assert!(
        asked.iter().all(|line| !line.contains("obby-sent-")),
        "{asked:?}"
    );
}

#[test]
fn a_connection_that_drops_midway_says_which_parts_landed() {
    let mut client = connected("echo-message");
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "one\ntwo".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let mut events = hear(&mut client, &[":me!u@h PRIVMSG #obby one"]);
    client.handle_disconnected();
    events.extend(hear(&mut client, &[]));
    assert_eq!(landed(&events), [("one", Some(1))]);
    assert_eq!(ends(&events), [(1, Some(SendFailure::Unanswered))]);
}

#[test]
fn a_message_to_a_channel_we_are_not_in_still_ends() {
    let mut client = connected("server-time");
    client.send(
        Command::Send {
            id: 1,
            target: "#elsewhere".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let token = written(&mut client)[1].replace("PING ", "");
    let events = hear(&mut client, &[&format!(":s PONG s :{token}")]);
    assert_eq!(ends(&events), [(1, None)]);
    assert_eq!(landed(&events), []);
}

#[test]
fn a_labelled_echo_confirms_what_we_sent() {
    let mut client = connected(EVERYTHING);
    let lines = say(&mut client, 7, "hello");
    assert_eq!(
        lines,
        [format!("@label={} PRIVMSG #obby hello", label(&lines[0]))]
    );
    assert_eq!(log(&client).len(), 0, "the echo records it");

    let events = hear(
        &mut client,
        &[&format!(
            "@label={};msgid=m1 :me!u@h PRIVMSG #obby hello",
            label(&lines[0])
        )],
    );
    assert_eq!(ends(&events), [(7, None)]);
    assert_eq!(log(&client).len(), 1);
}

#[test]
fn a_reply_wrapped_with_an_away_notice_still_confirms() {
    let mut client = connected(EVERYTHING);
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let label = label(&written(&mut client)[0]);
    let events = hear(
        &mut client,
        &[
            &format!("@label={label} :s BATCH +r labeled-response"),
            "@batch=r :s 301 me bob :gone",
            "@batch=r;msgid=m1 :me!u@h PRIVMSG bob hi",
            ":s BATCH -r",
        ],
    );
    assert_eq!(ends(&events), [(1, None)]);
    assert_eq!(client.messages("bob", None, 10).len(), 1);
}

#[test]
fn without_an_echo_an_ack_confirms_and_we_record_the_message() {
    let mut client = connected("message-tags batch labeled-response");
    let lines = say(&mut client, 3, "hello");
    let events = hear(
        &mut client,
        &[&format!("@label={} :s ACK", label(&lines[0]))],
    );
    assert_eq!(ends(&events), [(3, None)]);
    assert_eq!(log(&client)[0].text, "hello");
    assert!(log(&client)[0].own);
}

#[test]
fn without_labels_an_echo_confirms_by_what_it_says() {
    let mut client = connected("echo-message");
    say(&mut client, 1, "one");
    say(&mut client, 2, "two");
    let events = hear(
        &mut client,
        &[":me!u@h PRIVMSG #obby two", ":me!u@h PRIVMSG #OBBY one"],
    );
    assert_eq!(ends(&events), [(2, None), (1, None)]);
}

#[test]
fn a_server_with_neither_confirms_through_the_ping_behind_the_message() {
    let mut client = connected("server-time");
    let lines = say(&mut client, 1, "hello");
    let token = lines[1].strip_prefix("PING ").unwrap();
    assert_eq!(lines[0], "PRIVMSG #obby hello");
    assert_eq!(log(&client).len(), 0, "nobody told us it arrived yet");

    let events = hear(&mut client, &[&format!(":s PONG s :{token}")]);
    assert_eq!(ends(&events), [(1, None)]);
    assert_eq!(log(&client)[0].text, "hello");
}

#[test]
fn a_refusal_fails_the_message_it_names_and_records_nothing() {
    for caps in [EVERYTHING, "echo-message", "server-time"] {
        let mut client = connected(caps);
        say(&mut client, 1, "hello");
        let events = hear(
            &mut client,
            &[
                ":s 404 me #obby :Cannot send to channel",
                ":s PONG s :obby-sent-0-1",
            ],
        );
        assert_eq!(
            events,
            [Event::SendFailed {
                id: 1,
                reason: SendFailure::Refused {
                    code: "404".into(),
                    text: "Cannot send to channel".into()
                }
            }],
            "{caps}"
        );
        assert_eq!(log(&client).len(), 0);
    }
}

#[test]
fn a_refusal_of_something_else_leaves_the_message_waiting() {
    let mut client = connected(EVERYTHING);
    let lines = say(&mut client, 1, "hello");
    let events = hear(
        &mut client,
        &[
            "@label=other :s 404 me #obby :Cannot send",
            ":s FAIL CHATHISTORY INVALID_TARGET #obby :no",
            ":s 404 me #other :Cannot send",
        ],
    );
    assert_eq!(ends(&events), []);
    let echo = format!("@label={} :me!u@h PRIVMSG #obby hello", label(&lines[0]));
    assert_eq!(ends(&hear(&mut client, &[&echo])), [(1, None)]);
}

#[test]
fn a_message_nobody_answers_ends_after_the_ping_behind_it() {
    for caps in [EVERYTHING, "echo-message", "server-time"] {
        let mut client = connected(caps);
        say(&mut client, 1, "hello");
        for second in 1..=60 {
            client.tick(at(second * 1_000));
        }
        let end = (1, Some(SendFailure::Unanswered));
        assert_eq!(ends(&hear(&mut client, &[])), [end], "{caps}");
    }
}

#[test]
fn a_silent_server_fails_a_message_only_once_it_went_past_it() {
    for is_late in [true, false] {
        let mut client = connected(EVERYTHING);
        let label = label(&say(&mut client, 1, "hello")[0]);
        assert!(client.poll_timeout().unwrap() <= 30_000);
        client.tick(at(30_000));
        let asked = written(&mut client);
        let token = asked.last().unwrap().strip_prefix("PING ").unwrap();
        client.tick(at(59_000));
        assert_eq!(
            ends(&hear(&mut client, &[])),
            [],
            "it may still be in a queue"
        );

        let echo = format!("@label={label};msgid=a :me!u@h PRIVMSG #obby :hello");
        let pong = format!(":s PONG s :{token}");
        let (answers, end) = if is_late {
            (vec![echo.as_str(), pong.as_str()], None)
        } else {
            (vec![pong.as_str()], Some(SendFailure::Unanswered))
        };
        assert_eq!(
            ends(&hear_at(&mut client, at(59_000), &answers)),
            [(1, end)]
        );
    }
}

#[test]
fn a_refusal_that_comes_too_late_is_for_the_message_we_gave_up_on() {
    for caps in ["", "echo-message"] {
        let mut client = connected(caps);
        say(&mut client, 1, "slow");
        let mut ended = Vec::new();
        for monotonic_ms in [31_000, 62_000] {
            client.tick(at(monotonic_ms));
            ended.extend(ends(&hear_at(&mut client, at(monotonic_ms), &[])));
        }
        assert_eq!(ended, [(1, Some(SendFailure::Unanswered))]);

        say(&mut client, 2, "fast");
        client.tick(at(62_000));
        let late = hear_at(&mut client, at(62_000), &[":s 404 me #obby :Muted"]);
        assert_eq!(ends(&late), [], "{caps}");
    }
}

#[test]
fn an_answer_to_a_ping_says_nothing_about_what_left_after_it() {
    let mut client = connected("echo-message");
    let long = vec!["word ".repeat(60); 7].join("\n");
    let first = say(&mut client, 1, &long);
    client.tick(at(30_000));
    let asked = written(&mut client);
    let echo = |line: &String| format!(":me!u@h {line}");
    let answers: Vec<String> = first.iter().map(echo).collect();
    let answers: Vec<&str> = answers.iter().map(String::as_str).collect();
    let mut events = hear_at(&mut client, at(31_000), &answers);
    client.tick(at(31_000));
    let second = written(&mut client);
    assert_eq!((first.len(), second.len()), (6, 1));
    // the server is silent again, so we ask again
    client.tick(at(61_000));

    let token = asked.last().unwrap().strip_prefix("PING ").unwrap();
    let answers = [format!(":s PONG s :{token}"), echo(&second[0])];
    events.extend(hear_at(
        &mut client,
        at(62_000),
        &answers.each_ref().map(String::as_str),
    ));
    assert_eq!(ends(&events), [(1, None)]);
}

#[test]
fn a_message_waiting_in_our_own_queue_never_counts_as_lost() {
    let mut client = connected("echo-message server-time");
    let long = vec!["word"; 60].join("\n");
    let mut events = Vec::new();
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: long.into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    for second in 1..120 {
        let now = at(1_000 * second);
        client.tick(now);
        for line in written(&mut client) {
            let answer = line.strip_prefix("PING ").map_or_else(
                || format!(":me!u@h {line}"),
                |token| format!(":s PONG s {token}"),
            );
            events.extend(hear_at(&mut client, now, &[&answer]));
        }
    }
    assert_eq!(ends(&events), [(1, None)]);
}

#[test]
fn what_we_say_is_ours_under_every_nick_we_take() {
    let mut client = connected(EVERYTHING);
    hear(&mut client, &[":me!u@h NICK other"]);
    assert_eq!(client.nick(), "other");
    let lines = say(&mut client, 1, "hello");
    let echo = format!(
        "@label={};msgid=m1 :other!u@h PRIVMSG #obby hello",
        label(&lines[0])
    );
    let events = hear(&mut client, &[&echo]);
    assert_eq!(ends(&events), [(1, None)]);
    let texts = log(&client).into_iter().filter(|m| m.text == "hello");
    assert_eq!(texts.count(), 1);
    assert_eq!(client.targets()[0].unread, 0);
}

#[test]
fn a_new_nick_before_the_answer_leaves_the_message_in_its_chat() {
    let mut client = connected("message-tags batch labeled-response");
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let label = label(&written(&mut client)[0]);
    let ack = format!("@label={label} :s ACK");
    hear(&mut client, &[":me!u@h NICK other", &ack]);
    assert_eq!(client.messages("bob", None, 10).len(), 1);
    assert_eq!(client.targets().len(), 2, "the channel and bob");
}

#[test]
fn a_dropped_connection_ends_every_message_and_the_next_link_starts_clean() {
    let mut client = connected(EVERYTHING);
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "sent".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    for id in 2..30 {
        client.send(
            Command::Send {
                id,
                target: "#obby".into(),
                text: "more".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
    }
    client.handle_disconnected();
    let ended = ends(&hear(&mut client, &[]));
    assert_eq!(ended.len(), 29);
    // a burst of ten left, joining and asking when the server is done among them
    for (id, reason) in ended {
        let expected = if id < 9 {
            SendFailure::Unanswered
        } else {
            SendFailure::Disconnected
        };
        assert_eq!(reason, Some(expected), "{id}");
    }
    assert_eq!(written(&mut client), [] as [String; 0]);
    client.send(
        Command::Send {
            id: 99,
            target: "#obby".into(),
            text: "too early".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    assert_eq!(
        ends(&hear(&mut client, &[])),
        [(99, Some(SendFailure::Disconnected))]
    );
}

#[test]
fn a_link_we_gave_up_on_ends_every_message_and_takes_no_more() {
    let mut client = connected(EVERYTHING);
    for id in 1..30 {
        client.send(
            Command::Send {
                id,
                target: "#obby".into(),
                text: "hello".into(),
                options: SendOptions::default(),
            },
            NOW,
        );
    }
    client.reconnect_now();
    client.send(
        Command::Send {
            id: 30,
            target: "#obby".into(),
            text: "too late".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let ended = ends(&hear(&mut client, &[]));
    assert_eq!(ended.len(), 30);
    assert_eq!(ended[0], (1, Some(SendFailure::Unanswered)));
    assert_eq!(ended[28], (29, Some(SendFailure::Disconnected)));
    assert_eq!(ended[29], (30, Some(SendFailure::Disconnected)));
    client.tick(at(60_000));
    assert_eq!(ends(&hear(&mut client, &[])), []);
}

#[test]
fn several_lines_travel_as_one_message_and_confirm_once() {
    let mut client = connected(EVERYTHING);
    let options = SendOptions {
        reply_to: Some("m0".into()),
        ..SendOptions::default()
    };
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "one\n\ntwo".into(),
            options,
        },
        NOW,
    );
    let lines = written(&mut client);
    let label = label(&lines[0]);
    assert_eq!(
        lines,
        [
            &format!("@+draft/reply=m0;label={label} BATCH +m draft/multiline #obby"),
            "@batch=m PRIVMSG #obby one",
            "@batch=m PRIVMSG #obby :",
            "@batch=m PRIVMSG #obby two",
            "BATCH -m",
        ]
    );
    let events = hear(
        &mut client,
        &[
            &format!(
                "@label={label};msgid=m1;+draft/reply=m0 :me!u@h BATCH +x draft/multiline #obby"
            ),
            "@batch=x :me!u@h PRIVMSG #obby one",
            "@batch=x :me!u@h PRIVMSG #obby :",
            "@batch=x :me!u@h PRIVMSG #obby two",
            ":me!u@h BATCH -x",
        ],
    );
    assert_eq!(ends(&events), [(1, None)]);
    assert_eq!(log(&client).len(), 1);
    assert_eq!(log(&client)[0].text, "one\n\ntwo");
}

#[test]
fn a_refused_batch_fails_the_message() {
    let mut client = connected(EVERYTHING);
    say(&mut client, 1, "one line");
    say(&mut client, 2, "two\nlines");
    let events = hear(
        &mut client,
        &[":s FAIL BATCH MULTILINE_MAX_LINES 5 :Too many lines in batch"],
    );
    assert_eq!(
        ends(&events),
        [(
            2,
            Some(SendFailure::Refused {
                code: "MULTILINE_MAX_LINES".into(),
                text: "Too many lines in batch".into()
            })
        )]
    );
}

#[test]
fn without_multiline_each_line_goes_alone_and_fits() {
    let mut client = connected("message-tags echo-message");
    let long = "✨ word ".repeat(60);
    let lines = say(&mut client, 1, &format!("one\n\n{long}"));
    assert_eq!(lines[0], "PRIVMSG #obby one");
    assert!(lines.len() > 2);
    let longest = |lines: &[String]| lines.iter().map(String::len).max().unwrap();
    let fits = 512 - ":me!u@h ".len() - "\r\n".len();
    assert!(longest(&lines) <= fits, "{lines:?}");
    // before a server showed us our address, we leave room for the longest username and host
    let mut stranger = registered("message-tags echo-message");
    let fits = 512 - ":me!@ ".len() - 11 - 63 - "\r\n".len();
    let unsure = say(&mut stranger, 1, &long);
    assert!(longest(&unsure) <= fits, "{unsure:?}");

    let echoes: Vec<String> = lines.iter().map(|line| format!(":me!u@h {line}")).collect();
    let echoes: Vec<&str> = echoes.iter().map(String::as_str).collect();
    let (last, first) = echoes.split_last().unwrap();
    assert_eq!(ends(&hear(&mut client, first)), []);
    assert_eq!(ends(&hear(&mut client, &[last])), [(1, None)]);
}

#[test]
fn a_part_refused_midway_stops_the_rest() {
    let mut client = connected("echo-message");
    let many = vec!["line"; 40].join("\n");
    assert_eq!(
        say(&mut client, 1, &many).len(),
        10 - 2,
        "joining took one, and asking when the server is done"
    );
    let events = hear(&mut client, &[":s 404 me #obby :Muted"]);
    assert_eq!(ends(&events).len(), 1);
    client.tick(at(60_000));
    let after = written(&mut client);
    assert!(
        after.iter().all(|line| !line.contains("PRIVMSG")),
        "{after:?}"
    );
}

#[test]
fn a_burst_is_paced_and_wakes_the_host_for_the_rest() {
    let mut client = connected("echo-message");
    let first = say(&mut client, 1, &vec!["line"; 20].join("\n")).len();
    let mut total = first;
    let mut now = 0;
    while total < 20 {
        let due = client.poll_timeout().unwrap();
        assert!(due > now && due - now <= 1_000, "one line a second");
        now = due;
        client.tick(at(now));
        let released = written(&mut client).len();
        assert_eq!(released, 1);
        total += released;
    }
}

#[test]
fn a_whisper_names_its_channel_and_an_action_stays_an_action() {
    let mut client = connected(EVERYTHING);
    let whisper = SendOptions {
        context: Some("#obby".into()),
        ..SendOptions::default()
    };
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "one\ntwo".into(),
            options: whisper,
        },
        NOW,
    );
    let lines = written(&mut client);
    assert_eq!(lines.len(), 2, "a whisper goes line by line: {lines:?}");
    assert!(
        lines
            .iter()
            .all(|line| line.contains("+draft/channel-context=#obby"))
    );
    let action = SendOptions {
        kind: SendKind::Action,
        ..SendOptions::default()
    };
    client.send(
        Command::Send {
            id: 2,
            target: "#obby".into(),
            text: "waves".into(),
            options: action,
        },
        NOW,
    );
    assert!(written(&mut client)[0].ends_with("PRIVMSG #obby :\u{1}ACTION waves\u{1}"));
}

#[test]
fn a_message_the_server_cannot_carry_fails_at_once() {
    let mut client = connected("echo-message");
    let reply = SendOptions {
        reply_to: Some("m1".into()),
        ..SendOptions::default()
    };
    client.send(
        Command::Send {
            id: 1,
            target: "#obby".into(),
            text: "hi".into(),
            options: reply,
        },
        NOW,
    );
    let tags = SendOptions {
        tags: [("evil;msgid".to_string(), String::new())].into(),
        ..SendOptions::default()
    };
    client.send(
        Command::Send {
            id: 2,
            target: "#obby".into(),
            text: "hi".into(),
            options: tags,
        },
        NOW,
    );
    client.send(
        Command::Send {
            id: 3,
            target: "#obby".into(),
            text: " \n ".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    client.send(
        Command::Send {
            id: 4,
            target: "#obby,bob".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    client.send(
        Command::Send {
            id: 5,
            target: "bob".into(),
            text: "\u{1}VERSION\u{1}".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let invalid = |argument: &str| {
        Some(SendFailure::Invalid {
            argument: argument.into(),
        })
    };
    assert_eq!(
        ends(&hear(&mut client, &[])),
        [
            (
                1,
                Some(SendFailure::MissingCapability {
                    capability: "message-tags".into()
                })
            ),
            (2, invalid("tags")),
            (3, invalid("text")),
            (4, invalid("target")),
            (5, invalid("text")),
        ]
    );
    assert_eq!(written(&mut client), [] as [String; 0]);
}

#[test]
fn a_name_that_would_become_more_than_one_parameter_is_never_sent() {
    let mut client = connected(EVERYTHING);
    for name in ["0", "#a,#b", "#a key", "#a\u{7}", ":#a", ""] {
        client.send(
            Command::Join {
                channel: name.into(),
                key: None,
            },
            NOW,
        );
        let events = hear(&mut client, &[]);
        assert_eq!(
            events,
            [Event::CommandRefused {
                command: "join".into(),
                reason: Refusal::Invalid {
                    argument: "channel".into()
                }
            }],
            "{name:?}"
        );
    }
    client.send(
        Command::AddReaction {
            target: "#obby".into(),
            msgid: "m1 x".into(),
            emoji: "👍".into(),
        },
        NOW,
    );
    client.send(
        Command::Whois {
            nick: "bob,alice".into(),
        },
        NOW,
    );
    let at = HistoryPoint {
        msgid: Some("m1\u{0}".into()),
        time_ms: 0,
    };
    let before = HistoryRange::Before { at };
    client.send(
        Command::History {
            id: 1,
            target: "#obby".into(),
            range: before,
            limit: 10,
        },
        NOW,
    );
    client.send(Command::SetNick { nick: "a b".into() }, NOW);
    assert_eq!(hear(&mut client, &[]).len(), 4);
    assert_eq!(written(&mut client), [] as [String; 0]);
}

#[test]
fn a_command_the_server_never_offered_is_refused_with_what_it_needs() {
    let mut client = connected("server-time");
    client.send(
        Command::RedactMessage {
            target: "#obby".into(),
            msgid: "m1".into(),
            reason: None,
        },
        NOW,
    );
    client.send(
        Command::AddReaction {
            target: "#obby".into(),
            msgid: "m1".into(),
            emoji: "👍".into(),
        },
        NOW,
    );
    let refused = |command: &str, capability: &str| Event::CommandRefused {
        command: command.into(),
        reason: Refusal::NotOffered {
            capability: capability.into(),
        },
    };
    assert_eq!(
        hear(&mut client, &[]),
        [
            refused("redact_message", "draft/message-redaction"),
            refused("add_reaction", "message-tags"),
        ]
    );
    assert_eq!(written(&mut client), [] as [String; 0]);
}

#[test]
fn a_message_sent_after_a_long_sleep_gets_its_full_time_to_be_answered() {
    let mut client = connected(EVERYTHING);
    let send = Command::Send {
        id: 1,
        target: "#obby".into(),
        text: "hi".into(),
        options: SendOptions::default(),
    };
    client.send(send, at(3_600_000));
    written(&mut client);
    let mut asks_about_it_at = |ms| {
        client.tick(at(ms));
        let lines = written(&mut client);
        lines.iter().any(|line| line.contains("obby-sent"))
    };
    assert!(!asks_about_it_at(3_629_999));
    assert!(asks_about_it_at(3_630_000));
}

#[cfg(not(feature = "e2ee"))]
#[test]
fn a_build_that_cannot_encrypt_never_sends_what_has_to_be_encrypted() {
    let mut client = connected("echo-message");
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "hunter2".into(),
            options: SendOptions {
                encrypted_only: true,
                ..SendOptions::default()
            },
        },
        NOW,
    );
    assert_eq!(written(&mut client), Vec::<String>::new());
    let invalid = SendFailure::Invalid {
        argument: "encrypted_only".into(),
    };
    assert_eq!(ends(&hear(&mut client, &[])), [(1, Some(invalid))]);
}
