//! Letting go of a private conversation, and what brings it back.

use super::{NOW, hear, hear_at, letting_go, register, registered, written};
use obby_client::{
    Client, Command, Event, HistoryRange, ModelChange, Now, SendFailure, SendOptions,
};

const CAPS: &str = "server-time message-tags batch draft/chathistory";
const LABELS: &str = "message-tags batch echo-message labeled-response";

fn with_bob(caps: &str) -> Client {
    let mut client = registered(caps);
    let lines = [
        ":s BATCH +t draft/chathistory-targets",
        ":s BATCH -t",
        "@time=2026-01-01T12:00:00.000Z;msgid=old :bob!u@h PRIVMSG me :hello",
    ];
    hear(&mut client, &lines);
    written(&mut client);
    client
}

fn forget(client: &mut Client, nick: &str) -> Vec<Event> {
    client.send(letting_go(client, nick), NOW);
    assert_eq!(written(client), [] as [&str; 0]);
    hear(client, &[])
}

fn say(client: &mut Client, id: u64) {
    say_at(client, id, NOW);
}

fn say_at(client: &mut Client, id: u64, now: Now) {
    let say = Command::Send {
        id,
        target: "bob".into(),
        text: "bye".into(),
        options: SendOptions::default(),
    };
    client.send(say, now);
}

fn chats(client: &Client) -> Vec<String> {
    let chats = client.targets().into_iter();
    chats.map(|target| target.name).collect()
}

fn page(client: &mut Client, times: &[&str]) -> Vec<Event> {
    let said = times
        .iter()
        .map(|time| format!("@batch=h;time=2026-01-01T{time}:00.000Z :bob!u@h PRIVMSG me :{time}"));
    let mut lines = vec![":s BATCH +h chathistory bob".to_string()];
    lines.extend(said);
    lines.push(":s BATCH -h".to_string());
    let lines: Vec<_> = lines.iter().map(String::as_str).collect();
    hear(client, &lines)
}

#[test]
fn a_conversation_goes_with_its_messages_until_somebody_writes_again() {
    let mut client = with_bob("message-tags");
    let gone = Event::ModelChanged {
        change: ModelChange::ConversationForgotten { nick: "bob".into() },
    };
    assert_eq!(forget(&mut client, "BOB"), [gone]);
    assert_eq!(chats(&client), [] as [&str; 0]);
    assert_eq!(client.person("bob"), None);
    assert_eq!(forget(&mut client, "bob"), []);

    hear(&mut client, &[":bob!u@h NICK rob", ":rob!u@h AWAY :lunch"]);
    assert_eq!(chats(&client), [] as [&str; 0]);

    hear(&mut client, &[":rob!u@h PRIVMSG me :me again"]);
    assert_eq!(chats(&client), ["rob"]);
    assert_eq!(client.messages("rob", None, 9).len(), 1);
}

#[test]
fn a_message_the_reader_did_not_see_keeps_the_conversation() {
    let mut client = with_bob("message-tags echo-message server-time");
    let seen = letting_go(&client, "bob");
    let nothing_seen = Command::ForgetConversation {
        nick: "bob".into(),
        newest: None,
    };
    say(&mut client, 1);
    let same_moment = "@time=2026-01-01T12:00:00.000Z;msgid=new :bob!u@h PRIVMSG me :wait";
    hear(&mut client, &[same_moment]);
    for command in [seen, nothing_seen] {
        client.send(command, NOW);
        assert_eq!(hear(&mut client, &[]), []);
    }
    hear(&mut client, &[":me!u@h PRIVMSG bob :bye"]);
    written(&mut client);
    assert_eq!(client.messages("bob", None, 9).len(), 3);
    assert_eq!(forget(&mut client, "bob").len(), 1);
}

#[test]
fn a_conversation_goes_while_we_are_not_connected_too() {
    let mut client = with_bob("message-tags");
    client.handle_disconnected();
    hear(&mut client, &[]);
    assert_eq!(forget(&mut client, "bob").len(), 1);
    assert_eq!(chats(&client), [] as [&str; 0]);
}

