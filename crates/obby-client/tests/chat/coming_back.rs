//! Joining many channels again and asking for what we missed in them, in few lines.

use obby_client::{
    ChatMessage, Client, Command, Config, Event, HistoryRange, MessageKey, MessageKind,
    ModelChange, Now, Parted, SavedTarget,
};
use obby_proto::parse_server_time;

use super::{hear, hear_at, written};

const NOW: Now = Now {
    monotonic_ms: 0,
    unix_ms: 1_767_279_600_000,
};
const CAPS: &str = "batch server-time message-tags draft/chathistory";
const ENTERED: &str = ":s PONG s :obby-caught-up-0";

/// A client that heard something at 12:00 in each of these channels, and from Carl after that, up to
/// the welcome.
fn back_in(channels: &[(&str, Option<&str>)], config: Config, caps: &str) -> Client {
    let mut client = Client::new(config);
    let said = |clock: &str| {
        let key = MessageKey {
            time_ms: at(clock),
            seq: 1,
        };
        vec![ChatMessage::new(key, "bob", MessageKind::Privmsg)]
    };
    let saved = channels.iter().map(|(name, key_of_it)| SavedTarget {
        name: (*name).to_string(),
        is_channel: true,
        key: key_of_it.map(Into::into),
        messages: said("12:00"),
        ..SavedTarget::default()
    });
    let carl = SavedTarget {
        name: "carl".into(),
        messages: said("12:30"),
        ..SavedTarget::default()
    };
    client.restore(saved.chain([carl]).collect(), None);
    client.handle_connected(true, NOW);
    let ls = format!(":s CAP * LS :{caps}");
    let ack = format!(":s CAP * ACK :{caps}");
    hear(&mut client, &[&ls, &ack]);
    written(&mut client);
    hear_at(&mut client, NOW, &[":s 001 me :Welcome"]);
    client
}

/// The same in `#a`, `#b`, `#c` and `#d`, which the server let us in, with nothing left to read.
fn in_four() -> Client {
    let channels = ["#a", "#b", "#c", "#d"].map(|name| (name, None));
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let joined = channels.map(|(name, _)| format!(":me!u@h JOIN {name}"));
    let mut lines = vec![":s 005 me TARGMAX=JOIN: CHATHISTORY=5 :are ok", ENTERED];
    lines.extend(joined.iter().map(String::as_str));
    hear_at(&mut client, NOW, &lines);
    let lines = written(&mut client);
    assert!(lines.contains(&"JOIN #a,#b,#c,#d".to_string()), "{lines:?}");
    client
}

fn at(clock: &str) -> u64 {
    parse_server_time(&format!("2026-01-01T{clock}:00.000Z")).unwrap_or_default()
}

fn joins(client: &mut Client) -> Vec<String> {
    let mut lines = written(client);
    lines.retain(|line| line.starts_with("JOIN"));
    lines
}

/// Answer the list with these channels and when something last happened there.
fn list(client: &mut Client, tags: &str, named: &[(&str, &str)]) -> Vec<Event> {
    let mut lines = vec![format!("{tags}:s BATCH +t draft/chathistory-targets")];
    lines.extend(named.iter().map(|(name, clock)| {
        format!("@batch=t :s CHATHISTORY TARGETS {name} 2026-01-01T{clock}:00.000Z")
    }));
    lines.push(":s BATCH -t".into());
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    hear_at(client, NOW, &lines)
}

/// Every line for the history of a chat, once the server had time to take them all.
fn latest(client: &mut Client, from_ms: u64) -> Vec<String> {
    let mut lines = written(client);
    for second in 1..20 {
        client.tick(Now {
            monotonic_ms: from_ms + second * 1_000,
            ..NOW
        });
        lines.extend(written(client));
    }
    lines.retain(|line| line.contains("LATEST"));
    lines
}

/// The channels whose history we ask for.
fn asked(client: &mut Client) -> Vec<String> {
    asked_from(client, 0)
}

