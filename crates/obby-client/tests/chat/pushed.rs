//! Lines that a web push brought, before and after the server says the same itself.

use super::{hear_at, register, written};
use obby_client::{
    ChatMessage, Client, Command, Config, Event, MessageKey, ModelChange, Now, ReadMarker,
    SavedTarget,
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
    client.restore(saved, None);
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

/// The rows the server's own copies replace, with these copies.
fn replaced(events: &[Event]) -> Vec<(MessageKey, &ChatMessage)> {
    let messages = events.iter().filter_map(|event| match event {
        Event::ModelChanged {
            change: ModelChange::MessageReplaced { key, message, .. },
        } => Some((*key, &**message)),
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
        assert_eq!(added(&heard), []);
        let paged = heard.iter().find_map(|event| match event {
            Event::HistoryPage { messages, .. } => messages.last(),
            _ => None,
        });
        assert_eq!(paged.is_some(), copy.len() > 1);
        let replaced = replaced(&heard);
        assert!(
            matches!(replaced.as_slice(), [(was, ours)] if Some(*was) == key
                && ours.key == *was
                && paged.is_none_or(|paged| paged.text == ours.text)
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
    const TIME: &str = "@time=2026-01-01T13:00:00.000Z";
    let long = format!("{TIME} :bob!u@h PRIVMSG me :{}", "x".repeat(100_000));
    let lines = [
        "",
        " ",
        ":",
        "@",
        "@msgid=x",
        ":bob",
        &long,
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG me :hi\r\n:bob!u@h PRIVMSG me :again",
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG me :hi\0",
        "@time=2026-01-01T13:00:00.000Z PRIVMSG me :from nobody",
        "@time=2026-01-01T13:00:00.000Z : PRIVMSG me :from nobody",
        "@time=2026-01-01T13:00:00.000Z :me!u@h PRIVMSG bob :from ourselves",
        "@time=2026-01-01T13:00:00.000Z :#obby PRIVMSG me :from a channel",
        "@time=2026-01-01T13:00:00.000Z :a,b!u@h PRIVMSG me :from two",
        "@time=2026-01-01T13:00:00.000Z :irc.example.org PRIVMSG me :from a server",
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG",
        ":bob!u@h PRIVMSG me :at no time",
        "@time=never :bob!u@h PRIVMSG me :at no time",
        "@time=2099-01-01T00:00:00.000Z :bob!u@h PRIVMSG me :at a time that cannot be true",
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG #elsewhere :me",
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
        "MARKREAD @#obby timestamp=2026-01-01T13:00:00.000Z",
        "MARKREAD me,amy timestamp=2026-01-01T13:00:00.000Z",
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG @#obby :to the operators",
        "@time=2026-01-01T13:00:00.000Z :bob!u@h PRIVMSG me,amy :to two",
        ":bob!u@h INVITE amy #new",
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

/// The gaps the host hears of, with the chat each is in.
fn gaps(events: &[Event]) -> Vec<(&str, u64, u64)> {
    let gaps = events.iter().filter_map(|event| match event {
        Event::HistoryGap {
            target,
            after_ms,
            before_ms,
        } => Some((target.as_str(), *after_ms, *before_ms)),
        _ => None,
    });
    gaps.collect()
}

#[test]
fn a_channel_that_holds_only_pushed_messages_is_caught_up_with() {
    const PUSHED: &str = "@time=2026-01-01T13:00:00.000Z;msgid=c9 :bob!u@h PRIVMSG #obby :me";
    let quiet = SavedTarget {
        name: "#obby".into(),
        is_channel: true,
        ..SavedTarget::default()
    };
    let mut client = restored(vec![quiet]);
    push(&mut client, PUSHED);
    let kept = store(&client);
    for client in [client, restored(kept)] {
        let lines = sent_after_login(client);
        let since = "CHATHISTORY LATEST #obby timestamp=2026-01-01T12:59:59.989Z 100";
        assert!(lines.contains(&since.to_string()), "{lines:?}");
    }
}

#[test]
fn a_conversation_that_holds_only_pushed_messages_names_what_may_be_missing() {
    let mut client = restored(Vec::new());
    for clock in ["13:10", "13:00"] {
        let line = format!("@time=2026-01-01T{clock}:00.000Z;msgid={clock} :eve PRIVMSG me :hi");
        push(&mut client, &line);
    }
    register(&mut client, "server-time message-tags");
    let live = "@time=2026-01-01T13:30:00.000Z;msgid=e3 :eve!u@h PRIVMSG me :hello?";
    let heard = hear(&mut client, &[live]);
    assert_eq!(gaps(&heard), [("eve", time("13:00"), time("13:30"))]);
}

#[test]
fn a_conversation_that_begins_with_a_push_while_we_are_connected_is_asked_about() {
    let mut client = Client::new(Config::new("me"));
    register(&mut client, &format!("{CAPS} draft/read-marker"));
    let login = ":s 900 me me!u@h me :You are logged in";
    let list = ":s BATCH +l draft/chathistory-targets";
    hear(&mut client, &[login, list, ":s BATCH -l"]);
    written(&mut client);
    let line = "@time=2026-01-01T13:00:00.000Z;msgid=p1 :cat!u@h PRIVMSG me :one".into();
    client.send(Command::ReadPushed { line }, AFTERNOON);
    let lines = written(&mut client);
    let is_asked = |start: &str| lines.iter().any(|line| line.starts_with(start));
    assert!(is_asked("CHATHISTORY LATEST cat "), "{lines:?}");
    assert!(is_asked("MARKREAD cat"), "{lines:?}");

    // the link drops before the answer, and somebody wrote before the one of the push did
    client.handle_disconnected();
    client.handle_connected(true, AFTERNOON);
    register(&mut client, CAPS);
    let lines = written(&mut client);
    let is_late = |line: &String| line.contains("TARGETS") && line.contains("T12:59");
    assert!(!lines.iter().any(is_late), "{lines:?}");
}

#[test]
fn a_push_before_we_know_who_wrote_hides_nothing_they_said_earlier() {
    let mut client = restored(stored());
    connect(&mut client);
    let line = |clock: &str, tag: &str| {
        format!("@{tag}time=2026-01-01T{clock}:00.000Z;msgid={clock} :cat!u@h PRIVMSG me :hi")
    };
    push(&mut client, &line("13:30", ""));
    let list = [
        ":s BATCH +l draft/chathistory-targets",
        "@batch=l :s CHATHISTORY TARGETS cat 2026-01-01T13:30:00.000Z",
        ":s BATCH -l",
    ];
    hear(&mut client, &list);
    let lines = written(&mut client);
    let asked = "CHATHISTORY LATEST cat timestamp=2026-01-01T11:59:59.";
    assert!(
        lines.iter().any(|line| line.starts_with(asked)),
        "{lines:?}"
    );
    let page = ["13:10", "13:20", "13:30"].map(|clock| line(clock, "batch=h;"));
    let [first, second, third] = page.each_ref().map(String::as_str);
    let start = ":s BATCH +h chathistory cat";
    hear(&mut client, &[start, first, second, third, ":s BATCH -h"]);
    let mut targets = client.targets().into_iter();
    let cat = targets.find(|target| target.name == "cat");
    assert_eq!(texts(&client, "cat").len(), 3);
    assert_eq!(cat.map(|cat| cat.unread), Some(3));
}

#[test]
fn a_push_for_a_channel_asks_for_its_history_once_we_are_in_it() {
    let channel = SavedTarget {
        name: "#new".into(),
        is_channel: true,
        ..SavedTarget::default()
    };
    for is_in in [false, true] {
        let mut client = restored(vec![channel.clone()]);
        register(&mut client, CAPS);
        if is_in {
            hear(&mut client, &[":me!u@h JOIN #new"]);
        }
        written(&mut client);
        let line = "@time=2026-01-01T13:00:00.000Z;msgid=n1 :bob!u@h PRIVMSG #new :one".into();
        client.send(Command::ReadPushed { line }, AFTERNOON);
        let is_asked = |line: &String| line.starts_with("CHATHISTORY LATEST #new ");
        assert_eq!(written(&mut client).iter().any(is_asked), is_in);
        hear(&mut client, &[":me!u@h JOIN #new"]);
        assert_eq!(written(&mut client).iter().any(is_asked), !is_in);
    }
}

#[test]
fn a_pushed_message_is_replaced_only_by_the_same_person_in_a_channel() {
    for (sender, count) in [("bob", 1), ("eve", 0)] {
        let mut client = restored(stored());
        let line = "@time=2026-01-01T13:00:00.000Z;msgid=c9 :bob!u@h PRIVMSG #obby :hi";
        push(&mut client, line);
        connect(&mut client);
        let heard = hear(&mut client, &[&line.replace(":bob", &format!(":{sender}"))]);
        assert_eq!(replaced(&heard).len(), count, "{sender}");
        let messages = client.messages("#obby", None, 9);
        assert!(messages.iter().all(|message| message.sender == "bob"));
    }
}

#[test]
fn what_history_has_after_a_pushed_message_is_unread() {
    let mut client = restored(vec![SavedTarget {
        name: "#obby".into(),
        is_channel: true,
        ..SavedTarget::default()
    }]);
    let first = "msgid=c1 :bob!u@h PRIVMSG #obby :one";
    push(
        &mut client,
        &format!("@time=2026-01-01T13:00:00.000Z;{first}"),
    );
    connect(&mut client);
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    let lines = [
        ":s BATCH +h chathistory #obby",
        &format!("@batch=h;time=2026-01-01T13:00:00.000Z;{first}"),
        "@batch=h;time=2026-01-01T13:30:00.000Z;msgid=c2 :bob!u@h PRIVMSG #obby :two",
        ":s BATCH -h",
    ];
    hear(&mut client, &lines);
    let unread = client.targets().into_iter().map(|target| target.unread);
    assert_eq!(unread.collect::<Vec<_>>(), [2]);
}

#[test]
fn a_pushed_time_says_nothing_about_the_clock() {
    let ahead = "@time=2026-01-02T13:00:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hi";
    let mut client = restored(stored());
    assert_eq!(added(&push(&mut client, ahead)).len(), 1);
    let kept = store(&client);
    for mut client in [client, restored(kept)] {
        register(&mut client, "message-tags");
        let heard = hear(&mut client, &[":amy!u@h PRIVMSG me :no time"]);
        let at_ms = added(&heard)
            .first()
            .map(|(_, message)| message.key.time_ms);
        assert_eq!(at_ms, Some(AFTERNOON.unix_ms));
    }
}

#[test]
fn a_pushed_message_moves_to_the_time_the_server_has_for_it() {
    let mut client = restored(stored());
    let wrong = "@time=2026-01-02T10:00:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hi";
    let was = added(&push(&mut client, wrong))[0].1.key;
    connect(&mut client);
    let right = "@time=2026-01-01T13:00:00.000Z;msgid=d9 :bob!u@h PRIVMSG me :hi";
    let heard = hear(&mut client, &[right]);
    let replaced = replaced(&heard);
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].0, was);
    assert_eq!(replaced[0].1.key.time_ms, time("13:00"));

    let lines = sent_after_login(restored(store(&client)));
    let since = "CHATHISTORY TARGETS timestamp=2026-01-01T12:59:59.989Z ";
    assert!(
        lines.iter().any(|line| line.starts_with(since)),
        "{lines:?}"
    );
}

fn marker_moved(target: &str, time_ms: u64) -> [Event; 1] {
    let change = ModelChange::ReadMarkerMoved {
        target: target.into(),
        read_marker: ReadMarker::At { time_ms },
        unread: 0,
        mentions: 0,
    };
    [Event::ModelChanged { change }]
}

/// The same chats for a host that keeps no messages.
fn without_messages(mut saved: Vec<SavedTarget>) -> Vec<SavedTarget> {
    for target in &mut saved {
        target.messages.clear();
    }
    saved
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
    assert_eq!(heard, marker_moved("#obby", time("13:00")));
}

#[test]
fn a_pushed_marker_says_what_was_read_where_we_hold_no_message() {
    let mut client = restored(without_messages(stored()));
    for (name, target) in [("#OBBY", "#obby"), ("Bob", "bob"), ("carol", "carol")] {
        let line = format!("MARKREAD {name} timestamp=2026-01-01T13:00:00.000Z");
        let heard = push(&mut client, &line);
        assert_eq!(heard, marker_moved(target, time("13:00")));
    }
    let held: Vec<_> = client.targets().into_iter().map(|it| it.name).collect();
    assert_eq!(held, ["#obby", "bob"]);
}

#[test]
fn a_message_pushed_after_the_marker_that_covers_it_is_read() {
    for saved in [stored(), without_messages(stored())] {
        let mut client = restored(saved);
        for (chat, target) in [("#obby", "#obby"), ("bob", "me")] {
            let marker = format!("MARKREAD {chat} timestamp=2026-01-01T13:00:00.000Z");
            push(&mut client, &marker);
            for (clock, mentioned) in [("13:00", 0), ("13:01", 1)] {
                let line = format!(
                    "@time=2026-01-01T{clock}:00.000Z;msgid={chat}{clock} \
                     :bob!u@h PRIVMSG {target} :me"
                );
                assert_eq!(added(&push(&mut client, &line)).len(), 1);
                assert_eq!(mentions(&client, chat), Some(mentioned), "{line}");
            }
        }
    }
}

#[test]
fn a_pushed_marker_from_the_future_reads_nothing_that_is_said_later() {
    for saved in [stored(), without_messages(stored())] {
        let mut client = restored(saved);
        push(
            &mut client,
            "MARKREAD #obby timestamp=2026-01-02T13:00:00.000Z",
        );
        let line = "@time=2026-01-01T14:02:00.000Z;msgid=c9 :bob!u@h PRIVMSG #obby :me";
        push(&mut client, line);
        assert_eq!(mentions(&client, "#obby"), Some(1));
    }
}

#[test]
fn a_pushed_marker_counts_whole_when_our_clock_is_a_little_behind() {
    let mut client = restored(without_messages(stored()));
    let heard = push(
        &mut client,
        "MARKREAD bob timestamp=2026-01-01T14:00:30.000Z",
    );
    assert_eq!(heard, marker_moved("bob", AFTERNOON.unix_ms + 30_000));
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
    assert_eq!(added(&heard).iter().filter(|it| it.1.is_said()).count(), 0);
    assert_eq!(replaced(&heard).len(), 1);
    assert_eq!(texts(&client, "bob"), ["before", "psst"]);
    assert!(!texts(&client, "#obby").contains(&"psst".to_string()));
}

#[test]
fn a_push_brings_back_no_conversation_that_we_let_go_of() {
    let mut client = restored(stored());
    client.send(super::letting_go(&client, "bob"), AFTERNOON);
    push(&mut client, "");
    let old = "@time=2026-01-01T12:00:00.000Z;msgid=d1 :bob!u@h PRIVMSG me :before";
    assert_eq!(push(&mut client, old), []);
    let new = "@time=2026-01-01T13:00:00.000Z;msgid=d2 :bob!u@h PRIVMSG me :again";
    assert_eq!(added(&push(&mut client, new)).len(), 1);
}
