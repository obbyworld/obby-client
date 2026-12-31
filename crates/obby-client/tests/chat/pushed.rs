//! Lines that a web push brought, before and after the server says the same itself.

use super::{hear_at, register, written};
use obby_client::{
    ChatMessage, Client, Command, Config, Event, ModelChange, Now, ReadMarker, SavedTarget,
};

const CAPS: &str = "server-time message-tags batch draft/chathistory";

/// 2026-01-01 at 14:00.
const AFTERNOON: Now = Now {
    monotonic_ms: 0,
    unix_ms: 1_767_276_000_000,
};

fn time(clock: &str) -> u64 {
    obby_proto::parse_server_time(&format!("2026-01-01T{clock}:00.000Z")).unwrap_or_default()
}

/// What a host stores of everything this client holds.
fn store(client: &Client) -> Vec<SavedTarget> {
    let names = client.targets().into_iter().map(|target| target.name);
    names
        .map(|name| SavedTarget {
            is_channel: name.starts_with('#'),
            messages: client
                .messages(&name, None, 100)
                .into_iter()
                .cloned()
                .collect(),
            name,
            ..SavedTarget::default()
        })
        .collect()
}

/// What a client holds that was in `#obby` and talked to bob, up to 12:00.
fn stored() -> Vec<SavedTarget> {
    let mut client = Client::new(Config::new("me"));
    register(&mut client, CAPS);
    let lines = [
        "@time=2026-01-01T11:00:00.000Z :me!u@h JOIN #obby",
        "@time=2026-01-01T12:00:00.000Z;msgid=c1 :bob!u@h PRIVMSG #obby :before",
        "@time=2026-01-01T12:00:00.000Z;msgid=d1 :bob!u@h PRIVMSG me :before",
    ];
    hear(&mut client, &lines);
    store(&client)
}

fn restored(saved: Vec<SavedTarget>) -> Client {
    let mut client = Client::new(Config::new("me"));
    client.restore(saved);
    client
}

fn push(client: &mut Client, line: &str) -> Vec<Event> {
    let line = line.into();
    client.send(Command::ReadPushed { line }, AFTERNOON);
    assert_eq!(written(client), [] as [&str; 0]);
    core::iter::from_fn(|| client.poll_event()).collect()
}

/// Get to where the client asked for everything it asks for by itself.
fn connect(client: &mut Client) {
    register(client, CAPS);
    assert_ne!(written(client), [] as [&str; 0]);
    hear(client, &[]);
}

fn hear(client: &mut Client, lines: &[&str]) -> Vec<Event> {
    hear_at(client, AFTERNOON, lines)
}

/// Every line a client sends from the connection on, until it has nothing more to say.
fn sent_after_login(mut client: Client) -> Vec<String> {
    client.handle_connected(true, AFTERNOON);
    let ls = format!(":s CAP * LS :{CAPS}");
    let ack = format!(":s CAP * ACK :{CAPS}");
    hear(&mut client, &[&ls, &ack, ":s 001 me :Welcome"]);
    let mut lines = written(&mut client);
    for monotonic_ms in (0..60_000).step_by(500) {
        client.tick(Now {
            monotonic_ms,
            ..AFTERNOON
        });
        lines.extend(written(&mut client));
    }
    lines
}

fn added(events: &[Event]) -> Vec<(&str, &ChatMessage)> {
    let messages = events.iter().filter_map(|event| match event {
        Event::ModelChanged {
            change: ModelChange::MessageAdded {
                target, message, ..
            },
        } => Some((target.as_str(), &**message)),
        _ => None,
    });
    messages.collect()
}

fn texts(client: &Client, target: &str) -> Vec<String> {
    let messages = client.messages(target, None, 100).into_iter();
    messages.map(|message| message.text.clone()).collect()
}

fn mentions(client: &Client, name: &str) -> Option<u32> {
    let targets = client.targets().into_iter();
    let mut named = targets.filter(|target| target.name == name);
    named.next().map(|target| target.mentions)
}

#[test]
fn a_pushed_message_is_there_before_we_connect_and_names_what_may_be_missing() {
    let mut client = restored(stored());
    let heard = push(
        &mut client,
        "@time=2026-01-01T13:00:00.000Z;msgid=c9 :bob!u@h PRIVMSG #OBBY :me: look",
    );
    let gap = Event::HistoryGap {
        target: "#obby".into(),
        after_ms: time("12:00"),
        before_ms: time("13:00"),
    };
    assert_eq!(heard.first(), Some(&gap));
    let added = added(&heard);
    assert!(
        matches!(added.as_slice(), [("#obby", message)]
            if message.pushed && message.mentions_me && !message.historical),
        "{heard:?}"
    );
    assert_eq!(texts(&client, "#obby"), ["before", "me: look"]);
    assert_eq!(mentions(&client, "#obby"), Some(1));
}