fn asked_from(client: &mut Client, from_ms: u64) -> Vec<String> {
    let lines = latest(client, from_ms);
    let names = lines.iter().filter_map(|line| line.split(' ').nth(2));
    names.map(ToString::to_string).collect()
}

fn refused(events: &[Event]) -> Vec<(&str, &str)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change:
                    ModelChange::ChannelParted {
                        channel,
                        why: Parted::Refused { code, .. },
                    },
            } => Some((channel.as_str(), code.as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn channels_share_a_line_as_far_as_the_server_says_it_takes_them() {
    let channels = [("#a", None), ("#b", Some("kb")), ("#c", None), ("#d", None)];
    for (says, lines) in [
        ("TARGMAX=JOIN:", vec!["JOIN #b,#a,#c,#d kb"]),
        ("TARGMAX=JOIN:3", vec!["JOIN #b,#a,#c kb", "JOIN #d"]),
        ("TARGMAX=PRIVMSG:4", vec!["JOIN #b,#a,#c,#d kb"]),
        ("NETWORK=x", vec!["JOIN #b,#a,#c,#d kb"]),
        (
            "TARGMAX=JOIN:0",
            vec!["JOIN #b kb", "JOIN #a", "JOIN #c", "JOIN #d"],
        ),
    ] {
        let mut client = back_in(&channels, Config::new("me"), CAPS);
        assert_eq!(written(&mut client), ["PING obby-caught-up-0"]);
        let says = format!(":s 005 me {says} :are ok");
        hear_at(&mut client, NOW, &[&says, ENTERED]);
        assert_eq!(joins(&mut client), lines);
    }
}

#[test]
fn a_line_of_channels_is_never_longer_than_a_server_reads() {
    let names: Vec<String> = (0..60).map(|number| format!("#{number:0>30}")).collect();
    let channels: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), Some("k")))
        .collect();
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    hear_at(
        &mut client,
        NOW,
        &[":s 005 me TARGMAX=JOIN: :are ok", ENTERED],
    );
    let mut lines = joins(&mut client);
    for second in 1..60 {
        let now = Now {
            monotonic_ms: second * 1_000,
            ..NOW
        };
        client.tick(now);
        lines.extend(joins(&mut client));
    }
    assert!(lines.iter().all(|line| line.len() <= 510), "{lines:?}");
    let count = |line: &String| {
        let parts: Vec<usize> = line
            .split(' ')
            .map(|part| part.split(',').count())
            .collect();
        assert_eq!(parts[1], parts[2], "one key for each channel in {line}");
        parts[1]
    };
    assert_eq!(lines.iter().map(count).sum::<usize>(), 60);
    assert!(lines.len() < 6, "{lines:?}");
}

#[test]
fn a_key_that_would_count_as_two_moves_no_other_key() {
    let channels = [("#a", Some("x,y")), ("#b", Some("kb"))];
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let says = ":s 005 me TARGMAX=JOIN: :are ok";
    hear_at(&mut client, NOW, &[says, ENTERED]);
    assert_eq!(joins(&mut client), ["JOIN #b,#a kb"]);
}

#[test]
fn a_channel_the_server_puts_us_in_is_not_joined_again() {
    let channels = [("#a", None), ("#b", None)];
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let live = "@time=2026-01-01T14:00:00.000Z;msgid=x :bob!u@h PRIVMSG #a :hi";
    let events = hear_at(&mut client, NOW, &[":me!u@h JOIN #a", live]);
    let gap = Event::HistoryGap {
        target: "#a".into(),
        after_ms: at("12:00"),
        before_ms: at("14:00"),
    };
    assert!(events.contains(&gap), "{events:?}");
    hear_at(&mut client, NOW, &[ENTERED]);
    assert_eq!(joins(&mut client), ["JOIN #b"]);
    hear_at(&mut client, NOW, &[":me!u@h JOIN #b"]);
    list(&mut client, "", &[("#a", "14:00"), ("#b", "12:00")]);
    assert_eq!(asked(&mut client), ["#a"], "what came live fills no hole");
}

