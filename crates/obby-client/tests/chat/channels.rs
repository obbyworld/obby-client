//! Being in a channel: getting in, being kept out, and what the server says about it.

use std::collections::BTreeMap;

use super::{NOW, hear, registered, written};
use obby_client::{
    Client, Command, Event, LinkEncryption, ModelChange, Now, Parted, Person, SavedTarget,
    SendOptions, TargetSummary, Whois, WhoisSession,
};

fn changes(events: Vec<Event>) -> Vec<ModelChange> {
    let change = |event| match event {
        Event::ModelChanged { change } => Some(change),
        _ => None,
    };
    events.into_iter().filter_map(change).collect()
}

/// Why each channel these events name is one we are not in.
fn parted(events: Vec<Event>) -> Vec<(String, Parted)> {
    let part = |change| match change {
        ModelChange::ChannelParted { channel, why } => Some((channel, why)),
        _ => None,
    };
    changes(events).into_iter().filter_map(part).collect()
}

fn refused(code: &str, text: &str) -> Parted {
    Parted::Refused {
        code: code.into(),
        text: text.into(),
        forwarded_to: None,
    }
}

fn in_channel() -> Client {
    let mut client = registered("message-tags");
    hear(
        &mut client,
        &[":s 005 me CHANMODES=beI,k,l,imnpst PREFIX=(ov)@+ :are supported"],
    );
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    client
}

fn summary(client: &Client, name: &str) -> TargetSummary {
    let mut targets = client.targets().into_iter();
    targets
        .find(|target| target.name == name)
        .unwrap_or_default()
}

#[test]
fn a_moderated_channel_takes_messages_only_from_those_with_a_rank() {
    let mut client = in_channel();
    let may_write = |client: &mut Client, lines: &[&str]| {
        hear(client, lines);
        summary(client, "#obby").may_write
    };
    assert!(may_write(&mut client, &[":s 353 me = #obby :me @bob"]));
    assert!(!may_write(&mut client, &[":bob!u@h MODE #obby +m"]));
    assert!(may_write(&mut client, &[":bob!u@h MODE #obby +v me"]));
    assert!(!may_write(&mut client, &[":bob!u@h MODE #obby -v me"]));
    assert!(may_write(&mut client, &[":bob!u@h MODE #obby -m"]));

    hear(&mut client, &[":bob!u@h PRIVMSG me :hi"]);
    assert!(summary(&client, "bob").may_write);
}

#[test]
fn the_member_list_is_whole_with_and_without_the_names_a_join_implies() {
    let who = [
        ":s 352 me #obby u h s me H :0 me",
        ":s 352 me #obby u h s bob H@ :0 Bob",
        ":s 315 me #obby :End of /WHO list",
    ];
    for (caps, names) in [
        ("no-implicit-names", &[][..]),
        ("", &[":s 353 me = #obby :me @bob", ":s 366 me #obby :End"]),
    ] {
        let mut client = Client::new(obby_client::Config::new("me"));
        client.handle_connected(true, NOW);
        written(&mut client);
        hear(&mut client, &[&format!(":s CAP * LS :batch {caps}")]);
        let requested = written(&mut client).concat();
        assert_eq!(requested.contains("no-implicit-names"), !caps.is_empty());

        let mut client = registered(caps);
        hear(&mut client, &[":me!u@h JOIN #obby"]);
        assert_eq!(written(&mut client), ["WHO #obby"]);
        hear(&mut client, names);
        hear(&mut client, &who);
        let channel = client.isupport().fold("#obby");
        let members: Vec<(String, String)> = client
            .model()
            .members(&channel)
            .map(|member| (member.person.nick, member.prefixes))
            .collect();
        let expected = [("bob", "@"), ("me", "")];
        assert_eq!(members, expected.map(|(nick, is)| (nick.into(), is.into())));
    }
}

