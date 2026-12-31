//! Who is composing a message, in chats that change their name.

use super::{NOW, hear, registered};
use obby_client::{Client, Command, Event, Now};

fn typing(client: &Client) -> Vec<(String, usize)> {
    let chats = client.targets().into_iter();
    chats.map(|chat| (chat.name, chat.typing.len())).collect()
}

fn stopped(events: &[Event]) -> Vec<(&str, &str)> {
    let stopped = events.iter().filter_map(|event| match event {
        Event::TypingChanged {
            target,
            nick,
            active: false,
        } => Some((target.as_str(), nick.as_str())),
        _ => None,
    });
    stopped.collect()
}

#[test]
fn nobody_types_in_a_chat_under_its_new_name_until_they_say_so() {
    for (rename, from, to) in [
        (":s RENAME #obby #world :moved", "#obby", "#world"),
        (":bob!u@h NICK robert", "bob", "robert"),
        (":s RENAME #obby #other :merged", "#other", "#other"),
        (":bob!u@h NICK amy", "amy", "amy"),
        (":s 005 me CASEMAPPING=ascii :are supported", "bob", "bob"),
    ] {
        let mut client = registered("message-tags");
        hear(
            &mut client,
            &[
                ":me!u@h JOIN #obby",
                ":me!u@h JOIN #other",
                ":bob!u@h PRIVMSG me :hi",
                ":amy!u@h PRIVMSG me :hi",
                "@+typing=active :bob!u@h TAGMSG #obby",
                "@+typing=active :bob!u@h TAGMSG #other",
                "@+typing=active :bob!u@h TAGMSG me",
                "@+typing=active :amy!u@h TAGMSG me",
            ],
        );
        let events = hear(&mut client, &[rename]);
        let is_stopped = stopped(&events).iter().any(|(chat, _)| *chat == from);
        assert!(is_stopped, "{rename}: {events:?}");
        assert!(typing(&client).contains(&(to.to_owned(), 0)), "{rename}");

        client.tick(Now {
            monotonic_ms: 60_000,
            ..NOW
        });
        let is_typing = |(_, count): &(String, usize)| *count > 0;
        assert!(!typing(&client).iter().any(is_typing), "{rename}");
    }
}

#[test]
fn nobody_sees_somebody_type_whom_they_ignore() {
    let mut client = registered("message-tags");
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    client.send(
        Command::SetIgnored {
            masks: vec!["*!*@spam.example".into()],
        },
        NOW,
    );
    let events = hear(
        &mut client,
        &[
            "@+typing=active :eve!e@spam.example TAGMSG #obby",
            "@+typing=active :bob!b@home.example TAGMSG #obby",
        ],
    );
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(typing(&client), [("#obby".to_string(), 1)]);
}

#[test]
fn somebody_who_types_stops_when_the_reader_ignores_them() {
    let mut client = registered("message-tags");
    let lines = [
        ":me!u@h JOIN #obby",
        ":eve!e@spam.example JOIN #obby",
        ":bob!b@home.example JOIN #obby",
        "@+typing=active :eve!e@spam.example TAGMSG #obby",
        "@+typing=active :bob!b@home.example TAGMSG #obby",
    ];
    hear(&mut client, &lines);
    client.send(
        Command::SetIgnored {
            masks: vec!["*!*@spam.example".into()],
        },
        NOW,
    );
    assert_eq!(stopped(&hear(&mut client, &[])), [("#obby", "eve")]);
    assert_eq!(typing(&client), [("#obby".to_string(), 1)]);
}