#[test]
fn a_pushed_message_changes_nothing_that_we_send_later() {
    let expected = sent_after_login(restored(stored()));
    assert!(expected.iter().any(|line| line.contains("TARGETS")));

    let mut client = restored(stored());
    let lines = [
        "@time=2026-01-01T13:00:00.000Z;msgid=c9 :bob!u@h PRIVMSG #obby :me: look",
        "@time=2026-01-01T13:10:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hi",
        "@time=2026-01-01T13:20:00.000Z;msgid=e9 :eve!u@h PRIVMSG me :new here",
    ];
    for line in lines {
        assert_ne!(added(&push(&mut client, line)), []);
    }
    let kept = store(&client);
    assert_eq!(sent_after_login(client), expected);
    assert_eq!(sent_after_login(restored(kept)), expected);
}

#[test]
fn a_pushed_message_and_the_copy_of_the_server_are_one_message() {
    const FULL: &str = "@time=2026-01-01T13:00:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hello me";
    let page = [
        ":s BATCH +h chathistory bob",
        "@batch=h;time=2026-01-01T12:30:00.000Z;msgid=d8 :bob!u@h PRIVMSG me :missed",
        "@batch=h;time=2026-01-01T13:00:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hello me",
        ":s BATCH -h",
    ];
    for copy in [&[FULL][..], &page] {
        let mut client = restored(stored());
        let cut = FULL.replace("hello me", "hello");
        let pushed = push(&mut client, &cut);
        let key = added(&pushed).first().map(|(_, message)| message.key);
        assert_eq!(push(&mut client, &cut), []);
        connect(&mut client);

        let heard = hear(&mut client, copy);
        let paged = heard.iter().find_map(|event| match event {
            Event::HistoryPage { messages, .. } => messages.last(),
            _ => None,
        });
        let ours = paged.or(added(&heard).first().map(|(_, message)| *message));
        assert!(
            ours.is_some_and(|ours| Some(ours.key) == key
                && ours.text == "hello me"
                && ours.mentions_me
                && !ours.pushed),
            "{heard:?}"
        );
        let held = texts(&client, "bob");
        assert_eq!(held.last().map(String::as_str), Some("hello me"));
        assert_eq!(held.len(), copy.len().min(2) + 1);
        assert_eq!(mentions(&client, "bob"), Some(1));
        assert_eq!(push(&mut client, &cut), []);
        assert_eq!(texts(&client, "bob"), held);
    }
}

#[test]
fn pushes_that_overtake_each_other_all_arrive() {
    let mut client = restored(Vec::new());
    for clock in ["13:10", "13:00"] {
        let line = format!("@time=2026-01-01T{clock}:00.000Z;msgid={clock} :bob PRIVMSG me :hi");
        assert_eq!(added(&push(&mut client, &line)).len(), 1);
    }
    let messages = client.messages("bob", None, 9).into_iter();
    let times: Vec<_> = messages.map(|message| message.key.time_ms).collect();
    assert_eq!(times, [time("13:00"), time("13:10")]);
}

