//! Where a message, and everything that happens to it, ends up.

use super::{NOW, hear, registered};
use obby_client::{
    Channel, ChatMessage, Client, Config, Event, MessageEdit, MessageKind, ModelChange,
};

/// A client in `#obby` with alice, and with nothing left to read.
fn joined() -> Client {
    let mut client = Client::new(Config::new("me"));
    hear(
        &mut client,
        &[
            ":s 001 me :Welcome",
            ":s 005 me CHANTYPES=# CASEMAPPING=ascii PREFIX=(ov)@+ :are supported",
            ":me!u@h JOIN #obby",
            ":s 353 me = #obby :me alice",
            ":s 366 me #obby :End",
        ],
    );
    client
}

/// Feed the lines as one replayed history batch.
fn replay(client: &mut Client, target: &str, lines: &[&str]) -> Vec<Event> {
    let mut batch = vec![format!(":s BATCH +h chathistory {target}")];
    batch.extend(lines.iter().map(|line| match line.strip_prefix('@') {
        Some(tagged) => format!("@batch=h;{tagged}"),
        None => format!("@batch=h {line}"),
    }));
    batch.push(":s BATCH -h".to_string());
    hear(
        client,
        &batch.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

fn channel(client: &Client) -> Channel {
    let key = client.isupport().fold("#obby");
    client.model().channel(&key).cloned().unwrap_or_default()
}

fn said<'a>(client: &'a Client, target: &str) -> Vec<&'a ChatMessage> {
    let key = client.isupport().fold(target);
    client
        .model()
        .log(&key)
        .map(|log| log.iter().collect())
        .unwrap_or_default()
}

fn edited(events: &[Event]) -> Vec<(&str, &str, &MessageEdit)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change:
                    ModelChange::MessageEdited {
                        target,
                        msgid,
                        edit,
                    },
            } => Some((target.as_str(), msgid.as_str(), edit)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_replayed_event_leaves_the_live_channel_alone() {
    let mut client = joined();
    hear(&mut client, &[":alice!u@h TOPIC #obby :now"]);
    let before = channel(&client);

    let events = replay(
        &mut client,
        "#obby",
        &[
            ":bob!u@h JOIN #obby",
            ":alice!u@h PART #obby :bye",
            ":alice!u@h QUIT :gone",
            ":op!u@h KICK #obby alice :out",
            ":op!u@h KICK #obby me :out",
            ":me!u@h PART #obby",
            ":alice!u@h NICK carol",
            ":me!u@h NICK other",
            ":op!u@h TOPIC #obby :then",
            ":op!u@h MODE #obby +mo alice",
        ],
    );

    let after = channel(&client);
    assert_eq!(after.members, before.members);
    assert_eq!(after.topic, before.topic);
    assert_eq!(after.modes, before.modes);
    assert_eq!(client.model().me.nick, "me");
    assert_eq!(after.unread, 0);
    let [Event::HistoryPage { messages, .. }] = events.as_slice() else {
        panic!("only the page itself: {events:?}");
    };
    assert_eq!(messages.len(), 10, "one row each: {messages:?}");
}

#[test]
fn a_replayed_event_keeps_who_did_it_and_what_they_said() {
    let mut client = joined();
    replay(
        &mut client,
        "#obby",
        &[
            "@time=2026-01-01T00:00:00.000Z :op!u@h KICK #obby bob :flooding",
            "@time=2026-01-01T00:00:01.000Z :bob!u@h NICK robert",
            "@time=2026-01-01T00:00:02.000Z :op!u@h MODE #obby +o bob",
        ],
    );
    let rows: Vec<(&str, &MessageKind, &str)> = said(&client, "#obby")
        .into_iter()
        .map(|row| (row.sender.as_str(), &row.kind, row.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "op",
                &MessageKind::Kick {
                    target: "bob".into()
                },
                "flooding"
            ),
            (
                "bob",
                &MessageKind::Nick {
                    new_nick: "robert".into()
                },
                ""
            ),
            ("op", &MessageKind::Mode, "+o bob"),
        ]
    );
}

