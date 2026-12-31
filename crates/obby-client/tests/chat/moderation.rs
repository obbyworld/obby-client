//! Running a channel: who may be in it, what its modes are, and who is invited.

use std::collections::BTreeSet;

use super::{NOW, hear, registered, written};
use obby_client::{
    Client, Command, Config, Event, ExtendedBans, Invitation, ListedChannel, ListedMask,
    ModelChange, NamedMode, NamedModeKind, Now, Refusal, SendFailure,
};

const EVERYTHING: &str = "message-tags batch labeled-response setname draft/named-modes \
     draft/metadata-2 obby.world/invitation";

/// What a command puts on the wire, without the labels.
fn wire(client: &mut Client, command: Command) -> Vec<String> {
    client.send(command, NOW);
    let unlabelled = |line: String| match line.split_once(' ') {
        Some((tags, rest)) if tags.starts_with('@') => rest.to_string(),
        _ => line,
    };
    written(client).into_iter().map(unlabelled).collect()
}

fn set_mode(modes: &str, args: &[&str]) -> Command {
    Command::SetMode {
        id: None,
        target: "#obby".into(),
        modes: modes.into(),
        args: args.iter().map(ToString::to_string).collect(),
    }
}

fn set_named_mode(name: &str, set: bool, value: Option<&str>) -> Command {
    Command::SetNamedMode {
        id: None,
        channel: "#obby".into(),
        name: name.into(),
        set,
        value: value.map(Into::into),
    }
}

#[test]
fn each_way_to_run_a_channel_is_one_line() {
    let channel = || "#obby".to_string();
    let kick = |reason: Option<&str>| Command::Kick {
        id: None,
        channel: channel(),
        nick: "bob".into(),
        reason: reason.map(Into::into),
    };
    let cases = [
        (kick(None), "KICK #obby bob"),
        (kick(Some("too loud")), "KICK #obby bob :too loud"),
        (
            set_mode("+bl-k", &["*!*@spam.example,x", "20", "key"]),
            "MODE #obby +bl-k *!*@spam.example,x 20 key",
        ),
        (
            set_named_mode("limit", true, Some("20")),
            "PROP #obby +limit=20",
        ),
        (
            set_named_mode("obsidianirc/nocolor", false, None),
            "PROP #obby -obsidianirc/nocolor",
        ),
        (
            Command::ListMasks {
                channel: channel(),
                mode: 'e',
            },
            "MODE #obby e",
        ),
        (
            Command::Invite {
                id: None,
                nick: "bob".into(),
                channel: channel(),
            },
            "INVITE bob #obby",
        ),
        (
            Command::SetRealname {
                realname: "Bob Smith".into(),
            },
            "SETNAME :Bob Smith",
        ),
        (
            Command::SetMetadata {
                target: Some(channel()),
                key: "avatar".into(),
                value: None,
            },
            "METADATA #obby SET avatar",
        ),
    ];
    let mut client = registered(EVERYTHING);
    for (command, line) in cases {
        assert_eq!(wire(&mut client, command), [line]);
    }
}

#[test]
fn an_argument_that_would_be_two_is_refused() {
    let list_masks = |mode| Command::ListMasks {
        channel: "#obby".into(),
        mode,
    };
    let mut client = registered(EVERYTHING);
    for command in [
        set_mode("+b x", &[]),
        set_mode("", &[]),
        set_mode("+b", &["a b"]),
        set_mode("+b", &[":a"]),
        set_named_mode("a b", true, None),
        set_named_mode("limit=2", true, None),
        set_named_mode("limit", true, Some("2 +key=x")),
        list_masks('o'),
        Command::ListChannels {
            filters: vec!["a b".into()],
        },
        Command::FetchMetadata {
            targets: vec!["bob * SET".into()],
        },
        Command::Kick {
            id: None,
            channel: "#obby".into(),
            nick: "bob,amy".into(),
            reason: None,
        },
    ] {
        assert_eq!(wire(&mut client, command.clone()), [] as [&str; 0]);
        let events = hear(&mut client, &[]);
        assert!(
            matches!(&events[..], [Event::CommandRefused { .. }]),
            "{command:?} gave {events:?}"
        );
    }
}

#[test]
fn a_channel_tells_its_modes_in_every_form_the_server_has() {
    let ask = || Command::RequestModes {
        channel: "#obby".into(),
    };
    let mut client = registered(EVERYTHING);
    assert_eq!(wire(&mut client, ask()), ["PROP #obby", "MODE #obby"]);
    assert_eq!(wire(&mut registered(""), ask()), ["MODE #obby"]);
}

#[test]
fn a_mask_list_is_one_event_when_it_ends() {
    let mut client = registered("");
    let mask = |mask: &str, by: Option<&str>, set_ms| ListedMask {
        mask: mask.into(),
        by: by.map(Into::into),
        set_ms,
    };
    for (mode, entry, end) in [('b', 367, 368), ('e', 348, 349), ('I', 346, 347)] {
        let events = hear(
            &mut client,
            &[
                &format!(":s {entry} me #obby *!*@a.example amy!u@h 1788688770"),
                &format!(":s {entry} me #obby *!*@b.example"),
                &format!(":s {end} me #obby :End of list"),
                &format!(":s {end} me #obby :End of list"),
            ],
        );
        let listed = |masks| Event::MasksListed {
            channel: "#obby".into(),
            mode,
            masks,
        };
        assert_eq!(
            events,
            [
                listed(vec![
                    mask("*!*@a.example", Some("amy"), Some(1_788_688_770_000)),
                    mask("*!*@b.example", None, None),
                ]),
                listed(vec![]),
            ]
        );
    }
}