#[test]
fn what_we_missed_comes_before_who_is_in_the_channels() {
    let names: Vec<String> = (0..12).map(|number| format!("#c{number}")).collect();
    let channels: Vec<_> = names.iter().map(|name| (name.as_str(), None)).collect();
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let joined = names.iter().map(|name| format!(":me!u@h JOIN {name}"));
    let joined: Vec<String> = joined.collect();
    let joined: Vec<&str> = joined.iter().map(String::as_str).collect();
    hear_at(&mut client, NOW, &joined);
    let is_who = |line: &String| line.starts_with("WHO ");
    assert!(!written(&mut client).iter().any(is_who));
    assert!(client.poll_timeout().is_some_and(|at| at > 1_000));
    hear_at(&mut client, NOW, &[ENTERED]);
    assert!(!written(&mut client).iter().any(is_who));
    list(&mut client, "", &[("#c3", "14:00"), ("#c7", "14:00")]);
    assert_eq!(written(&mut client).len(), 2, "both at once");
    let page = |name: &str| {
        [
            format!(":s BATCH +h chathistory {name}"),
            ":s BATCH -h".into(),
        ]
    };
    for line in ["#c3", "#c7"].iter().flat_map(|name| page(name)) {
        hear_at(&mut client, NOW, &[&line]);
    }
    list(&mut client, "", &[]);
    client.tick(Now {
        monotonic_ms: 20_000,
        ..NOW
    });
    assert!(written(&mut client).iter().any(is_who));
}

#[test]
fn what_the_host_does_in_a_channel_comes_behind_its_join() {
    let channels = [("#a", None), ("#b", None)];
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let command = Command::SendRawLine {
        line: "TOPIC #a tea".into(),
    };
    client.send(command, NOW);
    let lines = written(&mut client);
    let place = |of: &str| lines.iter().position(|line| line == of);
    assert!(place("JOIN #a,#b") < place("TOPIC #a tea"), "{lines:?}");
    hear_at(&mut client, NOW, &[ENTERED]);
    assert_eq!(joins(&mut client), [] as [&str; 0]);
}

#[test]
fn each_channel_of_a_line_hears_once_that_it_is_refused() {
    let channels = ["#a", "#b", "#c", "#d"].map(|name| (name, None));
    for says_it_for_each in [false, true] {
        let mut client = back_in(&channels, Config::new("me"), CAPS);
        let says = ":s 005 me TARGMAX=JOIN: :are ok";
        hear_at(&mut client, NOW, &[says, ENTERED]);
        let too_many = |name: &str| format!(":s 405 me {name} :You have joined too many channels");
        let mut lines = vec![
            ":me!u@h JOIN #a".to_string(),
            ":s 475 me #b :Cannot join channel (+k)".to_string(),
            too_many("#c"),
        ];
        lines.extend(says_it_for_each.then(|| too_many("#d")));
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let events = hear_at(&mut client, NOW, &lines);
        let mut told = refused(&events);
        told.sort_unstable();
        assert_eq!(told, [("#b", "475"), ("#c", "405"), ("#d", "405")]);
        let is_raw = |event: &Event| matches!(event, Event::RawLine { .. });
        assert!(!events.iter().any(is_raw), "{events:?}");
        // the host may try again right away
        let command = Command::Join {
            channel: "#d".into(),
            key: None,
        };
        client.send(command, NOW);
        assert_eq!(joins(&mut client), ["JOIN #a,#b,#c,#d", "JOIN #d"]);
    }
}

#[test]
fn a_server_that_takes_fewer_channels_gets_the_rest_one_by_one() {
    let channels = ["#a", "#b", "#c", "#d"].map(|name| (name, None));
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let no = ":s 407 me #c :Command JOIN takes at most 2 targets";
    let joined = [":me!u@h JOIN #a", ":me!u@h JOIN #b"];
    let events = hear_at(&mut client, NOW, &[ENTERED, joined[0], joined[1], no]);
    assert_eq!(refused(&events), []);
    let lines = ["JOIN #a,#b,#c,#d", "JOIN #c", "JOIN #d"];
    assert_eq!(joins(&mut client), lines);
    let events = hear_at(&mut client, NOW, &[no]);
    assert_eq!(refused(&events), [("#c", "407")], "alone it is refused");
}