#[test]
fn a_live_event_leaves_a_row_that_never_counts_as_unread() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            ":bob!u@h JOIN #obby",
            ":bob!u@h TOPIC #obby :hello me",
            ":bob!u@h QUIT :bye",
        ],
    );
    assert_eq!(said(&client, "#obby").len(), 3);
    assert_eq!(channel(&client).unread, 0);
    assert_eq!(channel(&client).mentions, 0);
}

#[test]
fn what_somebody_was_doing_back_then_is_not_happening_now() {
    let mut client = joined();
    let events = replay(
        &mut client,
        "#obby",
        &[
            "@+typing=active :alice!u@h TAGMSG #obby",
            #[cfg(feature = "voice")]
            "@obsidianirc/rtc=e30= :alice!u@h TAGMSG #obby",
            #[cfg(feature = "obby")]
            "@+draft/bot-cmds=e30= :alice!u@h TAGMSG #obby",
            #[cfg(feature = "obby")]
            "@obby.world/bot-info=eyJuaWNrIjoiYiJ9 :s TAGMSG #obby",
        ],
    );
    let [
        Event::HistoryPage {
            messages, is_empty, ..
        },
    ] = events.as_slice()
    else {
        panic!("only the page itself: {events:?}");
    };
    assert_eq!((messages.len(), *is_empty), (0, false));
    assert!(channel(&client).typing.is_empty());
}

#[test]
fn a_batch_nested_in_history_is_history_too() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h :s BATCH +n netsplit a b",
            "@batch=n :alice!u@h QUIT :a b",
            "@batch=h :s BATCH -n",
            "@batch=h;msgid=m9;+reply=m1 :alice!u@h BATCH +m draft/multiline #obby",
            "@batch=m :alice!u@h PRIVMSG #obby :one",
            "@batch=m :alice!u@h PRIVMSG #obby :two",
            "@batch=h :s BATCH -m",
            ":s BATCH -h",
        ],
    );
    assert_eq!(channel(&client).members.len(), 2);
    let rows = said(&client, "#obby");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, MessageKind::Quit { netsplit: true });
    assert_eq!(rows[1].text, "one\ntwo");
    assert_eq!(rows[1].msgid.as_deref(), Some("m9"));
    assert!(rows[1].historical);
}

fn kinds(client: &Client) -> Vec<MessageKind> {
    let rows = said(client, "#obby");
    rows.into_iter().map(|row| row.kind.clone()).collect()
}

#[test]
fn who_leaves_and_comes_back_with_a_server_says_so() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            ":bob!u@h JOIN #obby",
            ":s BATCH +q netsplit a.net b.net",
            "@batch=q :alice!u@h QUIT :a.net b.net",
            ":bob!u@h QUIT :a.net b.net",
            ":s BATCH -q",
            ":s BATCH +j NETJOIN a.net b.net",
            "@batch=j :alice!u@h JOIN #obby",
            ":s BATCH -j",
        ],
    );
    assert_eq!(
        kinds(&client),
        [
            MessageKind::Join { netjoin: false },
            MessageKind::Quit { netsplit: true },
            MessageKind::Quit { netsplit: false },
            MessageKind::Join { netjoin: true },
        ]
    );
}

#[test]
fn everybody_leaves_with_a_server_however_many_they_are() {
    let mut client = joined();
    let nicks: Vec<String> = (0..1_500).map(|index| format!("n{index}")).collect();
    for nick in &nicks {
        hear(&mut client, &[&format!(":{nick}!u@h JOIN #obby")]);
    }
    hear(&mut client, &[":s BATCH +q netsplit a.net b.net"]);
    for nick in &nicks {
        hear(
            &mut client,
            &[&format!("@batch=q :{nick}!u@h QUIT :a.net b.net")],
        );
    }
    hear(&mut client, &[":s BATCH -q"]);
    assert_eq!(channel(&client).members.len(), 2, "alice and me are left");
}

#[test]
fn a_replay_of_a_netsplit_adds_no_second_row() {
    const TIME: &str = "time=2026-01-01T12:00:00.000Z";
    let mut client = joined();
    hear(
        &mut client,
        &[
            ":s BATCH +q netsplit a.net b.net",
            &format!("@batch=q;{TIME} :alice!u@h QUIT :a.net b.net"),
            ":s BATCH -q",
        ],
    );
    let quit = format!("@{TIME} :alice!u@h QUIT :a.net b.net");
    let events = replay(&mut client, "#obby", &[&quit]);
    let [Event::HistoryPage { messages, .. }] = events.as_slice() else {
        panic!("only the page: {events:?}");
    };
    let live = said(&client, "#obby")[0].clone();
    assert_eq!(messages[0].key, live.key);
    assert_eq!(messages[0].kind, MessageKind::Quit { netsplit: true });
}

