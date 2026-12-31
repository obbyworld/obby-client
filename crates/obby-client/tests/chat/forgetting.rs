//! Letting go of a private conversation, and what brings it back.

use super::{NOW, hear, register, registered, written};
use obby_client::{Client, Command, Event, HistoryRange, ModelChange, SendFailure, SendOptions};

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
    client.send(Command::ForgetConversation { nick: nick.into() }, NOW);
    assert_eq!(written(client), [] as [&str; 0]);
    hear(client, &[])
}

fn say(client: &mut Client, id: u64) {
    let say = Command::Send {
        id,
        target: "bob".into(),
        text: "bye".into(),
        options: SendOptions::default(),
    };
    client.send(say, NOW);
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
