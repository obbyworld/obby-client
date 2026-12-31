//! Our own reactions and deletions, on servers that repeat them to us and on ones that do not.

use super::{NOW, hear, registered, written};
use obby_client::{Client, Command, Event, MessageEdit, ModelChange};

const CAPS: &str = "message-tags draft/message-redaction";

fn connected(more_caps: &str) -> Client {
    let mut client = registered(&format!("{CAPS} {more_caps}"));
    hear(
        &mut client,
        &[
            ":s 005 me CHANTYPES=# CASEMAPPING=ascii :are supported",
            ":me!u@h JOIN #obby",
            "@msgid=m1 :alice!u@h PRIVMSG #obby :hi",
        ],
    );
    written(&mut client);
    client
}

fn react(msgid: &str) -> Command {
    Command::AddReaction {
        target: "#obby".into(),
        msgid: msgid.into(),
        emoji: "👍".into(),
    }
}

fn unreact(msgid: &str) -> Command {
    Command::RemoveReaction {
        target: "#obby".into(),
        msgid: msgid.into(),
        emoji: "👍".into(),
    }
}

fn delete(msgid: &str) -> Command {
    Command::RedactMessage {
        target: "#obby".into(),
        msgid: msgid.into(),
        reason: Some("oops".into()),
    }
}

fn edits(events: &[Event]) -> Vec<(&str, &MessageEdit)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ModelChanged {
                change: ModelChange::MessageEdited { msgid, edit, .. },
            } => Some((msgid.as_str(), edit)),
            _ => None,
        })
        .collect()
}

/// The answer to every `PING` among these lines.
fn pongs(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("PING "))
        .map(|token| format!(":s PONG s {token}"))
        .collect()
}

fn answer(client: &mut Client, lines: &[String]) -> Vec<Event> {
    hear(
        client,
        &pongs(lines).iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

#[test]
fn what_we_do_to_a_message_shows_once_the_server_took_it() {
    let mut client = connected("");
    let by = || "me".to_string();
    let emoji = || "👍".to_string();
    for (command, edit) in [
        (
            react("m1"),
            MessageEdit::React {
                by: by(),
                emoji: emoji(),
                username: None,
                host: None,
            },
        ),
        (
            unreact("m1"),
            MessageEdit::Unreact {
                by: by(),
                emoji: emoji(),
            },
        ),
        (
            delete("m1"),
            MessageEdit::Redact {
                by: by(),
                reason: Some("oops".into()),
            },
        ),
    ] {
        client.send(command, NOW);
        assert_eq!(edits(&hear(&mut client, &[])), []);
        let lines = written(&mut client);
        assert_eq!(edits(&answer(&mut client, &lines)), [("m1", &edit)]);
    }
}

#[test]
fn a_server_that_labels_its_answers_needs_no_ping() {
    let mut client = connected("batch labeled-response");
    client.send(react("m1"), NOW);
    let lines = written(&mut client);
    let [line] = lines.as_slice() else {
        panic!("{lines:?}")
    };
    let label = line.split_once("label=").unwrap().1;
    let label = label.split([';', ' ']).next().unwrap();
    let events = hear(&mut client, &[&format!("@label={label} :s ACK")]);
    assert_eq!(edits(&events).len(), 1);
}

#[test]
fn what_the_server_repeats_to_us_counts_once() {
    let tagmsg =
        |tag: &str, msgid: &str| format!("@{tag}=👍;+draft/reply={msgid} :me!u@h TAGMSG #obby");
    for caps in ["", "echo-message", "batch labeled-response"] {
        for msgid in ["m1", "one-we-do-not-hold"] {
            for (command, echo) in [
                (react(msgid), tagmsg("+draft/react", msgid)),
                (delete(msgid), format!(":me!u@h REDACT #obby {msgid} :oops")),
            ] {
                let mut client = connected(caps);
                client.send(command, NOW);
                let lines = written(&mut client);
                assert_eq!(
                    edits(&hear(&mut client, &[&echo])).len(),
                    1,
                    "{caps} {echo}"
                );
                assert_eq!(edits(&answer(&mut client, &lines)), [], "{caps} {echo}");
            }
        }
    }
}

#[test]
fn a_reaction_from_our_other_session_is_no_answer_to_ours() {
    let mut client = connected("");
    client.send(react("m1"), NOW);
    let lines = written(&mut client);
    let other = "@+draft/react=🎉;+draft/reply=m1 :me!u@h TAGMSG #obby";
    assert_eq!(edits(&hear(&mut client, &[other])).len(), 1);
    assert_eq!(edits(&answer(&mut client, &lines)).len(), 1);
}

#[test]
fn a_deletion_the_server_refuses_leaves_the_message_alone() {
    let mut client = connected("");
    client.send(delete("m1"), NOW);
    let lines = written(&mut client);
    let refusal = ":s FAIL REDACT REDACT_FORBIDDEN #obby m1 :You may not delete this";
    let events = hear(&mut client, &[refusal]);
    assert!(
        matches!(events.as_slice(), [Event::ServerReply { code, .. }] if code == "REDACT_FORBIDDEN"),
        "{events:?}"
    );
    assert_eq!(answer(&mut client, &lines), []);
    assert_eq!(client.messages("#obby", None, 9)[0].redacted, None);
}

#[test]
fn an_edit_the_link_took_with_it_says_nothing_about_a_message() {
    let mut client = connected("");
    client.send(delete("m1"), NOW);
    written(&mut client);
    client.handle_disconnected();
    let events = hear(&mut client, &[]);
    assert_eq!(edits(&events), []);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::SendFailed { .. }))
    );
}

#[test]
fn a_reaction_says_where_the_person_is_from() {
    let mut client = connected("");
    let line = "@+draft/react=x;+draft/reply=m1 :eve!e@spam.example TAGMSG #obby";
    let reaction = MessageEdit::React {
        by: "eve".into(),
        emoji: "x".into(),
        username: Some("e".into()),
        host: Some("spam.example".into()),
    };
    assert_eq!(edits(&hear(&mut client, &[line])), [("m1", &reaction)]);
}