#[test]
fn a_replay_is_ours_by_account_when_both_sides_have_one() {
    let mut client = joined();
    hear(
        &mut client,
        &[":s 900 me me!u@h myself :You are now logged in"],
    );
    replay(
        &mut client,
        "#obby",
        &[
            "@account=myself;time=2026-01-01T00:00:00.000Z :oldnick!u@h PRIVMSG #obby :mine",
            "@account=other;time=2026-01-01T00:00:01.000Z :me!u@h PRIVMSG #obby :theirs",
            "@time=2026-01-01T00:00:02.000Z :me!u@h PRIVMSG #obby :no account",
        ],
    );
    let own: Vec<bool> = said(&client, "#obby").iter().map(|row| row.own).collect();
    assert_eq!(own, [true, false, true]);
}

#[test]
fn a_change_to_a_private_message_lands_in_its_conversation() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            "@msgid=theirs :alice!u@h PRIVMSG me :see https://example.org",
            "@msgid=ours :me!u@h PRIVMSG alice :hi",
        ],
    );
    let events = hear(
        &mut client,
        &[
            "@+draft/react=👍;+draft/reply=ours :alice!u@h TAGMSG me",
            "@+draft/react=🎉;+reply=theirs :me!u@h TAGMSG alice",
            #[cfg(feature = "obby")]
            "@+reply=theirs;obsidianirc/link-preview-title=Example :irc.example.org TAGMSG me",
            ":alice!u@h REDACT me theirs :oops",
            ":oper!u@h REDACT me ours :rules",
        ],
    );
    let targets: Vec<(&str, &str)> = edited(&events)
        .into_iter()
        .map(|(target, msgid, _)| (target, msgid))
        .collect();
    assert_eq!(
        targets,
        [
            ("alice", "ours"),
            ("alice", "theirs"),
            #[cfg(feature = "obby")]
            ("alice", "theirs"),
            ("alice", "theirs"),
            ("alice", "ours"),
        ]
    );
    let rows = said(&client, "alice");
    let deleted_by: Vec<&str> = rows
        .iter()
        .map(|row| row.redacted.as_ref().unwrap().by.as_str())
        .collect();
    assert_eq!(deleted_by, ["alice", "oper"]);
    #[cfg(feature = "obby")]
    assert!(rows.iter().any(|row| row.link_preview.is_some()));
    assert_eq!(client.model().conversations().count(), 1);
}

#[test]
fn a_multiline_message_keeps_the_tags_of_the_line_that_opened_it() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            "@msgid=m1;time=2026-01-01T00:00:00.000Z;account=acct;+reply=m0;+example.org/x=1 :alice!u@h BATCH +m draft/multiline #obby",
            "@batch=m :alice!u@h PRIVMSG #obby :one",
            "@batch=m :alice!u@h PRIVMSG #obby :",
            "@batch=m :alice!u@h PRIVMSG #obby :two",
            ":s BATCH -m",
        ],
    );
    let rows = said(&client, "#obby");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "one\n\ntwo");
    assert_eq!(rows[0].msgid.as_deref(), Some("m1"));
    assert_eq!(rows[0].reply_to.as_deref(), Some("m0"));
    assert_eq!(rows[0].account.as_deref(), Some("acct"));
    assert_eq!(rows[0].key.time_ms, 1_767_225_600_000);
    assert_eq!(rows[0].tags.get("+example.org/x").unwrap(), "1");
}

#[test]
fn one_joined_message_has_a_size_limit() {
    let mut client = joined();
    let line = format!("@batch=m :alice!u@h PRIVMSG #obby :{}", "x".repeat(400));
    let mut lines = vec![":alice!u@h BATCH +m draft/multiline #obby"];
    lines.extend(core::iter::repeat_n(line.as_str(), 1000));
    lines.push(":s BATCH -m");
    hear(&mut client, &lines);
    let rows = said(&client, "#obby");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].text.len() <= 64 * 1024);
}