#[test]
fn a_channel_list_is_one_event_when_it_ends() {
    let mut client = registered(EVERYTHING);
    client.send(
        Command::ListChannels {
            filters: vec![">5".into(), "*obby*".into()],
        },
        NOW,
    );
    assert_eq!(
        written(&mut client),
        ["LIST >5,*obby*"],
        "a label would hold the whole list in one batch"
    );
    let filters = vec![];
    assert_eq!(
        wire(&mut client, Command::ListChannels { filters }),
        ["LIST"]
    );

    let events = hear(
        &mut client,
        &[
            ":s 322 me #stale 1 :from a list that never ended",
            ":s 321 me Channel :Users  Name",
            ":s 322 me #obby 12 :[+nt] all about obby",
            ":s 322 me #obby-dev 7 :",
            ":s 323 me :End of /LIST",
        ],
    );
    let channel = |name: &str, users, topic: Option<&str>| ListedChannel {
        name: name.into(),
        users,
        topic: topic.map(Into::into),
    };
    assert_eq!(
        events,
        [Event::ChannelsListed {
            channels: vec![
                channel("#obby", 12, Some("[+nt] all about obby")),
                channel("#obby-dev", 7, None),
            ]
        }]
    );
}

#[test]
fn a_list_cut_off_by_a_dead_link_leaves_nothing_behind() {
    let mut client = registered("");
    hear(&mut client, &[":s 367 me #obby *!*@a.example"]);
    client.handle_disconnected();
    super::register(&mut client, "");
    let events = hear(&mut client, &[":s 368 me #obby :End of list"]);
    assert!(matches!(&events[..], [Event::MasksListed { masks, .. }] if masks.is_empty()));
}

#[test]
fn every_change_to_our_invite_links_brings_the_whole_list() {
    let mut client = registered(EVERYTHING);
    let events = hear(
        &mut client,
        &[
            ":s INVITELINK abc #obby :https://obby.example/i/abc",
            ":s NOTE INVITELINK CREATED abc #obby :Invitation link: https://obby.example/i/abc",
        ],
    );
    assert_eq!(events, []);
    assert!(written(&mut client)[0].ends_with("INVITELINK LIST"));

    let events = hear(
        &mut client,
        &[
            ":s INVITELINK ENTRY abc #obby 2026-09-06T10:00:00.000Z 4 https://obby.example/i/abc :team",
            ":s INVITELINK ENTRY def * 2026-09-06T10:00:00.000Z 0 https://obby.example/i/def",
            ":s NOTE INVITELINK LIST_END * :End of invitation list.",
        ],
    );
    let link = |id: &str, channel: Option<&str>, redeemed, description: Option<&str>| Invitation {
        share_id: id.into(),
        channel: channel.map(Into::into),
        url: format!("https://obby.example/i/{id}"),
        created_ms: Some(1_788_688_800_000),
        redeemed,
        description: description.map(Into::into),
    };
    assert_eq!(
        events,
        [Event::InviteLinks {
            links: vec![
                link("abc", Some("#obby"), 4, Some("team")),
                link("def", None, 0, None),
            ]
        }]
    );

    hear(&mut client, &[":s NOTE INVITELINK DELETED abc :Deleted."]);
    assert!(written(&mut client)[0].ends_with("INVITELINK LIST"));
}

#[test]
fn the_server_names_the_modes_a_channel_can_have() {
    let mut client = registered(EVERYTHING);
    let events = hear(
        &mut client,
        &[
            ":s 964 me * 1:ban=b 2:key=k 3:limit=l",
            ":s 964 me :4:obsidianirc/nocolor 5:op=o 9:later=z nonsense",
        ],
    );
    let mode = |name: &str, kind, letter| NamedMode {
        name: name.into(),
        kind,
        letter,
    };
    assert_eq!(
        events,
        [Event::NamedModesOffered {
            modes: vec![
                mode("ban", NamedModeKind::List, Some('b')),
                mode("key", NamedModeKind::Parameter, Some('k')),
                mode("limit", NamedModeKind::ParameterWhenSet, Some('l')),
                mode("obsidianirc/nocolor", NamedModeKind::Flag, None),
                mode("op", NamedModeKind::Membership, Some('o')),
            ]
        }]
    );
}

/// The modes a server without `draft/named-modes` has, as `kind name letter`.
fn named_from_letters(tokens: &str) -> Vec<String> {
    let mut client = registered("");
    let line = format!(":s 005 me {tokens} :are supported");
    let events = hear(&mut client, &[&line]);
    let modes = client.state().offered_modes;
    let offered = Event::NamedModesOffered {
        modes: modes.clone(),
    };
    assert_eq!(events.last(), Some(&offered));
    let shown = |mode: NamedMode| {
        let letter = mode.letter.map_or(String::new(), String::from);
        format!("{:?} {} {letter}", mode.kind, mode.name)
    };
    modes.into_iter().map(shown).collect()
}