#[test]
fn a_message_on_its_way_ends_as_ever_and_does_not_bring_the_conversation_back() {
    let echo = "@label=L :me!u@h PRIVMSG bob :bye";
    let refusal = "@label=L :s 404 me bob :No";
    let refused = SendFailure::Refused {
        code: "404".into(),
        text: "No".into(),
    };
    let failed = Event::SendFailed {
        id: 7,
        reason: refused,
    };
    let confirmed = Event::SendConfirmed { id: 7 };
    for (caps, answer, end) in [
        (LABELS, echo, &confirmed),
        (LABELS, refusal, &failed),
        ("echo-message", ":me!u@h PRIVMSG bob :bye", &confirmed),
        (
            "message-tags labeled-response batch",
            "@label=L :s ACK",
            &confirmed,
        ),
        ("message-tags", ":s PONG s :obby-sent-0-1", &confirmed),
        ("message-tags", ":s 404 me bob :No", &failed),
    ] {
        let mut client = with_bob(caps);
        say(&mut client, 7);
        let line = written(&mut client).concat();
        assert!(line.contains("PRIVMSG bob bye"), "{caps}");
        let label = line
            .strip_prefix("@label=")
            .and_then(|rest| rest.split_once(' '));
        let label = label.map_or("", |(label, _)| label);
        let answer = answer.replace("label=L", &format!("label={label}"));
        forget(&mut client, "bob");
        assert_eq!(
            hear(&mut client, &[&answer]).as_slice(),
            core::slice::from_ref(end),
            "{caps}"
        );
        assert_eq!(chats(&client), [] as [&str; 0], "{caps}");
    }
}

#[test]
fn what_we_say_after_that_is_a_new_conversation() {
    let mut client = with_bob("echo-message");
    say(&mut client, 1);
    written(&mut client);
    forget(&mut client, "bob");
    say(&mut client, 2);
    let echo = ":me!u@h PRIVMSG bob :bye";
    assert_eq!(hear(&mut client, &[echo]), [Event::SendConfirmed { id: 1 }]);
    assert_eq!(chats(&client), [] as [&str; 0]);
    hear(&mut client, &[echo]);
    assert_eq!(client.messages("bob", None, 9).len(), 1);
}

#[test]
fn history_brings_back_what_is_new_and_nothing_we_let_go_of() {
    let mut client = with_bob(CAPS);
    forget(&mut client, "bob");
    client.handle_disconnected();
    register(&mut client, CAPS);
    let asked = written(&mut client);
    let since = "CHATHISTORY TARGETS timestamp=2026-01-01T11:59:59.989Z ";
    assert!(
        asked.iter().any(|line| line.starts_with(since)),
        "{asked:?}"
    );

    let targets = [
        ":s BATCH +t draft/chathistory-targets",
        "@batch=t :s CHATHISTORY TARGETS bob 2026-01-01T12:00:00.000Z",
        ":s BATCH -t",
    ];
    hear(&mut client, &targets);
    assert_eq!(written(&mut client).len(), 1);
    page(&mut client, &["12:00"]);
    assert_eq!(chats(&client), [] as [&str; 0]);

    page(&mut client, &["12:00", "12:05"]);
    assert_eq!(chats(&client), ["bob"]);
    let held = client.messages("bob", None, 9);
    let held: Vec<_> = held.iter().map(|message| message.text.as_str()).collect();
    assert_eq!(held, ["12:05"]);
}

#[test]
fn a_page_brings_it_back_only_when_the_host_asks_after_that() {
    let ask = |client: &mut Client| {
        let page = Command::History {
            id: 3,
            target: "bob".into(),
            range: HistoryRange::Latest,
            limit: 50,
        };
        client.send(page, NOW);
        written(client);
    };
    let is_whole = |events: &[Event]| {
        events.iter().any(|event| {
            matches!(event, Event::HistoryPage { id: Some(3), messages, .. } if messages.len() == 1)
        })
    };
    let mut client = with_bob(CAPS);
    ask(&mut client);
    forget(&mut client, "bob");
    assert!(is_whole(&page(&mut client, &["12:00"])));
    assert_eq!(chats(&client), [] as [&str; 0]);

    ask(&mut client);
    assert!(is_whole(&page(&mut client, &["12:00"])));
    assert_eq!(chats(&client), ["bob"]);
}

const AT_NOON: u64 = 1_767_268_800_000;