#[test]
fn a_page_nobody_answered_hides_nothing_the_person_says_later() {
    let mut client = back_in(&[], Config::new("me"), CAPS);
    let page = Command::History {
        id: 1,
        target: "carl".into(),
        range: HistoryRange::Latest,
        limit: 50,
    };
    client.send(page, NOW);
    let late = Now {
        monotonic_ms: 31_000,
        ..NOW
    };
    let mut lines = written(&mut client);
    client.tick(late);
    lines.extend(written(&mut client));
    let is_there = |line: &String| line.contains(" TARGETS ");
    assert!(lines.iter().any(is_there), "{lines:?}");
    let list = [
        ":s BATCH +l draft/chathistory-targets",
        "@batch=l :s CHATHISTORY TARGETS carl 2026-01-01T13:00:00.000Z",
        ":s BATCH -l",
    ];
    hear_at(&mut client, late, &list);
    let lines = written(&mut client);
    let is_asked = |line: &String| line.starts_with("CHATHISTORY LATEST carl timestamp=");
    assert!(lines.iter().any(is_asked), "{lines:?}");
}

#[test]
fn we_ask_for_the_history_of_the_channels_with_something_new() {
    let mut client = in_four();
    let named = [("#A", "12:00"), ("#b", "12:01"), ("#c", "11:00")];
    list(&mut client, "", &named);
    assert_eq!(asked(&mut client), ["#b"]);

    let mut client = in_four();
    list(&mut client, "@draft/chathistory-end ", &[]);
    assert_eq!(asked(&mut client), [] as [&str; 0]);
}

#[test]
fn the_channel_we_heard_from_last_is_asked_for_without_the_list() {
    let mut client = in_four();
    list(&mut client, "", &[("#a", "12:00")]);
    let last = "@time=2026-01-01T14:00:00.000Z;msgid=x :bob!u@h PRIVMSG #a :one";
    hear_at(&mut client, NOW, &[last]);
    client.handle_disconnected();
    client.handle_connected(true, NOW);
    let ls = format!(":s CAP * LS :{CAPS}");
    let ack = format!(":s CAP * ACK :{CAPS}");
    let events = hear_at(
        &mut client,
        NOW,
        &[&ls, &ack, ":s 001 me :Welcome", ENTERED],
    );
    let gap = |event: &Event| matches!(event, Event::HistoryGap { target, after_ms, .. } if target == "#a" && *after_ms == at("14:00"));
    assert!(events.iter().any(gap), "{events:?}");
    let joined = ["#a", "#b", "#c", "#d"].map(|name| format!(":me!u@h JOIN {name}"));
    hear_at(&mut client, NOW, &joined.each_ref().map(String::as_str));
    list(&mut client, "", &[("#a", "14:00"), ("#b", "12:00")]);
    assert_eq!(
        asked(&mut client),
        ["#a"],
        "another message can have the same time"
    );
}

#[test]
fn a_list_that_may_leave_out_a_channel_says_nothing_about_it() {
    let full = [
        ("#a", "12:00"),
        ("#b", "12:01"),
        ("ann", "12:01"),
        ("bob", "12:01"),
        ("eve", "12:01"),
    ];
    let mut client = in_four();
    list(&mut client, "", &full);
    assert_eq!(asked(&mut client), ["#b", "#c", "#d"], "it is cut off");

    let mut client = in_four();
    list(&mut client, "@draft/chathistory-end ", &full);
    assert_eq!(asked(&mut client), ["#b"], "it is full and whole");

    for only_people in [&[][..], &full[2..4]] {
        let mut client = in_four();
        list(&mut client, "", only_people);
        assert_eq!(asked(&mut client), ["#a", "#b", "#c", "#d"]);
    }
}