#[test]
fn a_mode_with_one_meaning_everywhere_has_its_name_without_the_extension() {
    let named = named_from_letters("PREFIX=(Yqaohv)!~&@%+ CHANMODES=beIg,k,lH,imnpstRz");
    assert_eq!(
        named,
        [
            "Membership Y Y",
            "Membership owner q",
            "Membership admin a",
            "Membership op o",
            "Membership halfop h",
            "Membership voice v",
            "List ban b",
            "List banex e",
            "List invex I",
            "List g g",
            "Parameter key k",
            "ParameterWhenSet limit l",
            "ParameterWhenSet H H",
            "Flag inviteonly i",
            "Flag moderated m",
            "Flag noextmsg n",
            "Flag private p",
            "Flag secret s",
            "Flag topiclock t",
            "Flag R R",
            "Flag z z",
        ]
    );
}

#[test]
fn what_a_letter_means_comes_from_the_tokens_of_the_server() {
    for (tokens, mode) in [
        ("PREFIX=(qo)~@ CHANMODES=b,k,l,n", "Membership owner q"),
        ("PREFIX=(ov)@+ CHANMODES=bq,k,l,n", "List mute q"),
        ("PREFIX=(ov)@+ CHANMODES=bqa,k,l,n", "List q q"),
        ("PREFIX=(ov)@+ CHANMODES=b,k,l,nq", "Flag q q"),
        ("PREFIX=(ov)@+ CHANMODES=b,k,l,na", "Flag a a"),
        ("CHANMODES=bdJ,k,l,n EXCEPTS=d INVEX=J", "List banex d"),
        ("CHANMODES=bdJ,k,l,n EXCEPTS=d INVEX=J", "List invex J"),
        ("CHANMODES=bde,k,l,n EXCEPTS=d", "List e e"),
        ("CHANMODES=be,k,l,n EXCEPTS", "List banex e"),
        ("CHANMODES=b,,k,ln", "ParameterWhenSet k k"),
        ("PREFIX=(ov)@+ CHANMODES=bbo,k,l,n", "Membership op o"),
    ] {
        let named = named_from_letters(tokens);
        assert!(
            named.iter().any(|named| named == mode),
            "{tokens}: {named:?}"
        );
        let letters: BTreeSet<_> = named.iter().map(|named| named.chars().last()).collect();
        assert_eq!(letters.len(), named.len(), "{tokens}: {named:?}");
    }
}

#[test]
fn we_name_the_modes_again_only_when_the_server_changes_them() {
    let is_offer = |event: &Event| matches!(event, Event::NamedModesOffered { .. });
    let mut client = registered("");
    let mut offers = |line: &str| {
        let events = hear(&mut client, &[line]);
        events.into_iter().filter(is_offer).count()
    };
    assert_eq!(
        offers(":s 005 me PREFIX=(ov)@+ CHANMODES=b,k,l,n :are supported"),
        1
    );
    assert_eq!(
        offers(":s 005 me NETWORK=Obby CHANMODES=b,k,l,n :are supported"),
        0
    );
    assert_eq!(offers(":s 005 me CHANMODES=b,k,l,nt :are supported"), 1);

    let mut client = registered("draft/named-modes");
    let line = ":s 005 me CHANMODES=b,k,l,n :are supported";
    assert!(!hear(&mut client, &[line]).iter().any(is_offer));
    assert_eq!(client.state().offered_modes, []);
}

#[test]
fn a_mode_we_named_is_set_by_its_letter() {
    let mut client = registered("");
    let line = ":s 005 me PREFIX=(ov)@+ CHANMODES=bq,k,l,nR :are supported";
    hear(&mut client, &[line]);
    for (command, line) in [
        (set_named_mode("limit", true, Some("5")), "MODE #obby +l 5"),
        (
            set_named_mode("op", false, Some("bob")),
            "MODE #obby -o bob",
        ),
        (
            set_named_mode("mute", true, Some("a!*@*")),
            "MODE #obby +q a!*@*",
        ),
        (set_named_mode("R", true, None), "MODE #obby +R"),
    ] {
        assert_eq!(wire(&mut client, command), [line]);
    }
}

#[test]
fn a_mode_with_a_letter_is_one_mode_under_either_name() {
    let mut client = registered(EVERYTHING);
    let change = "@msgid=m1 :op!u@h PROP #obby +op=bob +limit=20 -topiclock +ban=*!*@a.example \
                  +vendor/quiet";
    hear(
        &mut client,
        &[
            ":s 005 me PREFIX=(ov)@+ CHANMODES=beI,k,l,imnpst :are supported",
            ":s 964 me :1:ban=b 3:limit=l 4:topiclock=t 5:op=o 4:vendor/quiet",
            ":me!u@h JOIN #obby",
            ":bob!u@h JOIN #obby",
            ":s 324 me #obby +t",
            ":s 961 me #obby :topiclock",
            change,
        ],
    );
    let held = client.targets().remove(0);
    assert_eq!(held.modes, [('l', Some("20".to_string()))].into());
    assert_eq!(
        held.named_modes,
        [("vendor/quiet".to_string(), None)].into()
    );
    let bob = client.members("#obby").remove(0);
    assert_eq!(
        (bob.person.nick.as_str(), bob.prefixes.as_str()),
        ("bob", "@")
    );
    let rows = client.messages("#obby", None, 2);
    let texts: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(texts, ["+ol-t+b bob 20 *!*@a.example", "+vendor/quiet"]);

    written(&mut client);
    let commands = [
        (set_named_mode("limit", true, Some("5")), "MODE #obby +l 5"),
        (
            set_named_mode("vendor/quiet", false, None),
            "PROP #obby -vendor/quiet",
        ),
    ];
    for (command, line) in commands {
        assert_eq!(wire(&mut client, command), [line]);
    }
}

