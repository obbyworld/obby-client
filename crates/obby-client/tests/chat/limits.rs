//! What we hold stays small, however much a server or the people on it send.

use super::{NOW, hear, registered, written};
use obby_client::{Client, Command, Event, ModelChange, SendOptions};

/// Hear these lines in one read, as a flood arrives.
fn flood(client: &mut Client, lines: impl IntoIterator<Item = String>) {
    let lines: Vec<String> = lines.into_iter().collect();
    client.handle_bytes((lines.join("\r\n") + "\r\n").as_bytes(), NOW);
}

fn events(client: &mut Client) -> Vec<Event> {
    core::iter::from_fn(|| client.poll_event()).collect()
}

fn in_channel(caps: &str) -> Client {
    let mut client = registered(caps);
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    written(&mut client);
    client
}

#[test]
fn a_host_that_falls_behind_still_hears_everything_it_has_to_act_on() {
    let mut client = in_channel("message-tags");
    client.send(
        Command::Send {
            id: 7,
            target: "#obby".into(),
            text: "hello".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    written(&mut client);
    // one short line about somebody in many channels is one event for each of them
    let shared = (1..100).flat_map(|n| {
        [
            format!(":me!u@h JOIN #c{n}"),
            format!(":bob!u@h JOIN #c{n}"),
        ]
    });
    flood(&mut client, shared);
    events(&mut client);
    flood(
        &mut client,
        (0..1_000).map(|n| format!(":bob!u@h AWAY :{n}")),
    );
    client.handle_disconnected();
    flood(&mut client, [":s 999 me :after the loss".into()]);

    let heard = events(&mut client);
    let (changes, rest): (Vec<Event>, Vec<Event>) = heard
        .into_iter()
        .partition(|event| matches!(event, Event::ModelChanged { .. }));
    assert_eq!(changes.len(), 65_536);
    let failed = |event: &Event| matches!(event, Event::SendFailed { id: 7, .. });
    let redial = |event: &Event| matches!(event, Event::ReconnectAfter { .. });
    assert!(rest.iter().any(failed) && rest.iter().any(redial));
    let Some(Event::EventsLost { count }) = rest.last() else {
        panic!("{rest:?}");
    };
    assert!(*count > 99 * 1_000 - 65_536);

    assert_eq!(hear(&mut client, &[":s 999 me :next"]).len(), 1);
}

#[test]
fn over_a_thousand_private_chats_the_one_silent_longest_makes_room() {
    let mut client = registered("server-time");
    let from = |n: usize, minute: usize| {
        let (hour, minute) = (minute / 60, minute % 60);
        format!("@time=2026-01-01T{hour:02}:{minute:02}:00.000Z :n{n}!u@h PRIVMSG me :hi")
    };
    flood(&mut client, (0..1_000).map(|n| from(n, n)));
    flood(&mut client, [from(0, 1_000), from(1_000, 1_001)]);
    let has = |nick: &str| client.targets().iter().any(|chat| chat.name == nick);
    assert_eq!(client.targets().len(), 1_000);
    assert!(has("n0") && has("n1000"));
    assert!(!has("n1"));
}

#[test]
fn a_server_cannot_put_us_in_channels_without_end() {
    let mut client = registered("");
    flood(
        &mut client,
        (0..1_100).map(|n| format!(":me!u@h JOIN #c{n}")),
    );
    assert_eq!(client.targets().len(), 1_000);
}

#[test]
fn a_channel_has_a_limit_on_its_members() {
    let mut client = in_channel("");
    let names = |hundred: usize| {
        let nicks: Vec<String> = (0..100).map(|n| format!("n{hundred}x{n}")).collect();
        format!(":s 353 me = #obby :{}", nicks.join(" "))
    };
    flood(&mut client, (0..201).map(names));
    let channel = client.isupport().fold("#obby");
    assert_eq!(client.model().members(&channel).count(), 20_000);
}

#[test]
fn a_target_has_a_limit_on_its_metadata() {
    let mut client = in_channel("draft/metadata-2");
    let set = |key: usize, value: &str| format!(":s METADATA #obby key{key} * :{value}");
    flood(&mut client, (0..100).map(|key| set(key, "a")));
    let changed = events(&mut client);
    let is_metadata = |event: &&Event| {
        matches!(
            event,
            Event::ModelChanged {
                change: ModelChange::MetadataChanged { .. }
            }
        )
    };
    assert_eq!(changed.iter().filter(is_metadata).count(), 64);

    flood(&mut client, [set(0, "b")]);
    let channel = client.isupport().fold("#obby");
    let channel = client.model().channel(&channel).expect("joined");
    assert_eq!(channel.metadata.len(), 64);
    assert_eq!(
        channel.metadata.get("key0").map(String::as_str),
        Some("b"),
        "a key we hold still changes"
    );
}

#[test]
fn only_so_many_people_type_in_one_chat() {
    let mut client = in_channel("message-tags");
    flood(
        &mut client,
        (0..150).map(|n| format!("@+typing=active :n{n}!u@h TAGMSG #obby")),
    );
    let typing = |event: &Event| matches!(event, Event::TypingChanged { active: true, .. });
    assert_eq!(
        events(&mut client).iter().filter(|e| typing(e)).count(),
        100
    );
}

#[test]
fn a_channel_and_we_have_a_limit_on_modes() {
    let mut client = in_channel("draft/named-modes");
    let letters = || (0..200).filter_map(|n| char::from_u32(0x4e00 + n));
    let all: String = letters().collect();
    let reply = format!(":s 324 me #obby +{all}");
    let modes = |client: &Client| {
        let channel = client.isupport().fold("#obby");
        let channel = client.model().channel(&channel).expect("joined");
        (channel.modes.len(), channel.named_modes.len())
    };
    flood(
        &mut client,
        letters().map(|letter| format!(":s MODE #obby +{letter}")),
    );
    assert_eq!(modes(&client), (128, 0));
    flood(&mut client, [reply]);
    assert_eq!(modes(&client), (128, 0));
    flood(&mut client, [format!(":me MODE me :+{all}")]);
    assert_eq!(client.model().me.modes.chars().count(), 128);
    flood(
        &mut client,
        (0..200).map(|n| format!(":s PROP #obby +name{n}")),
    );
    assert_eq!(modes(&client), (128, 128));
}

#[test]
fn a_server_cannot_make_us_watch_someone() {
    let mut client = registered("");
    client.send(
        Command::WatchNicks {
            nicks: vec!["alice".into()],
        },
        NOW,
    );
    hear(&mut client, &[":s 730 me :alice!u@h,bob!u@h"]);
    let watched = client.state().watched;
    let nicks: Vec<_> = watched.iter().map(|watched| &watched.nick).collect();
    assert_eq!(nicks, ["alice"]);
}

#[test]
fn a_token_that_grows_many_times_is_one_unread_event() {
    let mut client = registered("");
    flood(
        &mut client,
        (0..200).map(|_| format!(":s 005 me {}:are supported", "A+=xy B=1 ".repeat(20))),
    );
    let told: Vec<(String, usize)> = events(&mut client)
        .into_iter()
        .filter_map(|event| match event {
            Event::IsupportToken { token, value } => Some((token, value?.len())),
            _ => None,
        })
        .collect();
    assert_eq!(told, [("A".into(), 8_000), ("B".into(), 1)]);
}

#[test]
fn somebody_who_leaves_takes_only_what_we_know_of_them() {
    let mut client = in_channel("");
    flood(
        &mut client,
        [
            ":bob!u@h JOIN #obby".into(),
            ":s 311 me bob u h * :Bob".into(),
            ":s 318 me bob :End".into(),
            ":s 311 me carol u h * :Carol".into(),
            ":carol!u@h AWAY :lunch".into(),
            ":bob!u@h QUIT :bye".into(),
        ],
    );
    let knows = |nick: &str| {
        let key = client.isupport().fold(nick);
        let model = client.model();
        (model.person(&key).is_some(), model.whois(&key).is_some())
    };
    assert_eq!(knows("bob"), (false, false));
    assert_eq!(knows("carol"), (true, true));
}

#[test]
fn people_we_share_nothing_with_do_not_pile_up() {
    let mut client = in_channel("");
    hear(&mut client, &[":bob!u@h JOIN #obby"]);
    flood(
        &mut client,
        (0..5_000).map(|n| format!(":n{n}!u@h AWAY :lunch")),
    );
    let is_known = |nick: &str| {
        let key = client.isupport().fold(nick);
        client.model().person(&key).is_some()
    };
    let strangers = (0..5_000).filter(|n| is_known(&format!("n{n}"))).count();
    assert!(strangers <= 1_000, "{strangers}");
    assert!(is_known("bob"));
}