#[test]
fn a_refused_join_says_why() {
    let mut client = registered("");
    client.send(
        Command::Join {
            channel: "#staff".into(),
            key: None,
        },
        NOW,
    );
    let events = hear(&mut client, &[":s 475 me #staff :Cannot join channel (+k)"]);
    assert_eq!(events.len(), 1, "{events:?}");
    let why = refused("475", "Cannot join channel (+k)");
    assert_eq!(parted(events), [("#staff".to_string(), why)]);

    client.send(
        Command::Join {
            channel: "#gone".into(),
            key: None,
        },
        NOW,
    );
    let events = hear(&mut client, &[":s FAIL JOIN CHANNEL_CLOSED #gone :closed"]);
    assert_eq!(events.len(), 1, "{events:?}");
    let why = refused("CHANNEL_CLOSED", "closed");
    assert_eq!(parted(events), [("#gone".to_string(), why)]);
}

#[test]
fn a_forwarded_join_names_the_channel_we_come_to() {
    let forward = ":s 470 me #old #new :Forwarding to another channel";
    let join = |channel: &str| Command::Join {
        channel: channel.into(),
        key: None,
    };
    let why = Parted::Refused {
        code: "470".into(),
        text: "Forwarding to another channel".into(),
        forwarded_to: Some("#new".into()),
    };
    let mut client = registered("");
    client.send(join("#old"), NOW);
    let events = hear(&mut client, &[forward]);
    assert_eq!(parted(events), [("#old".to_string(), why)]);

    // our JOIN goes on in the other channel, and the server can refuse us that one too
    written(&mut client);
    client.send(join("#new"), NOW);
    assert_eq!(written(&mut client), [] as [&str; 0]);
    let events = hear(&mut client, &[":s 473 me #new :Cannot join channel (+i)"]);
    let why = refused("473", "Cannot join channel (+i)");
    assert_eq!(parted(events), [("#new".to_string(), why)]);

    client.send(join("#old"), NOW);
    let events = hear(&mut client, &[forward, ":me!u@h JOIN #new"]);
    let is_in = |change: &ModelChange| matches!(change, ModelChange::ChannelJoined { channel, .. } if channel == "#new");
    assert!(changes(events).iter().any(is_in));
    assert_eq!(client.targets().len(), 1);
}

#[test]
fn only_a_join_we_sent_can_be_refused() {
    let mut client = in_channel();
    let events = hear(
        &mut client,
        &[":s 477 me #obby :You need to log in to speak"],
    );
    assert_eq!(parted(events), []);
    assert_eq!(client.targets().len(), 1);
}

#[test]
fn a_saved_channel_and_its_messages_survive_a_refused_join() {
    let mut client = Client::new(obby_client::Config::new("me"));
    let mut said = in_channel();
    hear(&mut said, &[":bob!u@h PRIVMSG #obby :hello"]);
    client.restore(
        vec![SavedTarget {
            name: "#obby".into(),
            is_channel: true,
            messages: said
                .messages("#obby", None, 9)
                .into_iter()
                .cloned()
                .collect(),
            ..SavedTarget::default()
        }],
        None,
    );
    super::register(&mut client, "");
    let events = hear(&mut client, &[":s 473 me #obby :Cannot join channel (+i)"]);
    assert_eq!(parted(events).len(), 1);
    assert_eq!(client.messages("#obby", None, 9).len(), 1);

    // nothing on the server says we were ever in it, so leaving it is ours alone
    written(&mut client);
    client.send(
        Command::Part {
            channel: "#obby".into(),
            reason: None,
        },
        NOW,
    );
    assert_eq!(written(&mut client), [] as [&str; 0]);
    let events = hear(&mut client, &[]);
    assert_eq!(parted(events), [("#obby".to_string(), Parted::Left)]);
    assert_eq!(client.targets(), []);
}