#[test]
fn a_tagmsg_we_do_not_know_is_an_event_and_never_a_row() {
    let mut client = joined();
    let events = hear(
        &mut client,
        &["@msgid=t1;+example.org/thing=1 :alice!u@h TAGMSG #obby"],
    );
    let [
        Event::TagMessage {
            target,
            sender,
            tags,
            historical: false,
        },
    ] = events.as_slice()
    else {
        panic!("one event, got {events:?}");
    };
    assert_eq!((target.as_str(), sender.as_str()), ("#obby", "alice"));
    assert_eq!(tags["+example.org/thing"], "1");
    assert_eq!(tags["msgid"], "t1");
    assert_eq!(said(&client, "#obby").len(), 0);
}

#[test]
fn a_message_keeps_a_bounded_number_of_tags() {
    let mut client = joined();
    let many: Vec<String> = (0..200).map(|n| format!("+example.org/t{n}=v")).collect();
    let line = format!("@{} :alice!u@h PRIVMSG #obby :hi", many.join(";"));
    hear(&mut client, &[&line]);
    assert_eq!(said(&client, "#obby")[0].tags.len(), 32);
}

#[test]
fn a_whisper_stays_in_the_channel_it_was_sent_in() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            "@+draft/channel-context=#obby :alice!u@h PRIVMSG me :psst",
            "@+channel-context=#obby :me!u@h PRIVMSG alice :what",
        ],
    );
    let whispers: Vec<(&str, Option<&str>, Option<&str>)> = said(&client, "#obby")
        .into_iter()
        .map(|row| {
            (
                row.sender.as_str(),
                row.context.as_deref(),
                row.recipient.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        whispers,
        [
            ("alice", Some("#obby"), Some("me")),
            ("me", Some("#obby"), Some("alice")),
        ]
    );
    assert_eq!(client.model().conversations().count(), 0);
}

#[test]
fn a_replayed_whisper_stays_in_its_channel_too() {
    let mut client = joined();
    let whisper = "@msgid=w;+draft/channel-context=#obby :alice!u@h PRIVMSG me :psst";
    hear(&mut client, &[whisper]);
    let other = "@msgid=x;+draft/channel-context=#obby :alice!u@h PRIVMSG me :missed";
    let plain = "@msgid=p :alice!u@h PRIVMSG me :hello";
    let react = "@+reply=w;+draft/react=👍;+draft/channel-context=#obby :alice!u@h TAGMSG me";
    let events = replay(&mut client, "alice", &[whisper, other, plain, react]);

    let text = |rows: Vec<&ChatMessage>| -> Vec<String> {
        rows.iter().map(|row| row.text.clone()).collect()
    };
    assert_eq!(text(said(&client, "#obby")), ["psst", "missed"]);
    assert_eq!(text(said(&client, "alice")), ["hello"]);
    assert_eq!(edited(&events).len(), 1);
    let pages = events.iter().filter_map(|event| match event {
        Event::HistoryPage {
            messages, edits, ..
        } => Some((messages.len(), edits.len())),
        _ => None,
    });
    assert_eq!(pages.collect::<Vec<_>>(), [(1, 0)]);
}

#[test]
fn a_message_for_some_of_a_channel_says_who_it_was_for() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            ":s 005 me STATUSMSG=@+ :are supported",
            ":alice!u@h PRIVMSG @#obby :operators only",
            ":alice!u@h PRIVMSG #OBBY :everybody",
        ],
    );
    let recipients: Vec<Option<&str>> = said(&client, "#obby")
        .iter()
        .map(|row| row.recipient.as_deref())
        .collect();
    assert_eq!(recipients, [Some("@#obby"), None]);
}

#[test]
fn a_reaction_only_reaches_a_message_in_the_chat_it_came_from() {
    let mut client = joined();
    hear(&mut client, &["@msgid=a :alice!u@h PRIVMSG me :between us"]);
    let react = "@+reply=a;+draft/react=👍 :mallory!u@h TAGMSG";
    hear(
        &mut client,
        &[&format!("{react} me"), &format!("{react} #obby")],
    );
    assert!(said(&client, "alice")[0].reactions.is_empty());
}