#[test]
fn a_pushed_line_that_is_none_for_us_changes_nothing() {
    let long = format!(":bob!u@h PRIVMSG me :{}", "x".repeat(100_000));
    let lines = [
        "",
        " ",
        ":",
        "@",
        "@msgid=x",
        ":bob",
        &long,
        ":bob!u@h PRIVMSG me :hi\r\n:bob!u@h PRIVMSG me :again",
        ":bob!u@h PRIVMSG me :hi\0",
        "PRIVMSG me :from nobody",
        ": PRIVMSG me :from nobody",
        ":me!u@h PRIVMSG bob :from ourselves",
        ":#obby PRIVMSG me :from a channel",
        ":a,b!u@h PRIVMSG me :from two",
        ":irc.example.org PRIVMSG me :from a server",
        ":bob!u@h PRIVMSG",
        ":bob!u@h PRIVMSG #elsewhere :me",
        "@time=2026-01-01T11:59:00.000Z :bob!u@h PRIVMSG #obby :older than what we hold",
        "@time=2026-01-01T12:00:00.000Z;msgid=c1 :bob!u@h PRIVMSG #obby :what we hold",
        "PING :x",
        ":s 001 other :Welcome",
        ":s CAP * LS :sasl",
        ":s 005 me CASEMAPPING=ascii :are supported by this server",
        "ERROR :Closing link",
        ":me!u@h NICK other",
        ":me!u@h JOIN #new",
        ":me!u@h PART #obby",
        ":op!u@h KICK #obby me",
        ":bob!u@h QUIT",
        ":bob!u@h TOPIC #obby :new",
        ":bob!u@h TAGMSG #obby",
        "@+draft/react=x;+draft/reply=c1 :bob!u@h TAGMSG #obby",
        ":bob!u@h REDACT #obby c1",
        ":s BATCH +h chathistory #obby",
        ":s NOTE WEBPUSH REGISTERED :Push notifications work",
        "MARKREAD #obby",
        "MARKREAD #obby *",
        "MARKREAD #obby timestamp=never",
        "MARKREAD #obby timestamp=2099-01-01T00:00:00.000Z",
        "MARKREAD #elsewhere timestamp=2026-01-01T13:00:00.000Z",
        ":bob!u@h INVITE me",
        ":bob!u@h INVITE me nowhere",
    ];
    let mut client = restored(stored());
    let held = client.targets();
    for line in lines {
        assert_eq!(push(&mut client, line), [], "{line}");
    }
    assert_eq!(client.nick(), "me");
    assert_eq!(client.targets(), held);
    let untouched = restored(stored());
    assert_eq!(sent_after_login(client), sent_after_login(untouched));
}

#[test]
fn a_time_that_cannot_be_true_becomes_the_moment_the_push_came() {
    for time in ["", "@time=2099-01-01T00:00:00.000Z ", "@time=never "] {
        let mut client = restored(stored());
        let heard = push(&mut client, &format!("{time}:bob!u@h PRIVMSG me :hi"));
        let added = added(&heard);
        let at_ms = added.first().map(|(_, message)| message.key.time_ms);
        assert_eq!(at_ms, Some(AFTERNOON.unix_ms), "{time}");
    }
}

#[test]
fn a_pushed_marker_reads_a_chat_that_we_hold() {
    let mut client = restored(stored());
    push(
        &mut client,
        "@time=2026-01-01T13:00:00.000Z;msgid=c9 :bob!u@h PRIVMSG #obby :me",
    );
    let heard = push(
        &mut client,
        "MARKREAD #obby timestamp=2026-01-01T13:00:00.000Z",
    );
    let moved = ModelChange::ReadMarkerMoved {
        target: "#obby".into(),
        read_marker: ReadMarker::At {
            time_ms: time("13:00"),
        },
        unread: 0,
        mentions: 0,
    };
    assert_eq!(heard, [Event::ModelChanged { change: moved }]);
}

#[test]
fn a_pushed_invitation_arrives_while_the_server_cannot_tell_us_itself() {
    const LINE: &str = ":bob!u@h INVITE me #new";
    let mut client = restored(stored());
    let heard = push(&mut client, LINE);
    assert!(
        matches!(heard.as_slice(), [Event::Invited { channel, by, .. }]
            if channel == "#new" && by == "bob"),
        "{heard:?}"
    );
    connect(&mut client);
    assert_eq!(push(&mut client, LINE), []);
}

#[test]
fn a_whisper_stays_where_the_push_put_it() {
    let mut client = restored(stored());
    push(
        &mut client,
        "@time=2026-01-01T13:00:00.000Z;msgid=w1 :bob!u@h PRIVMSG me :psst",
    );
    connect(&mut client);
    let lines = [
        ":me!u@h JOIN #obby",
        ":bob!u@h JOIN #obby",
        "@+draft/channel-context=#obby;time=2026-01-01T13:00:00.000Z;msgid=w1 \
         :bob!u@h PRIVMSG me :psst",
    ];
    let heard = hear(&mut client, &lines);
    let last = added(&heard).last().map(|(target, _)| *target);
    assert_eq!(last, Some("bob"));
    assert_eq!(texts(&client, "bob"), ["before", "psst"]);
    assert!(!texts(&client, "#obby").contains(&"psst".to_string()));
}

#[test]
fn a_push_brings_back_no_conversation_that_we_let_go_of() {
    let mut client = restored(stored());
    let nick = "bob".to_string();
    client.send(Command::ForgetConversation { nick }, AFTERNOON);
    push(&mut client, "");
    let old = "@time=2026-01-01T12:00:00.000Z;msgid=d1 :bob!u@h PRIVMSG me :before";
    assert_eq!(push(&mut client, old), []);
    let new = "@time=2026-01-01T13:00:00.000Z;msgid=d2 :bob!u@h PRIVMSG me :again";
    assert_eq!(added(&push(&mut client, new)).len(), 1);
}