#[test]
fn a_saved_channel_is_asked_for_again_after_too_many_joins() {
    let at = |monotonic_ms| Now {
        monotonic_ms,
        unix_ms: 0,
    };
    let mut client = in_channel();
    client.handle_disconnected();
    super::register(&mut client, "");
    hear(&mut client, &[":s 500 me #obby :Too many join requests"]);
    written(&mut client);

    client.tick(at(29_000));
    assert_eq!(written(&mut client), [] as [&str; 0]);
    client.tick(at(30_000));
    assert_eq!(written(&mut client), ["JOIN #obby"]);
}

#[test]
fn a_kick_says_who_and_why() {
    let mut client = in_channel();
    let events = hear(&mut client, &[":op!u@h KICK #obby me :read the rules"]);
    let why = Parted::Kicked {
        by: "op".into(),
        reason: Some("read the rules".into()),
    };
    assert_eq!(parted(events), [("#obby".to_string(), why)]);
}

#[test]
fn we_are_a_member_from_our_own_join_on() {
    let client = in_channel();
    let members = client.members("#obby");
    assert_eq!(
        members.first().map(|me| me.person.nick.as_str()),
        Some("me")
    );
}

#[test]
fn a_topic_says_who_set_it_and_when() {
    let mut client = in_channel();
    let events = hear(
        &mut client,
        &[
            ":s 332 me #obby :welcome",
            ":s 333 me #obby amy!u@h 1788688770",
        ],
    );
    let topic = |text: Option<&str>, by: Option<&str>, at_ms| ModelChange::ChannelTopicChanged {
        channel: "#obby".into(),
        topic: text.map(Into::into),
        by: by.map(Into::into),
        at_ms,
    };
    assert_eq!(
        changes(events),
        [
            topic(Some("welcome"), None, None),
            topic(Some("welcome"), Some("amy"), Some(1_788_688_770_000)),
        ]
    );
    let events = hear(&mut client, &[":s 331 me #obby :No topic is set"]);
    assert_eq!(changes(events), [topic(None, None, None)]);

    hear(
        &mut client,
        &["@time=2026-09-06T10:00:00.000Z :bob!u@h TOPIC #obby :new"],
    );
    let held = summary(&client, "#obby");
    assert_eq!(held.topic_by.as_deref(), Some("bob"));
    assert_eq!(held.topic_at_ms, Some(1_788_688_800_000));
}

#[test]
fn the_server_lists_every_mode_a_channel_has() {
    let mut client = in_channel();
    hear(
        &mut client,
        &[
            ":op!u@h MODE #obby +i",
            ":s 324 me #obby +ntk hunter2",
            ":op!u@h MODE #obby +b *!*@spam.example",
        ],
    );
    let expected = BTreeMap::from([('k', Some("hunter2".to_string())), ('n', None), ('t', None)]);
    assert_eq!(
        summary(&client, "#obby").modes,
        expected,
        "a ban is on a list of the channel and is no mode of it"
    );
}

#[test]
fn a_new_host_and_a_new_real_name_reach_the_person() {
    let mut client = in_channel();
    let events = hear(
        &mut client,
        &[
            ":bob!u@h JOIN #obby",
            ":bob!u@h CHGHOST ident cloak.example",
            ":bob!ident@cloak.example SETNAME :Bob Smith",
        ],
    );
    assert!(matches!(
        changes(events).last(),
        Some(ModelChange::MemberChanged { member, .. })
            if member.person.username.as_deref() == Some("ident")
                && member.person.host.as_deref() == Some("cloak.example")
                && member.person.realname.as_deref() == Some("Bob Smith")
    ));
}