#[test]
fn a_list_from_a_clock_that_runs_ahead_is_not_asked_for_again_and_again() {
    let mut client = in_four();
    let ahead = [("#a", "23:00"); 5]
        .map(|_| "@batch=t :s CHATHISTORY TARGETS ann 2030-01-01T00:00:00.000Z");
    let mut lines = vec![":s BATCH +t draft/chathistory-targets"];
    lines.extend(ahead);
    lines.push(":s BATCH -t");
    list(&mut client, "", &[("#a", "12:00")]);
    hear_at(&mut client, NOW, &lines);
    let mut lists = 0;
    for second in 1..20 {
        client.tick(Now {
            monotonic_ms: second * 1_000,
            ..NOW
        });
        let asked = written(&mut client);
        lists += asked.iter().filter(|line| line.contains("TARGETS")).count();
    }
    assert_eq!(lists, 0);
}

#[test]
fn without_a_list_we_ask_for_every_channel() {
    let mut client = in_four();
    let no = ":s FAIL CHATHISTORY INVALID_PARAMS TARGETS :Unknown subcommand";
    hear_at(&mut client, NOW, &[no]);
    assert_eq!(asked(&mut client), ["#a", "#b", "#c", "#d"]);

    let mut client = in_four();
    let later = Now {
        monotonic_ms: 60_000,
        ..NOW
    };
    client.tick(later);
    assert_eq!(asked_from(&mut client, 60_000), ["#a", "#b", "#c", "#d"]);
    list(&mut client, "", &[("#a", "13:00")]);
    let again = asked_from(&mut client, 80_000);
    assert_eq!(again, [] as [&str; 0], "we ask once");
}

#[test]
fn a_hole_from_an_earlier_connection_is_asked_for_until_it_is_filled() {
    let mut client = in_four();
    let live = "@time=2026-01-01T14:00:00.000Z;msgid=x :bob!u@h PRIVMSG #a :hi";
    hear_at(&mut client, NOW, &[live]);
    client.handle_disconnected();
    client.handle_connected(true, NOW);
    let (ls, ack) = (
        format!(":s CAP * LS :{CAPS}"),
        format!(":s CAP * ACK :{CAPS}"),
    );
    let welcome = ":s 001 me :Welcome";
    hear_at(&mut client, NOW, &[&ls, &ack, welcome, ENTERED]);
    let lines = written(&mut client);
    let since = "CHATHISTORY TARGETS timestamp=2026-01-01T11:59:59.999Z";
    assert!(
        lines.iter().any(|line| line.starts_with(since)),
        "{lines:?}"
    );
    let joined = ["#a", "#b", "#c", "#d"].map(|name| format!(":me!u@h JOIN {name}"));
    hear_at(&mut client, NOW, &joined.each_ref().map(String::as_str));
    let named = [
        ("#a", "14:00"),
        ("#b", "12:00"),
        ("#c", "12:00"),
        ("#d", "12:00"),
    ];
    list(&mut client, "", &named);
    let since = "CHATHISTORY LATEST #a timestamp=2026-01-01T11:59:59.989Z 5";
    assert_eq!(latest(&mut client, 0), [since]);
}

#[test]
fn a_channel_with_nothing_new_closes_the_gap_the_host_knows_of() {
    let mut client = in_four();
    let own = ":s 332 me #a :a topic";
    hear_at(&mut client, NOW, &[own]);
    let live = "@time=2026-01-01T12:00:00.000Z;msgid=y :ann!u@h PRIVMSG #a :hi";
    let events = hear_at(&mut client, NOW, &[live]);
    let is_gap = |event: &Event| matches!(event, Event::HistoryGap { .. });
    assert!(events.iter().any(is_gap), "{events:?}");
    let events = list(&mut client, "", &[("#a", "12:00"), ("#b", "12:00")]);
    let is_closed = |event: &&Event| {
        matches!(event, Event::HistoryPage { target, after_ms, .. }
            if target == "#a" && *after_ms < at("12:00"))
    };
    assert_eq!(events.iter().filter(is_closed).count(), 1, "{events:?}");
}