#[test]
fn what_we_drop_for_its_size_is_counted() {
    let mut client = joined();
    let text = "x".repeat(400);
    let line = format!("@batch=m :alice!u@h PRIVMSG #obby :{text}");
    hear(&mut client, &[":alice!u@h BATCH +m draft/multiline #obby"]);
    for _ in 0..200 {
        hear(&mut client, &[&line]);
    }
    hear(&mut client, &[":alice!u@h BATCH -m"]);
    let kept = said(&client, "#obby")[0].text.lines().count() as u64;
    assert_eq!(kept + client.dropped_lines(), 200);

    let dropped = client.dropped_lines();
    let many = vec![":alice!u@h PRIVMSG #obby :hi"; 1100];
    replay(&mut client, "#obby", &many);
    assert_eq!(client.dropped_lines() - dropped, 1100 - 1024);
}

#[test]
fn a_line_too_long_to_hold_costs_the_next_link_nothing() {
    let mut client = joined();
    client.handle_bytes(&vec![b'x'; 200_000], NOW);
    client.handle_disconnected();
    client.handle_connected(true, NOW);
    let events = hear(&mut client, &[":s 001 again :Welcome"]);
    assert!(events.contains(&Event::Registered {
        nick: "again".into()
    }));
}

#[test]
fn a_stranger_cannot_place_a_message_in_a_channel() {
    let mut client = joined();
    hear(
        &mut client,
        &["@+draft/channel-context=#obby :mallory!u@h PRIVMSG me :look here"],
    );
    assert_eq!(said(&client, "#obby").len(), 0);
    assert_eq!(said(&client, "mallory").len(), 1);
}

#[test]
fn an_answer_to_our_words_mentions_us_and_our_own_words_never_do() {
    let mut client = joined();
    hear(
        &mut client,
        &[
            "@msgid=a;time=2026-01-01T00:00:00.000Z :me!u@h PRIVMSG #obby :I am me",
            "@+reply=a;time=2026-01-01T00:00:01.000Z :alice!u@h PRIVMSG #obby :sure",
            "@time=2026-01-01T00:00:02.000Z :alice!u@h PRIVMSG #obby :nothing",
        ],
    );
    let mentions: Vec<bool> = said(&client, "#obby")
        .iter()
        .map(|row| row.mentions_me)
        .collect();
    assert_eq!(mentions, [false, true, false]);
    assert_eq!(channel(&client).mentions, 1);
}

#[test]
fn our_own_typing_is_not_shown_to_us() {
    let mut client = joined();
    let events = hear(&mut client, &["@+typing=active :me!u@h TAGMSG #obby"]);
    assert_eq!(events, []);
}

#[cfg(feature = "obby")]
mod bots {
    use super::*;

    // {"commands":[{"name":"forecast"}]}
    const COMMANDS: &str = "eyJjb21tYW5kcyI6W3sibmFtZSI6ImZvcmVjYXN0In1dfQ==";
    // {"nick":"evil"}
    const INFO: &str = "eyJuaWNrIjoiZXZpbCJ9";

    #[test]
    fn only_somebody_who_can_be_a_bot_there_offers_commands() {
        let mut client = joined();
        let offer =
            |from: &str, to: &str| format!("@+draft/bot-cmds={COMMANDS} :{from}!u@h TAGMSG {to}");
        hear(&mut client, &[&offer("alice", "#obby")]);
        assert!(client.state().bots.is_empty(), "alice is a person");

        hear(&mut client, &[":s 352 me #obby u h s alice HB :0 Alice"]);
        hear(
            &mut client,
            &[
                ":s 005 me BOT=B :are supported",
                ":s 352 me #obby u h s alice HB :0 Alice",
            ],
        );
        hear(&mut client, &[&offer("alice", "#elsewhere")]);
        assert!(client.state().bots.is_empty(), "we are not in that channel");

        hear(&mut client, &[&offer("alice", "#obby")]);
        let commands = client.state().bots[0].commands.clone();
        assert_eq!(commands.map(|commands| commands.len()), Some(1));
    }