#[test]
fn we_are_away_once_the_server_says_so() {
    let mut client = registered("");
    client.send(
        Command::SetAway {
            message: Some("lunch".into()),
        },
        NOW,
    );
    assert_eq!(client.state().me.away, None);
    let events = hear(
        &mut client,
        &[":s 306 me :You have been marked as being away"],
    );
    assert!(matches!(
        &changes(events)[..],
        [ModelChange::PersonChanged { person }] if person.away.as_deref() == Some("lunch")
    ));
    assert_eq!(client.state().me.away.as_deref(), Some("lunch"));
    let again = hear(
        &mut client,
        &[":s 306 me :You have been marked as being away"],
    );
    assert_eq!(again, [], "some servers also send us our own AWAY");

    client.handle_disconnected();
    assert_eq!(client.state().me.away, None);
    super::register(&mut client, "");
    assert!(written(&mut client).contains(&"AWAY lunch".to_string()));

    hear(
        &mut client,
        &[":s 306 me :You have been marked as being away"],
    );
    hear(
        &mut client,
        &[":s 305 me :You are no longer marked as being away"],
    );
    assert_eq!(client.state().me.away, None);
}

#[test]
fn a_whois_keeps_each_connection_apart() {
    let mut client = registered("message-tags batch obby.world/whois");
    let events = hear(
        &mut client,
        &[
            ":s BATCH +w obby.world/whois bob",
            "@batch=w :s 311 me bob ident host.example * :Bob Smith",
            "@batch=w :s 301 me bob :on holiday",
            "@batch=w :s BATCH +g obby.world/whois-security-groups 2",
            "@batch=g :s 320 me bob :known-users",
            "@batch=g :s 320 me bob :tls-users",
            "@batch=w :s BATCH -g",
            "@batch=w :s BATCH +s1 obby.world/whois-session 1 2",
            "@batch=s1 :s 378 me bob :is connecting from bob@home.example 192.0.2.1",
            "@batch=s1 :s 671 me bob :is using a Secure Connection [TLSv1.3]",
            "@batch=s1 :s 276 me bob :has client certificate fingerprint a1b2",
            "@batch=s1 :s 317 me bob 42 1788688770 :seconds idle, signon time",
            "@batch=s1 :s 344 me bob GB :is connecting from United Kingdom",
            "@batch=s1 :s 569 me bob 2856 :is connecting from AS2856 [British Telecom]",
            "@batch=w :s BATCH -s1",
            "@batch=w :s BATCH +s2 obby.world/whois-session 2 2",
            "@batch=s2 :s 378 me bob :is connecting from *@phone.example 192.0.2.2",
            "@batch=w :s BATCH -s2",
            "@batch=w :s 318 me bob :End of /WHOIS list.",
            ":s BATCH -w",
        ],
    );
    let text = |text: &str| Some(text.to_string());
    let expected = Whois {
        nick: "bob".into(),
        username: text("ident"),
        host: text("host.example"),
        realname: text("Bob Smith"),
        away: text("on holiday"),
        security_groups: vec!["known-users".into(), "tls-users".into()],
        sessions: vec![
            WhoisSession {
                host: text("bob@home.example"),
                ip: text("192.0.2.1"),
                encryption: LinkEncryption::Encrypted {
                    text: "is using a Secure Connection [TLSv1.3]".into(),
                },
                certificate: text("a1b2"),
                idle_s: Some(42),
                signon_ms: Some(1_788_688_770_000),
                country_code: text("GB"),
                country: text("United Kingdom"),
                network: text("AS2856 [British Telecom]"),
            },
            WhoisSession {
                host: text("*@phone.example"),
                ip: text("192.0.2.2"),
                encryption: LinkEncryption::Plain,
                ..WhoisSession::default()
            },
        ],
        session_count: Some(2),
        complete: true,
        ..Whois::default()
    };
    assert_eq!(
        changes(events),
        [ModelChange::WhoisReceived {
            nick: "bob".into(),
            whois: Some(Box::new(expected)),
        }]
    );
}

#[test]
fn a_reply_from_someone_away_says_so() {
    let mut client = in_channel();
    hear(
        &mut client,
        &[":bob!u@h JOIN #obby", ":s 301 me bob :on holiday"],
    );
    let away = client.person("bob").and_then(|bob| bob.away.clone());
    assert_eq!(away.as_deref(), Some("on holiday"));
}