#[test]
fn a_server_without_extensions_still_runs_a_channel() {
    let mut client = registered("");
    let refused = |command: &str, capability: &str| Event::CommandRefused {
        command: command.into(),
        reason: Refusal::NotOffered {
            capability: capability.into(),
        },
    };
    let metadata = "draft/metadata-2";
    let commands = [
        (
            set_named_mode("limit", true, Some("20")),
            refused("set_named_mode", "draft/named-modes"),
        ),
        (
            Command::SetRealname {
                realname: "Bob".into(),
            },
            refused("set_realname", "setname"),
        ),
        (
            Command::FetchMetadata {
                targets: vec!["bob".into()],
            },
            refused("fetch_metadata", metadata),
        ),
        (
            Command::SetMetadata {
                target: Some("#obby".into()),
                key: "avatar".into(),
                value: None,
            },
            refused("set_metadata", metadata),
        ),
        (
            Command::ListInviteLinks,
            refused("list_invite_links", "obby.world/invitation"),
        ),
    ];
    for (command, refusal) in commands {
        assert_eq!(wire(&mut client, command), [] as [&str; 0]);
        assert_eq!(hear(&mut client, &[]), [refusal]);
    }

    hear(
        &mut client,
        &[
            ":me!u@h JOIN #obby",
            ":s 353 me = #obby :@me bob amy",
            ":s 366 me #obby :End",
        ],
    );
    written(&mut client);
    assert_eq!(
        wire(&mut client, set_mode("+l", &["20"])),
        ["MODE #obby +l 20"]
    );
    let kick = Command::Kick {
        id: None,
        channel: "#obby".into(),
        nick: "bob".into(),
        reason: None,
    };
    assert_eq!(wire(&mut client, kick), ["KICK #obby bob"]);
    let away = Command::SetAway {
        message: Some("lunch".into()),
    };
    assert_eq!(wire(&mut client, away), ["AWAY lunch"]);
    let events = hear(
        &mut client,
        &[
            ":me!u@h MODE #obby +l 20",
            ":me!u@h KICK #obby bob :me",
            ":s 306 me :You have been marked as being away",
            ":s 311 me amy ident host.example * :Amy",
            ":s 317 me amy 42 1788688770 :seconds idle, signon time",
            ":s 318 me amy :End of WHOIS",
        ],
    );
    let whois = events.iter().find_map(|event| match event {
        Event::ModelChanged {
            change: ModelChange::WhoisReceived { whois, .. },
        } => whois.as_ref().map(|whois| whois.sessions.len()),
        _ => None,
    });
    assert_eq!(whois, Some(1));
    let held = client.targets().remove(0);
    assert_eq!(held.modes, [('l', Some("20".to_string()))].into());
    assert_eq!(client.members("#obby").len(), 2);
    assert_eq!(client.state().me.away.as_deref(), Some("lunch"));
    let rows = client.messages("#obby", None, 10);
    assert_eq!(rows.len(), 2, "one for the mode and one for the kick");
}

#[test]
fn an_invitation_says_who_invited_whom() {
    let mut client = registered("invite-notify");
    let events = hear(
        &mut client,
        &[
            ":amy!u@h INVITE me #obby",
            ":amy!u@h INVITE bob #obby",
            ":s 341 me bob #obby",
            ":me!u@h INVITE bob #obby",
        ],
    );
    let invited = |nick: &str, by: &str| Event::Invited {
        channel: "#obby".into(),
        nick: nick.into(),
        by: by.into(),
        username: (by == "amy").then(|| "u".into()),
        host: (by == "amy").then(|| "h".into()),
    };
    assert_eq!(
        events,
        [
            invited("me", "amy"),
            invited("bob", "amy"),
            invited("bob", "me")
        ]
    );
}

#[test]
fn profiles_are_asked_for_once_each_and_as_fast_as_the_server_takes_them() {
    let mut client = registered(EVERYTHING);
    let targets: Vec<String> = (0..30).map(|n| format!("nick{n}")).collect();
    let fetch = || Command::FetchMetadata {
        targets: targets.clone(),
    };
    client.send(fetch(), NOW);
    let first = written(&mut client);
    assert_eq!(
        first.first().map(String::as_str),
        Some("METADATA nick0 LIST")
    );
    assert!(first.len() < 15, "{} at once", first.len());

    client.send(
        Command::FetchMetadata {
            targets: targets.get(20..).unwrap_or_default().to_vec(),
        },
        NOW,
    );
    let mut rest = Vec::new();
    for second in 1..120 {
        client.tick(Now {
            monotonic_ms: second * 1_000,
            unix_ms: 0,
        });
        rest.extend(written(&mut client));
    }
    rest.retain(|line| line.starts_with("METADATA"));
    assert_eq!(first.len() + rest.len(), targets.len());
}

#[test]
fn a_channel_has_a_profile_too() {
    let mut client = registered(EVERYTHING);
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    let events = hear(
        &mut client,
        &[":s 761 me #obby avatar * :https://obby.example/a.png"],
    );
    assert!(matches!(
        &events[..],
        [Event::ModelChanged { change: ModelChange::MetadataChanged { target, .. } }] if target == "#obby"
    ));
}