#[test]
fn a_channel_that_refused_us_is_not_asked_for_its_history() {
    let channels = [("#a", None), ("#b", None)];
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    let no = ":s 474 me #b :Cannot join channel (+b)";
    hear_at(&mut client, NOW, &[ENTERED, ":me!u@h JOIN #a", no]);
    written(&mut client);
    list(&mut client, "", &[("#a", "13:00")]);
    assert_eq!(asked(&mut client), ["#a"]);
}

#[test]
fn a_channel_that_did_not_answer_yet_is_asked_for_its_history() {
    let channels = [("#a", None), ("#b", None)];
    let mut client = back_in(&channels, Config::new("me"), CAPS);
    hear_at(&mut client, NOW, &[ENTERED, ":me!u@h JOIN #a"]);
    written(&mut client);
    list(&mut client, "", &[("#a", "12:00")]);
    assert_eq!(asked(&mut client), ["#b"]);
}

#[test]
fn a_channel_a_bouncer_reads_without_us_is_asked_for_its_history() {
    let channels = [("#a", None), ("#b", None)];
    let config = Config {
        bouncer_network: Some("1".into()),
        ..Config::new("me")
    };
    let caps = format!("{CAPS} soju.im/bouncer-networks");
    let mut client = back_in(&channels, config, &caps);
    let lines = written(&mut client);
    assert!(!lines.iter().any(|line| line.starts_with("JOIN")));
    hear_at(&mut client, NOW, &[":me!u@h JOIN #a"]);
    list(&mut client, "", &[("#a", "12:00")]);
    assert_eq!(asked(&mut client), ["#b"]);
}

#[test]
fn a_channel_that_is_quiet_while_we_are_out_of_it_still_names_what_may_be_missing() {
    let mut client = back_in(
        &[("#a", None), ("#b", None), ("#c", None)],
        Config::new("me"),
        CAPS,
    );
    let no = ":s 474 me #b :Cannot join channel (+b)";
    let joined = [ENTERED, ":me!u@h JOIN #a", no, ":me!u@h JOIN #c"];
    hear_at(&mut client, NOW, &joined);
    list(&mut client, "", &[("#a", "12:00"), ("#b", "12:00")]);
    let later = [
        ":me!u@h JOIN #b",
        "@time=2026-01-01T14:00:00.000Z :bob!u@h PRIVMSG #b :what did I miss",
    ];
    let gap = Event::HistoryGap {
        target: "#b".into(),
        after_ms: at("12:00"),
        before_ms: at("14:00"),
    };
    assert!(hear_at(&mut client, NOW, &later).contains(&gap));
}

#[test]
fn a_label_says_which_list_an_answer_is() {
    let channels = [("#a", None), ("#b", None)];
    let caps = format!("{CAPS} labeled-response");
    let mut client = back_in(&channels, Config::new("me"), &caps);
    let joined = [ENTERED, ":me!u@h JOIN #a", ":me!u@h JOIN #b"];
    hear_at(&mut client, NOW, &joined);
    let asked = written(&mut client);
    let mut labels = asked.iter().filter(|line| line.contains("TARGETS"));
    let label = labels.next_back().and_then(|line| line.split(' ').next());
    list(
        &mut client,
        &format!("{} ", label.unwrap()),
        &[("ann", "13:00")],
    );
    let asked = latest(&mut client, 0);
    assert!(asked.len() == 1 && asked[0].contains(" ann "), "{asked:?}");
}

#[test]
fn a_channel_we_heard_from_last_names_what_may_be_missing_before_its_page_comes() {
    let mut client = Client::new(Config::new("me"));
    let key = MessageKey {
        time_ms: at("12:00"),
        seq: 1,
    };
    let saved = SavedTarget {
        name: "#a".into(),
        is_channel: true,
        messages: vec![ChatMessage::new(key, "bob", MessageKind::Privmsg)],
        ..SavedTarget::default()
    };
    client.restore(vec![saved], None);
    client.handle_connected(true, NOW);
    let ls = format!(":s CAP * LS :{CAPS}");
    let ack = format!(":s CAP * ACK :{CAPS}");
    let gap = Event::HistoryGap {
        target: "#a".into(),
        after_ms: at("12:00"),
        before_ms: NOW.unix_ms,
    };
    let heard = hear_at(&mut client, NOW, &[&ls, &ack, ":s 001 me :Welcome"]);
    assert!(heard.contains(&gap), "{heard:?}");
}