/// A client that comes back, hears that the server has something from bob, and gets it.
fn come_back(client: &mut Client, caps: &str, bob: &str, said: &[(&str, &str)]) {
    client.handle_disconnected();
    register(client, caps);
    let last = said.last().map_or("12:00", |(time, _)| time);
    let listed = format!("@batch=t :s CHATHISTORY TARGETS {bob} 2026-01-01T{last}:00.000Z");
    let mut lines = vec![
        ":s BATCH +t draft/chathistory-targets".to_string(),
        listed,
        ":s BATCH -t".to_string(),
        format!(":s BATCH +h chathistory {bob}"),
    ];
    for (time, line) in said {
        lines.push(format!("@batch=h;time=2026-01-01T{time}:00.000Z {line}"));
    }
    lines.push(":s BATCH -h".to_string());
    let lines: Vec<_> = lines.iter().map(String::as_str).collect();
    hear(client, &lines);
}

#[test]
fn what_we_said_before_we_let_go_never_brings_it_back() {
    let ours = ":me!u@h PRIVMSG bob :bye";
    let caps = format!("{CAPS} echo-message");
    let answers = [
        Some("@time=2026-01-01T12:05:00.000Z :me!u@h PRIVMSG bob :bye"),
        None,
    ];
    for answer in answers {
        for mut client in [with_bob(&caps), registered(&caps)] {
            let at_five = Now {
                monotonic_ms: 0,
                unix_ms: AT_NOON + if answer.is_some() { 0 } else { 5 * 60_000 },
            };
            say_at(&mut client, 7, at_five);
            assert_eq!(written(&mut client).len(), 1);
            client.send(letting_go(&client, "bob"), at_five);
            hear_at(&mut client, at_five, answer.as_slice());

            come_back(&mut client, &caps, "bob", &[("12:05", ours)]);
            assert_eq!(chats(&client), [] as [&str; 0], "{answer:?}");
            let bob = ":bob!u@h PRIVMSG me :still there?";
            come_back(
                &mut client,
                &caps,
                "bob",
                &[("12:05", ours), ("12:06", bob)],
            );
            assert_eq!(client.messages("bob", None, 9).len(), 1, "{answer:?}");
        }
    }
}

#[test]
fn a_part_that_leaves_after_we_let_go_never_brings_it_back() {
    let mut client = with_bob(CAPS);
    (0..40).for_each(|id| say(&mut client, id));
    assert!(written(&mut client).len() < 40);
    client.send(letting_go(&client, "bob"), NOW);
    let later = Now {
        monotonic_ms: 60_000,
        unix_ms: AT_NOON + 5 * 60_000,
    };
    client.tick(later);
    assert_ne!(written(&mut client), [] as [&str; 0]);

    let ours = ":me!u@h PRIVMSG bob :bye";
    come_back(&mut client, CAPS, "bob", &[("12:05", ours)]);
    assert_eq!(chats(&client), [] as [&str; 0]);
}

#[test]
fn a_conversation_stays_forgotten_under_the_next_nick_and_the_next_casemapping() {
    let old = ":bob[]!u@h PRIVMSG me :hello";
    let mut client = with_bob(CAPS);
    forget(&mut client, "bob");
    hear(&mut client, &[":bob!u@h NICK bob[]"]);
    come_back(&mut client, CAPS, "bob[]", &[("12:00", old)]);
    assert_eq!(chats(&client), [] as [&str; 0]);

    hear(&mut client, &[":s 005 me CASEMAPPING=ascii :are supported"]);
    come_back(&mut client, CAPS, "bob[]", &[("12:00", old)]);
    assert_eq!(chats(&client), [] as [&str; 0]);
}

#[test]
fn of_too_many_forgotten_conversations_the_oldest_come_back_first() {
    let mut client = registered(CAPS);
    for number in 0..1_001 {
        let nick = format!("n{}", 2_000 - number);
        let (minute, second) = (number / 60, number % 60);
        let line = format!(
            "@time=2026-01-01T11:{minute:02}:{second:02}.000Z :{nick}!u@h PRIVMSG me :hello"
        );
        hear(&mut client, &[&line]);
        client.send(letting_go(&client, &nick), NOW);
    }
    hear(&mut client, &[]);
    for (nick, time, is_back) in [("n1001", "11:16", false), ("n2000", "11:00", true)] {
        let line = format!(":{nick}!u@h PRIVMSG me :hello");
        come_back(&mut client, CAPS, nick, &[(time, &line)]);
        assert_eq!(!chats(&client).is_empty(), is_back, "{nick}");
    }
}