#[test]
fn a_server_says_which_kinds_of_bans_it_has() {
    let bans = |tokens: &str| {
        let mut client = registered("");
        hear(&mut client, &[&format!(":s 005 me {tokens} :are ok")]);
        let ExtendedBans {
            timed,
            mute,
            account,
        } = client.state().extended_bans;
        [timed, mute, account].map(Option::unwrap_or_default)
    };
    // `ObbyIRCd` and `UnrealIRCd` 6
    let words = bans("EXTBAN=~,acfijmnpqrtACFGOST ACCOUNTEXTBAN=account,a");
    assert_eq!(words, ["~time:", "~quiet:", "~account:"]);
    assert_eq!(bans("EXTBAN=,m"), ["", "m:", ""], "Ergo");
    // Solanum says how it writes an account, and nothing we know about the rest
    let solanum = bans("EXTBAN=$,agjmorstuxz ACCOUNTEXTBAN=a");
    assert_eq!(solanum, ["", "", "$a:"]);
    // `UnrealIRCd` 5 has these letters, and `m` is no mute there
    assert_eq!(bans("EXTBAN=~,GSacfjmnpqrt"), ["", "", ""]);
    assert_eq!(bans("NETWORK=x"), ["", "", ""]);
}

#[test]
fn our_own_modes_are_one_state_however_the_server_says_them() {
    let changed = |events: &[Event]| -> Vec<String> {
        let changes = events.iter().filter_map(|event| match event {
            Event::ModelChanged {
                change: ModelChange::OurModesChanged { modes },
            } => Some(modes.clone()),
            _ => None,
        });
        changes.collect()
    };
    let mut client = registered(EVERYTHING);
    let lines = [
        ":s 965 me * :4:invisible=i 4:bot=B",
        ":s 965 me :4:oper=o 4:vendor/unlettered",
        ":me!u@h PROP me +invisible +bot +vendor/unlettered",
        ":me!u@h MODE me :+i",
        ":me!u@h PROP me -bot",
        ":s 221 me +wi",
        ":s 221 me +wi",
        ":me!u@h MODE me :-w+o",
    ];
    let events = hear(&mut client, &lines);
    assert_eq!(changed(&events), ["iB", "i", "wi", "io"]);
    assert_eq!(client.state().me.modes, "io");
}

#[test]
fn asking_for_the_channels_ends_with_a_list_or_with_the_reason_there_is_none() {
    let at = |seconds: u64| Now {
        monotonic_ms: NOW.monotonic_ms + seconds * 1_000,
        ..NOW
    };
    let ask = || Command::ListChannels { filters: vec![] };
    let refused = |code: &str, text: &str| {
        let (code, text) = (code.into(), text.into());
        [Event::ChannelListFailed {
            reason: SendFailure::Refused { code, text },
        }]
    };
    let mut client = registered("");
    for (line, code, text) in [
        (":s 263 me LIST :Slow down", "263", "Slow down"),
        (":s 421 me LIST :Wait a minute", "421", "Wait a minute"),
        (":s FAIL LIST NOT_NOW :No", "NOT_NOW", "No"),
    ] {
        client.send(ask(), NOW);
        assert_eq!(hear(&mut client, &[line]), refused(code, text));
    }

    // a long list takes its time, and one that stops ends
    client.send(ask(), NOW);
    client.tick(at(20));
    client.handle_bytes(b":s 322 me #obby 3 :\r\n", at(20));
    client.tick(at(40));
    assert!(client.poll_event().is_none());
    client.tick(at(50));
    let reason = SendFailure::Unanswered;
    assert_eq!(
        client.poll_event(),
        Some(Event::ChannelListFailed { reason })
    );

    client.send(ask(), at(50));
    client.handle_disconnected();
    let events: Vec<_> = core::iter::from_fn(|| client.poll_event()).collect();
    let reason = SendFailure::Disconnected;
    assert!(events.contains(&Event::ChannelListFailed { reason }));

    client.send(ask(), at(50));
    assert_eq!(
        client.poll_event(),
        Some(Event::CommandRefused {
            command: "list_channels".into(),
            reason: Refusal::Disconnected,
        })
    );
}

#[test]
fn the_message_of_the_day_comes_whole_and_once() {
    let mut client = registered("");
    let lines = [
        ":s 375 me :- irc.example Message of the Day - ",
        ":s 372 me :- Hello",
        ":s 372 me :- ",
        ":s 372 me :-   indented - and dashed",
        ":s 372 me :---- a rule",
        ":s 372 me :-",
        ":s 376 me :End of /MOTD command.",
    ];
    let whole = Event::MessageOfTheDay {
        text: Some("Hello\n\n  indented - and dashed\n---- a rule\n".into()),
    };
    let twice = [hear(&mut client, &lines), hear(&mut client, &lines)];
    assert_eq!(twice.concat(), [whole.clone(), whole]);
    assert_eq!(
        hear(&mut client, &[":s 422 me :MOTD File is missing"]),
        [Event::MessageOfTheDay { text: None }]
    );
}

fn kick(id: u64) -> Command {
    Command::Kick {
        id: Some(id),
        channel: "#obby".into(),
        nick: "bob".into(),
        reason: None,
    }
}