#[test]
fn nothing_is_missing_after_a_restart_before_what_the_server_sent_back_to_us() {
    for (username, after) in [(Some("me".to_string()), "13:00"), (None, "12:00")] {
        let said = |clock: &str, sender: &str| {
            let key = MessageKey {
                time_ms: at(clock),
                seq: 1,
            };
            ChatMessage::new(key, sender, MessageKind::Privmsg)
        };
        let ours = ChatMessage {
            own: true,
            msgid: Some("m1".into()),
            username,
            ..said("13:00", "me")
        };
        let saved = SavedTarget {
            name: "#a".into(),
            is_channel: true,
            messages: vec![said("12:00", "bob"), ours],
            ..SavedTarget::default()
        };
        let mut client = Client::new(Config::new("me"));
        client.restore(vec![saved], None);
        client.handle_connected(true, NOW);
        let ls = format!(":s CAP * LS :{CAPS}");
        let ack = format!(":s CAP * ACK :{CAPS}");
        let heard = hear_at(&mut client, NOW, &[&ls, &ack, ":s 001 me :Welcome"]);
        let after_ms = heard.iter().find_map(|event| match event {
            Event::HistoryGap { after_ms, .. } => Some(*after_ms),
            _ => None,
        });
        assert_eq!(after_ms, Some(at(after)));
    }
}

#[test]
fn somebody_who_wrote_before_we_were_caught_up_is_found_after_a_restart() {
    let mut client = back_in(&[("#a", None)], Config::new("me"), CAPS);
    hear_at(&mut client, NOW, &[":me!u@h JOIN #a"]);
    let lines = written(&mut client);
    let mut lists = lines.iter().filter(|line| line.contains("TARGETS"));
    let since = lists.next().unwrap().clone();
    assert!(since.contains(" timestamp=2026-01-01T12:29:59."), "{since}");
    let caught_up_ms = |events: &[Event]| {
        events.iter().find_map(|event| match event {
            Event::CaughtUp { at_ms } => Some(*at_ms),
            _ => None,
        })
    };

    // the app stores this, and is stopped before the server says who wrote to us
    let live = "@time=2026-01-01T14:00:00.000Z;msgid=l1 :bob!u@h PRIVMSG #a :hi";
    let heard = hear_at(&mut client, NOW, &[live]);
    assert_eq!(caught_up_ms(&heard), None);
    let messages = client.messages("#a", None, 9).into_iter().cloned();
    let saved = SavedTarget {
        name: "#a".into(),
        is_channel: true,
        messages: messages.collect(),
        ..SavedTarget::default()
    };
    let mut client = Client::new(Config::new("me"));
    client.restore(vec![saved], Some(at("12:30")));
    client.handle_connected(true, NOW);
    let ls = format!(":s CAP * LS :{CAPS}");
    let ack = format!(":s CAP * ACK :{CAPS}");
    let welcome = [&*ls, &*ack, ":s 001 me :Welcome", ":me!u@h JOIN #a"];
    hear_at(&mut client, NOW, &welcome);
    assert!(written(&mut client).contains(&since));

    list(&mut client, "", &[]);
    let page = [":s BATCH +h chathistory #a", ":s BATCH -h"];
    hear_at(&mut client, NOW, &page);
    let lines = written(&mut client);
    let token = lines.iter().find_map(|line| line.strip_prefix("PING "));
    let answer = format!(":s PONG s :{}", token.unwrap());
    let heard = hear_at(&mut client, NOW, &[&answer]);
    assert_eq!(caught_up_ms(&heard), Some(at("14:00")));
}