fn whois(client: &mut Client, nick: &str, lines: &[&str]) -> Vec<Event> {
    client.send(Command::Whois { nick: nick.into() }, NOW);
    hear(client, lines)
}

/// The host each finished `WHOIS` gave, or nothing for a nick that nobody has.
fn whois_hosts(events: &[Event]) -> Vec<Option<String>> {
    let host = |event: &Event| match event {
        Event::ModelChanged {
            change: ModelChange::WhoisReceived { whois, .. },
        } => Some(whois.as_ref().and_then(|whois| whois.host.clone())),
        _ => None,
    };
    events.iter().filter_map(host).collect()
}

#[test]
fn a_whois_of_a_nick_that_nobody_has_says_so_once() {
    let mut client = registered("");
    let there = [":s 311 me bob u old.example * :Bob", ":s 318 me bob :End"];
    let gone = [":s 401 me Bob :No such nick", ":s 318 me Bob :End"];
    let events = whois(&mut client, "bob", &there);
    assert_eq!(whois_hosts(&events), [Some("old.example".into())]);
    for lines in [&gone[..], &gone[1..], &gone[..1], &gone[..]] {
        let events = whois(&mut client, "Bob", lines);
        assert_eq!(whois_hosts(&events), [None]);
        assert_eq!(events.len(), 1, "{events:?}");
    }
    // a message to them is refused as well, whichever answer comes first
    client.send(
        Command::Send {
            id: 1,
            target: "bob".into(),
            text: "hi".into(),
            options: SendOptions::default(),
        },
        NOW,
    );
    let refusals = [gone[0], gone[0], gone[1]];
    let events = whois(&mut client, "bob", &refusals);
    assert_eq!(whois_hosts(&events), [None]);
    let is_failed = |event: &&Event| matches!(event, Event::SendFailed { id: 1, .. });
    assert_eq!(events.iter().filter(is_failed).count(), 1, "{events:?}");
}

#[test]
fn a_message_and_a_whois_of_somebody_who_is_gone_each_get_their_own_answer() {
    let say = Command::Send {
        id: 1,
        target: "bob".into(),
        text: "hi".into(),
        options: SendOptions::default(),
    };
    let ask = Command::Whois { nick: "bob".into() };
    let gone = ":s 401 me bob :No such nick";
    let (said, asked) = (
        [gone, ":s PONG s :obby-sent-0-1"],
        [gone, ":s 318 me bob :End"],
    );
    for (commands, lines) in [
        ([say.clone(), ask.clone()], [said, asked]),
        ([ask, say], [asked, said]),
    ] {
        let mut client = registered("");
        for command in commands {
            client.send(command, NOW);
        }
        let events = hear(&mut client, &lines.concat());
        assert_eq!(whois_hosts(&events), [None]);
        let is_end = |event: &&Event| {
            matches!(
                event,
                Event::SendFailed { .. } | Event::SendConfirmed { .. }
            )
        };
        let ends: Vec<_> = events.iter().filter(is_end).collect();
        assert!(
            matches!(ends[..], [Event::SendFailed { id: 1, .. }]),
            "{ends:?}"
        );
    }
}