/// How the commands with an id ended.
fn endings(events: &[Event]) -> Vec<(u64, Option<SendFailure>)> {
    let ending = |event: &Event| match event {
        Event::SendConfirmed { id } => Some((*id, None)),
        Event::SendFailed { id, reason } => Some((*id, Some(reason.clone()))),
        _ => None,
    };
    events.iter().filter_map(ending).collect()
}

fn no(code: &str, text: &str) -> SendFailure {
    SendFailure::Refused {
        code: code.into(),
        text: text.into(),
    }
}

#[test]
fn a_command_with_an_id_ends_once_the_way_the_server_says() {
    let mut client = registered("labeled-response batch message-tags echo-message");
    hear(&mut client, &[":me!u@h JOIN #obby", ":bob!u@h JOIN #obby"]);
    assert!(client.state().confirms_commands);
    let commands = [
        kick(1),
        Command::SetMode {
            id: Some(2),
            target: "#obby".into(),
            modes: "+oz-l".into(),
            args: vec!["amy".into()],
        },
        Command::Invite {
            id: Some(3),
            nick: "bob".into(),
            channel: "#obby".into(),
        },
        Command::SetTopic {
            id: Some(4),
            channel: "#obby".into(),
            topic: Some("tea".into()),
        },
        kick(5),
    ];
    written(&mut client);
    for command in commands {
        client.send(command, NOW);
    }
    let labels: Vec<String> = written(&mut client)
        .iter()
        .filter_map(|line| Some(line.strip_prefix("@label=")?.split_once(' ')?.0.to_string()))
        .collect();
    let [kicked, moded, invited, titled, again] = &labels[..] else {
        panic!("{labels:?}");
    };

    // somebody else's trouble in the same channel, and a refusal of a raw line
    assert_eq!(
        endings(&hear(
            &mut client,
            &[
                ":s 482 me #obby :Not an operator",
                ":s FAIL KICK NO #obby :No",
                ":op!u@h MODE #obby +l 5",
            ],
        )),
        []
    );
    let events = hear(
        &mut client,
        &[
            &format!("@label={kicked} :s 482 me #obby :Not an operator"),
            &format!("@label={moded} :s BATCH +b labeled-response"),
            "@batch=b :s 401 me amy :No such nick",
            "@batch=b :s 472 me z :is unknown",
            "@batch=b :me!u@h MODE #obby -l",
            ":s BATCH -b",
            &format!("@label={invited} :s 341 me bob #obby"),
            &format!("@label={titled} :s ACK"),
            &format!("@label={again} :me!u@h KICK #obby bob"),
        ],
    );
    assert_eq!(
        endings(&events),
        [
            (1, Some(no("482", "Not an operator"))),
            (2, Some(no("401", "No such nick"))),
            (3, None),
            (4, None),
            (5, None),
        ]
    );
    let is_second_refusal =
        |event: &Event| matches!(event, Event::RawLine { message } if message.is("472"));
    assert!(events.iter().any(is_second_refusal), "{events:?}");
    let has_changed = |event: &Event| {
        matches!(event, Event::ModelChanged {
            change: ModelChange::ChannelModesChanged { channel, .. }
        } if channel == "#obby")
    };
    assert!(events.iter().any(has_changed), "{events:?}");
    assert_eq!(client.members("#obby").len(), 1);
}

#[test]
fn a_command_with_an_id_ends_when_the_connection_does() {
    for caps in ["labeled-response batch", ""] {
        let mut client = registered(caps);
        for id in 0..40 {
            client.send(kick(id), NOW);
        }
        let lines = written(&mut client);
        let sent = lines.iter().filter(|line| line.contains("KICK")).count();
        assert!((1..40).contains(&sent));
        client.handle_disconnected();
        let ended = endings(&hear(&mut client, &[]));
        let expected = (0..40).map(|id| {
            let is_sent = usize::try_from(id).is_ok_and(|id| id < sent);
            let reason = if is_sent {
                SendFailure::Unanswered
            } else {
                SendFailure::Disconnected
            };
            (id, Some(reason))
        });
        assert_eq!(ended, expected.collect::<Vec<_>>());
    }
}

fn mode(id: u64, modes: &str, args: &[&str]) -> Command {
    Command::SetMode {
        id: Some(id),
        target: "#obby".into(),
        modes: modes.into(),
        args: args.iter().map(ToString::to_string).collect(),
    }
}

fn topic(id: u64, text: &str) -> Command {
    Command::SetTopic {
        id: Some(id),
        channel: "#obby".into(),
        topic: Some(text.into()),
    }
}

fn kick_for(id: u64, reason: &str) -> Command {
    Command::Kick {
        id: Some(id),
        channel: "#obby".into(),
        nick: "bob".into(),
        reason: Some(reason.into()),
    }
}

fn invite(id: u64) -> Command {
    Command::Invite {
        id: Some(id),
        nick: "bob".into(),
        channel: "#obby".into(),
    }
}

/// What answers the `PING` behind the first command, the second and so on.
fn pong(serial: usize) -> String {
    format!(":s PONG s :obby-sent-{serial}-1")
}