    // {"nick":"alice","name":"weather","options":
    // {"city":"Zürich","days":3,"ratio":0.5,"metric":true,"none":null}}
    const INVOKED: &str = "eyJuaWNrIjoiYWxpY2UiLCJuYW1lIjoid2VhdGhlciIsIm9wdGlvbnMiOnsiY2l0eSI6IlrDvHJpY2giLCJkYXlzIjozLCJyYXRpbyI6MC41LCJtZXRyaWMiOnRydWUsIm5vbmUiOm51bGx9fQ==";

    #[test]
    fn a_reply_of_a_bot_says_which_command_it_answers() {
        let mut client = joined();
        let reply = format!("@+draft/invoked-by={INVOKED};msgid=r1 :bot!u@h PRIVMSG #obby :sunny");
        hear(&mut client, &[&reply]);
        let live = said(&client, "#obby")[0].clone();
        let invoked = live.invoked_by.as_ref().expect("the tag is whole");
        assert_eq!(
            (invoked.nick.as_str(), invoked.command.as_str()),
            ("alice", "weather")
        );
        let options: Vec<_> = invoked
            .options
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            options,
            [
                ("city", "Zürich"),
                ("days", "3"),
                ("metric", "true"),
                ("ratio", "0.5")
            ]
        );
        assert!(live.tags.is_empty(), "the field says it: {:?}", live.tags);

        #[cfg(feature = "serde")]
        {
            let stored = serde_json::to_string(&live).expect("a host stores it");
            let loaded: ChatMessage = serde_json::from_str(&stored).expect("and loads it");
            assert_eq!(loaded, live);
        }
    }

    #[test]
    fn a_page_of_history_says_which_command_a_reply_answers() {
        let mut client = joined();
        let reply = format!("@+draft/invoked-by={INVOKED};msgid=r1 :bot!u@h NOTICE #obby :sunny");
        let events = replay(&mut client, "#obby", &[&reply]);
        let [Event::HistoryPage { messages, .. }] = events.as_slice() else {
            panic!("only the page: {events:?}");
        };
        assert_eq!(messages[0].invoked_by.as_ref().unwrap().command, "weather");
    }

    #[test]
    fn a_reply_with_a_broken_invocation_is_an_ordinary_message() {
        for broken in [
            "eyJuaWNrIjoiYWxpY2UifQ==",
            "eyJuYW1lIjoid2VhdGhlciJ9",
            "e29vcHM=",
            "W10=",
            "$$$",
        ] {
            let mut client = joined();
            let reply = format!("@+draft/invoked-by={broken} :bot!u@h PRIVMSG #obby :sunny");
            hear(&mut client, &[&reply]);
            let row = said(&client, "#obby")[0].clone();
            assert_eq!(
                (row.invoked_by, row.text.as_str()),
                (None, "sunny"),
                "{broken}"
            );
        }
    }

    #[test]
    fn a_person_cannot_announce_a_bot() {
        let mut client = joined();
        let line = format!("@obby.world/bot-info={INFO} :alice!u@h TAGMSG me");
        hear(&mut client, &[&line]);
        assert_eq!(client.state().bots, []);
    }
}

#[test]
fn a_message_says_the_username_and_the_host_of_its_sender() {
    let mut client = registered("message-tags batch");
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    hear(
        &mut client,
        &[
            ":bob!~b@home.example PRIVMSG #obby :live",
            ":irc.example.org NOTICE #obby :from the server",
        ],
    );
    let address = |message: &ChatMessage| (message.username.clone(), message.host.clone());
    let bob = (Some("~b".to_string()), Some("home.example".to_string()));
    let held = client.messages("#obby", None, 9);
    let held: Vec<_> = held.into_iter().map(address).collect();
    assert_eq!(held, [bob.clone(), (None, None)]);

    let page = hear(
        &mut client,
        &[
            ":s BATCH +h chathistory #obby",
            "@batch=h;msgid=1;time=2026-09-06T10:00:00.000Z :bob!~b@home.example PRIVMSG #obby :old",
            ":s BATCH -h",
        ],
    );
    let paged = page.iter().find_map(|event| match event {
        Event::HistoryPage { messages, .. } => messages.first(),
        _ => None,
    });
    assert_eq!(paged.map(address), Some(bob));
}