#[test]
fn a_new_person_never_has_the_name_and_login_of_an_old_one() {
    let known = [
        ":me!u@h JOIN #obby",
        ":bob!u@h JOIN #obby",
        ":s 354 me 332 #obby u old.example bob H*B bobby :Bob Smith",
        ":s 315 me #obby :End",
        ":bob!u@h AWAY :lunch",
        ":s 761 me bob avatar * :https://old.example/a.png",
        ":bob!u@h PRIVMSG me :hi",
        ":s 311 me bob u old.example * :Bob",
        ":s 330 me bob bobby :is logged in as",
        ":s 318 me bob :End",
    ];
    let left = ":me!u@h PART #obby";
    for (gone, has_picture) in [
        (&[":bob!u@h QUIT :bye"][..], false),
        (&[":bob!u@h PART #obby"], false),
        (&[left], true),
        (&[left, ":s 731 me :bob"], false),
        (&[left, ":s 401 me bob :No such nick"], false),
    ] {
        let mut client = registered("extended-join");
        hear(&mut client, &known);
        let bob = client.person("bob").expect("a person").clone();
        assert_eq!(bob.account.as_deref(), Some("bobby"));
        assert!(bob.bot && bob.away.is_some() && bob.metadata.len() == 1);
        let changes = changes(hear(&mut client, gone));
        let forgotten = Person {
            nick: "bob".into(),
            ..Person::default()
        };
        let kept = Person {
            username: None,
            host: None,
            account: None,
            realname: None,
            operator: false,
            ..bob
        };
        let expected = if has_picture { kept } else { forgotten };
        let bob = client.person("bob").expect("our conversation");
        assert_eq!(*bob, expected, "after {gone:?}");
        let told = changes
            .iter()
            .any(|it| matches!(it, ModelChange::PersonChanged { person } if **person == expected));
        assert!(told || has_picture, "after {gone:?}");
    }

    let mut client = registered("extended-join");
    hear(&mut client, &known);
    hear(&mut client, &[":bob!u@h NICK rob"]);
    let key = |client: &Client, nick| client.isupport().fold(nick);
    assert!(client.model().whois(&key(&client, "bob")).is_none());
    let moved = client.model().whois(&key(&client, "rob")).expect("moved");
    assert_eq!(moved.nick, "rob");
}

fn leave(client: &mut Client) {
    client.send(
        Command::Part {
            channel: "#obby".into(),
            reason: None,
        },
        NOW,
    );
}

fn join(client: &mut Client) {
    client.send(
        Command::Join {
            channel: "#obby".into(),
            key: None,
        },
        NOW,
    );
}

const LEFT: &str = ":me!u@h PART #obby";
const CAME: &str = ":me!u@h JOIN #obby";
const NO: &str = ":s 477 me #obby :Only for our members";

/// How often the server let us in, and how often it said no.
fn answers(client: &mut Client, lines: &[&str]) -> (usize, usize) {
    let changes = changes(hear(client, lines));
    let count = |is_it: fn(&ModelChange) -> bool| changes.iter().filter(|it| is_it(it)).count();
    (
        count(|it| matches!(it, ModelChange::ChannelJoined { .. })),
        count(|it| {
            let why = match it {
                ModelChange::ChannelParted { why, .. } => Some(why),
                _ => None,
            };
            matches!(why, Some(Parted::Refused { .. }))
        }),
    )
}

#[test]
fn a_join_right_after_a_part_is_answered_like_any_other() {
    for (lines, expected, is_in) in [
        (&[LEFT, NO][..], (0, 1), false),
        (&[LEFT, CAME], (1, 0), true),
    ] {
        let mut client = in_channel();
        written(&mut client);
        leave(&mut client);
        join(&mut client);
        join(&mut client);
        assert_eq!(written(&mut client), ["PART #obby", "JOIN #obby"]);
        assert_eq!(answers(&mut client, lines), expected);
        assert_eq!(client.targets().len(), usize::from(is_in));
    }
}

#[test]
fn leaving_and_joining_again_and_again_sends_and_answers_each() {
    for (lines, expected) in [
        ([LEFT, CAME, LEFT, NO], (1, 1)),
        ([LEFT, CAME, LEFT, CAME], (2, 0)),
        ([LEFT, NO, ":s 442 me #obby :Not in it", NO], (0, 2)),
    ] {
        let mut client = in_channel();
        written(&mut client);
        for _ in 0..2 {
            leave(&mut client);
            join(&mut client);
        }
        let sent = ["PART #obby", "JOIN #obby"].repeat(2);
        assert_eq!(written(&mut client), sent);
        assert_eq!(answers(&mut client, &lines), expected, "{lines:?}");
    }

    // the first join is still on its way when we leave again
    let mut client = registered("message-tags");
    join(&mut client);
    leave(&mut client);
    join(&mut client);
    assert_eq!(
        written(&mut client),
        ["JOIN #obby", "PART #obby", "JOIN #obby"]
    );
    assert_eq!(answers(&mut client, &[CAME, LEFT, NO]), (1, 1));
}