#[test]
fn without_labels_a_command_ends_once_the_server_answers_what_we_sent_behind_it() {
    let mut client = registered("");
    for command in [
        kick(1),
        mode(2, "+oz-l", &["amy"]),
        topic(3, "tea"),
        kick(4),
    ] {
        client.send(command, NOW);
    }
    assert_eq!(
        written(&mut client),
        [
            "KICK #obby bob",
            "PING obby-sent-0-1",
            "MODE #obby +oz-l amy",
            "PING obby-sent-1-1",
            "TOPIC #obby tea",
            "PING obby-sent-2-1",
            "KICK #obby bob",
            "PING obby-sent-3-1",
        ]
    );
    assert_eq!(endings(&hear(&mut client, &[&pong(0)])), [(1, None)]);
    let events = hear(
        &mut client,
        &[
            ":s 401 me amy :No such nick",
            ":s 472 me z :is unknown",
            &pong(1),
            &pong(2),
            ":s 441 me BOB #obby :They are not there",
            &pong(3),
        ],
    );
    assert_eq!(
        endings(&events),
        [
            (2, Some(no("401", "No such nick"))),
            (3, None),
            (4, Some(no("441", "They are not there"))),
        ]
    );
    let is_second_refusal =
        |event: &Event| matches!(event, Event::RawLine { message } if message.is("472"));
    assert!(events.iter().any(is_second_refusal), "{events:?}");
}

#[test]
fn without_labels_a_refusal_is_of_the_command_whose_command_channel_or_person_it_names() {
    for (command, line, is_refused) in [
        (kick(1), "461 me KICK :Not enough parameters", true),
        (kick(1), "421 me KICK :Unknown command", true),
        (kick(1), "263 me KICK :Try again", true),
        (kick(1), "972 me KICK :They are an operator", true),
        (kick(1), "482 me #Obby :Not an operator", true),
        (kick(1), "403 me #obby :No such channel", true),
        (kick(1), "FAIL KICK NO #obby bob :No", true),
        (invite(1), "443 me bob #obby :is there", true),
        (invite(1), "401 me bob :No such nick", true),
        (mode(1, "+k", &["x"]), "696 me #obby k * :No", true),
        (mode(1, "+b", &["x!*@*"]), "478 me #obby b :Full", true),
        (mode(1, "+z", &[]), "974 me z :No", true),
        (topic(1, "bob"), "482 me #obby :Not an operator", true),
        (
            kick_for(1, "amy"),
            "441 me bob #obby :They are not there",
            true,
        ),
        (topic(1, "bob"), "401 me bob :No such nick", false),
        (kick_for(1, "amy"), "401 me amy :No such nick", false),
        (kick(1), "404 me #obby :Cannot send", false),
        (kick(1), "473 me #obby :Cannot join", false),
        (kick(1), "471 me #obby :Cannot join", false),
        (kick(1), "482 me #other :Not an operator", false),
        (kick(1), "441 me amy #obby :They are not there", false),
        (kick(1), "441 me bob #other :They are not there", false),
        (kick(1), "461 me TOPIC :Not enough parameters", false),
        (kick(1), "472 me z :is unknown", false),
        (kick(1), "FAIL TOPIC NO #obby :No", false),
        (kick(1), "FAIL KICK NO #other :No", false),
        (kick(1), "FAIL JOIN NO #obby :No", false),
        (kick(1), "464 me :Password incorrect", false),
        (kick(1), "412 me :No text to send", false),
    ] {
        let mut client = registered("");
        client.send(command, NOW);
        let line = format!(":s {line}");
        let ended = endings(&hear(&mut client, &[&line, &pong(0)]));
        let [(1, reason)] = &ended[..] else {
            panic!("{line}: {ended:?}");
        };
        assert_eq!(reason.is_some(), is_refused, "{line}");
    }
}

#[test]
fn without_labels_a_name_we_cannot_take_is_no_refusal_of_what_we_do_with_its_owner() {
    for code in ["432", "433", "436", "437"] {
        let mut client = registered("");
        client.send(kick(1), NOW);
        client.send(Command::SetNick { nick: "bob".into() }, NOW);
        let events = hear(&mut client, &[&format!(":s {code} me bob :No"), &pong(0)]);
        assert_eq!(endings(&events), [(1, None)], "{code}");
        let is_told =
            |event: &Event| matches!(event, Event::RawLine { message } if message.is(code));
        assert!(events.iter().any(is_told), "{events:?}");
    }
}

#[test]
fn without_labels_nobody_by_a_name_ends_what_asks_about_them_and_what_we_do_with_them() {
    let mut client = registered("");
    client.send(Command::Whois { nick: "bob".into() }, NOW);
    client.send(invite(1), NOW);
    let events = hear(&mut client, &[":s 401 me bob :No such nick"]);
    assert_eq!(endings(&events), [(1, Some(no("401", "No such nick")))]);
    let change = ModelChange::WhoisReceived {
        nick: "bob".into(),
        whois: None,
    };
    assert!(events.contains(&Event::ModelChanged { change }));
}

#[test]
fn without_labels_a_command_the_server_never_answers_ends_as_unanswered() {
    let mut client = registered("");
    client.send(kick(1), NOW);
    wait(&mut client, 1..70);
    let ended = endings(&hear(&mut client, &[]));
    assert_eq!(ended, [(1, Some(SendFailure::Unanswered))]);
}

#[test]
fn every_no_of_a_server_fails_the_command_it_answers() {
    let mut client = registered("labeled-response batch");
    for (code, is_no) in [
        ("263", true),
        ("482", true),
        ("696", true),
        ("742", true),
        ("972", true),
        ("974", true),
        // the mask is on the list, or gone from it, as the user wants
        ("697", false),
        ("698", false),
    ] {
        client.send(kick(1), NOW);
        let line = written(&mut client).remove(0);
        let label = line.split(' ').next().unwrap_or_default();
        let answer = format!("{label} :s {code} me #obby :No");
        let expected = is_no.then(|| no(code, "No"));
        assert_eq!(
            endings(&hear(&mut client, &[&answer])),
            [(1, expected)],
            "{code}"
        );
    }
}

#[test]
fn a_command_with_an_id_that_never_leaves_ends_with_its_id() {
    let invalid = |argument: &str| SendFailure::Invalid {
        argument: argument.into(),
    };
    let missing = |capability: &str| SendFailure::MissingCapability {
        capability: capability.into(),
    };
    let named = Command::SetNamedMode {
        id: Some(1),
        channel: "#obby".into(),
        name: "limit".into(),
        set: true,
        value: None,
    };
    let nobody = Command::Invite {
        id: Some(1),
        nick: "a b".into(),
        channel: "#obby".into(),
    };
    let labels = "labeled-response batch";
    for (caps, command, reason) in [
        (labels, named, missing("draft/named-modes")),
        (labels, nobody, invalid("nick")),
        (labels, kick_for(1, "a\nb"), invalid("reason")),
        (labels, topic(1, "a\0b"), invalid("topic")),
        (labels, kick_for(1, &"x".repeat(600)), SendFailure::TooLong),
        (labels, topic(1, &"x".repeat(600)), SendFailure::TooLong),
    ] {
        let mut client = registered(caps);
        client.send(command.clone(), NOW);
        let failed = Event::SendFailed { id: 1, reason };
        assert_eq!(hear(&mut client, &[]), [failed], "{command:?}");
        assert_eq!(written(&mut client), [] as [&str; 0]);
    }
    let mut client = registered(labels);
    client.handle_disconnected();
    hear(&mut client, &[]);
    client.send(kick(1), NOW);
    let ended = endings(&hear(&mut client, &[]));
    assert_eq!(ended, [(1, Some(SendFailure::Disconnected))]);
}

fn after(seconds: u64) -> Now {
    Now {
        monotonic_ms: seconds * 1_000,
        unix_ms: 0,
    }
}

/// Let time pass, second by second, and collect what goes out.
fn wait(client: &mut Client, seconds: core::ops::Range<u64>) -> Vec<String> {
    let mut lines = Vec::new();
    for second in seconds {
        client.tick(after(second));
        lines.extend(written(client));
    }
    lines
}

fn join_many(client: &mut Client, count: usize) {
    for at in 0..count {
        let channel = format!("#many{at}");
        client.send(Command::Join { channel, key: None }, NOW);
    }
}

#[test]
fn a_channel_list_has_its_time_from_when_we_ask_the_server() {
    let mut client = registered("");
    join_many(&mut client, 60);
    client.send(Command::ListChannels { filters: vec![] }, NOW);
    let mut second = 0;
    while !written(&mut client).contains(&"LIST".to_string()) {
        second += 1;
        client.tick(after(second));
    }
    assert!(second > 30, "it waited {second} s");
    let failures = |client: &mut Client| {
        let events = core::iter::from_fn(|| client.poll_event());
        let failed = |event: &Event| matches!(event, Event::ChannelListFailed { .. });
        events.filter(failed).count()
    };
    client.tick(after(second + 29));
    assert_eq!(failures(&mut client), 0);
    client.tick(after(second + 31));
    assert_eq!(failures(&mut client), 1);
}

#[test]
fn a_server_cannot_fill_the_queue_of_the_user() {
    let mut config = Config::new("me");
    config.alt_nicks = vec!["other".into()];
    let mut client = Client::new(config);
    client.handle_connected(true, NOW);
    let caps = "obby.world/invitation soju.im/bouncer-networks batch";
    let greeting = [
        &format!(":s CAP * LS :{caps}"),
        &format!(":s CAP * ACK :{caps}"),
        ":s 433 * me :Taken",
        ":s 001 other :Welcome",
    ];
    hear(&mut client, &greeting);
    written(&mut client);
    for line in [
        ":s NOTE INVITELINK CREATED abc #obby :Made",
        ":s BOUNCER ADDNETWORK 5",
        ":me!u@h QUIT :bye",
    ] {
        hear(&mut client, &[line; 500]);
    }
    let channel = "#wanted".to_string();
    client.send(Command::Join { channel, key: None }, NOW);
    let lines = wait(&mut client, 1..60);
    assert!(lines.contains(&"JOIN #wanted".to_string()), "{lines:?}");
}

#[test]
fn a_host_without_a_timer_still_sends_everything_while_the_server_talks() {
    let mut client = registered("");
    join_many(&mut client, 30);
    let mut sent = written(&mut client).len();
    for second in 1..60 {
        client.handle_bytes(b":s NOTICE me :hello\r\n", after(second));
        sent += written(&mut client).len();
    }
    assert_eq!(sent, 30);
}

#[test]
fn a_long_message_of_the_day_ends_where_we_stop_reading_it() {
    let mut client = registered("");
    let line = ":s 372 me :- text";
    hear(&mut client, &vec![line; 5_000]);
    let events = hear(&mut client, &[":s 376 me :End"]);
    let [Event::MessageOfTheDay { text: Some(text) }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(text.lines().count(), 1_000);
}