#[test]
fn a_refused_part_leaves_us_in_the_channel_whatever_the_server_says_of_it() {
    let mut client = in_channel();
    leave(&mut client);
    join(&mut client);
    let refused = ":s 482 me #obby :You cannot leave";
    assert_eq!(answers(&mut client, &[refused, NO]), (0, 0));
    assert_eq!(client.targets().len(), 1);
    assert_eq!(client.members("#obby").len(), 1);

    leave(&mut client);
    join(&mut client);
    assert_eq!(answers(&mut client, &[LEFT, NO]), (0, 1));
}

#[test]
fn a_whois_waits_for_the_nick_it_asks_about_whatever_that_person_does() {
    for leaves in [":bob!u@h QUIT :bye", ":bob!u@h NICK alice"] {
        let mut client = registered("message-tags");
        let there = [":me!u@h JOIN #obby", ":bob!u@h JOIN #obby"];
        hear(&mut client, &there);
        let lines = [leaves, ":s 401 me bob :No such nick", ":s 318 me bob :End"];
        assert_eq!(whois_hosts(&whois(&mut client, "bob", &lines)), [None]);
        let events = hear(&mut client, &[":s 401 me alice :No such nick"]);
        assert_eq!(whois_hosts(&events), [] as [Option<String>; 0]);
    }
    // nor does somebody who takes the nick answer for the one we ask about
    let mut client = registered("message-tags");
    hear(&mut client, &[":me!u@h JOIN #obby", ":eve!u@h JOIN #obby"]);
    let lines = [":eve!u@h NICK bob", ":s 318 me bob :End"];
    assert_eq!(whois_hosts(&whois(&mut client, "bob", &lines)), [None]);
}

#[test]
fn a_forward_names_a_channel_or_nothing() {
    for (named, expected) in [("#lobby", Some("#lobby")), ("Forwarding", None)] {
        let mut client = registered("message-tags");
        join(&mut client);
        let line = format!(":s 470 me #obby {named} :Forwarding to another channel");
        let changes = changes(hear(&mut client, &[&line]));
        let [
            ModelChange::ChannelParted {
                why: Parted::Refused { forwarded_to, .. },
                ..
            },
        ] = &changes[..]
        else {
            panic!("{changes:?}");
        };
        assert_eq!(forwarded_to.as_deref(), expected);
    }
}

#[test]
fn we_leave_a_channel_after_what_we_said_there() {
    let mut client = in_channel();
    written(&mut client);
    let text = vec!["words ".repeat(60); 12].join("\n");
    let say = |target: &str, id| Command::Send {
        id,
        target: target.into(),
        text: text.clone().into(),
        options: SendOptions::default(),
    };
    client.send(say("#obby", 1), NOW);
    leave(&mut client);
    join(&mut client);
    let mut lines = written(&mut client);
    for second in 1..120 {
        client.tick(Now {
            monotonic_ms: second * 1_000,
            unix_ms: 0,
        });
        // the keepalive and the question behind the message want an answer
        for ping in written(&mut client) {
            if let Some(token) = ping.strip_prefix("PING ") {
                client.handle_bytes(format!(":s PONG s :{token}\r\n").as_bytes(), NOW);
            }
            lines.push(ping);
        }
    }
    let words: Vec<_> = lines
        .iter()
        .filter_map(|line| line.split(' ').next())
        .collect();
    let said = words.iter().rposition(|word| *word == "PRIVMSG");
    let (left, came) = (
        words.iter().position(|word| *word == "PART"),
        words.iter().position(|word| *word == "JOIN"),
    );
    assert!(said.is_some() && said < left && left < came, "{words:?}");
}
