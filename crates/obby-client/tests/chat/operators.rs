//! Logging in as an operator, and what only an operator can do.

use super::{NOW, hear, hear_at, registered, written};
use obby_client::{Client, Command, Config, Event, Now, SendFailure};

const LABELS: &str = "message-tags batch labeled-response";
const PASSWORD: &str = "correct horse";

fn log_in(client: &mut Client, name: &str, password: &str) -> Vec<String> {
    let command = Command::LogInAsOperator {
        id: 7,
        name: name.into(),
        password: password.into(),
    };
    assert!(!format!("{command:?}").contains(PASSWORD));
    client.send(command, NOW);
    written(client)
}

fn refused(code: &str, text: &str) -> Event {
    failed(SendFailure::Refused {
        code: code.into(),
        text: text.into(),
    })
}

fn failed(reason: SendFailure) -> Event {
    Event::SendFailed { id: 7, reason }
}

/// How the command with our id ended.
fn ends(events: Vec<Event>) -> Vec<Event> {
    let is_end = |event: &Event| {
        matches!(
            event,
            Event::SendConfirmed { .. } | Event::SendFailed { .. } | Event::CommandRefused { .. }
        )
    };
    events.into_iter().filter(is_end).collect()
}

/// The lines of a reply, in a batch when there are several, as a server with labels sends them.
fn labelled(label: &str, lines: &[&str]) -> Vec<String> {
    if let [line] = lines {
        return vec![format!("@label={label} {line}")];
    }
    let mut reply = vec![format!("@label={label} :s BATCH +r labeled-response")];
    reply.extend(lines.iter().map(|line| format!("@batch=r {line}")));
    reply.push(":s BATCH -r".into());
    reply
}

fn hear_all(client: &mut Client, lines: &[String]) -> Vec<Event> {
    hear(
        client,
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

#[test]
fn a_login_as_operator_ends_with_what_the_server_says() {
    let worked = Event::SendConfirmed { id: 7 };
    let policy = ":s NOTICE me :You need TLS";
    for (reply, end) in [
        (&[":me MODE me :+o", ":s 381 me :Hello"][..], worked.clone()),
        (&[":s 381 me :Hello", policy], worked),
        (
            &[":s 464 me :Wrong", ":s NOTICE me :Logged"],
            refused("464", "Wrong"),
        ),
        (&[":s 491 me :No"], refused("491", "No")),
        (&[":s 461 me OPER :More"], refused("461", "More")),
        (&[":s 400 me OPER :Odd"], refused("400", "Odd")),
        (&[":s FAIL OPER BAD_LOGIN :No"], refused("BAD_LOGIN", "No")),
        (&[policy], refused("NOTICE", "You need TLS")),
        (
            &[policy, ":s NOTICE me :Really"],
            refused("NOTICE", "You need TLS"),
        ),
    ] {
        let mut client = registered(LABELS);
        let line = log_in(&mut client, "root", PASSWORD).concat();
        assert_eq!(line, "@label=l1 OPER root :correct horse");
        let events = hear_all(&mut client, &labelled("l1", reply));
        assert!(!format!("{events:?} {client:?}").contains(PASSWORD));
        assert_eq!(ends(events), [end], "{reply:?}");
        assert_eq!(ends(hear(&mut client, &[":s 381 me :Hello"])), []);
    }
}

#[test]
fn a_server_without_labels_tells_us_how_the_login_as_operator_ended_too() {
    for (line, end) in [
        (":s 381 me :Hello", Event::SendConfirmed { id: 7 }),
        (":s 464 me :Wrong", refused("464", "Wrong")),
        (":s 491 me :No", refused("491", "No")),
        (":s 461 me OPER :More", refused("461", "More")),
        (":s FAIL OPER BAD_LOGIN :No", refused("BAD_LOGIN", "No")),
    ] {
        let mut client = registered("");
        assert_eq!(log_in(&mut client, "root", "key"), ["OPER root key"]);
        let other = [":s 461 me MODE :More", ":s 481 me :No", ":s NOTICE me :Hm"];
        assert_eq!(ends(hear(&mut client, &other)), []);
        assert_eq!(ends(hear(&mut client, &[line])), [end], "{line}");
    }
}

#[test]
fn a_login_as_operator_without_an_answer_fails_after_the_server_answers_what_we_said_later() {
    let mut client = registered("");
    log_in(&mut client, "root", "key");
    let late = Now {
        monotonic_ms: 60_000,
        unix_ms: 0,
    };
    client.tick(late);
    let ping = written(&mut client).concat();
    let token = ping.strip_prefix("PING ").expect("a ping");
    let events = hear_at(&mut client, late, &[&format!(":s PONG s {token}")]);
    assert_eq!(ends(events), [failed(SendFailure::Unanswered)]);
}

#[test]
fn a_login_as_operator_that_cannot_work_never_leaves() {
    let invalid = |argument: &str| SendFailure::Invalid {
        argument: argument.into(),
    };
    for (name, password, reason) in [
        ("two words", "key", invalid("name")),
        ("root\r\nQUIT", "key", invalid("name")),
        ("", "key", invalid("name")),
        ("root", "key\nQUIT", invalid("password")),
        ("root", &"x".repeat(600), SendFailure::TooLong),
    ] {
        let mut client = registered(LABELS);
        assert_eq!(log_in(&mut client, name, password), [] as [&str; 0]);
        assert_eq!(ends(hear(&mut client, &[])), [failed(reason)]);
    }
    let mut client = Client::new(Config::new("me"));
    log_in(&mut client, "root", "key");
    let ended = ends(hear(&mut client, &[]));
    assert_eq!(ended, [failed(SendFailure::Disconnected)]);

    client.handle_connected(false, NOW);
    hear(&mut client, &[":s CAP * LS :", ":s 001 me :Welcome"]);
    written(&mut client);
    assert_eq!(log_in(&mut client, "root", "key"), [] as [&str; 0]);
    let ended = ends(hear(&mut client, &[]));
    assert_eq!(ended, [failed(SendFailure::InsecureLink)]);
}

#[test]
fn nothing_that_waits_for_its_answer_leaves_before_the_server_lets_us_in() {
    let greeting = [
        ":s CAP * LS :labeled-response",
        ":s CAP * ACK :labeled-response",
    ];
    for heard in 0..=greeting.len() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, NOW);
        hear(&mut client, &greeting[..heard]);
        written(&mut client);
        assert_eq!(log_in(&mut client, "root", "key"), [] as [&str; 0]);
        let topic = Command::SetTopic {
            id: Some(7),
            channel: "#obby".into(),
            topic: Some("hello".into()),
        };
        client.send(topic, NOW);
        assert_eq!(written(&mut client), [] as [&str; 0]);
        let ended = ends(hear(&mut client, &[]));
        let early = failed(SendFailure::Disconnected);
        assert_eq!(ended, [early.clone(), early], "{heard}");
    }
}

#[test]
fn an_answer_to_an_oper_line_of_the_host_does_not_end_the_login_as_operator() {
    let mut client = registered(LABELS);
    log_in(&mut client, "root", PASSWORD);
    let raw = [
        ":s 464 me :Wrong",
        ":s FAIL OPER BAD_LOGIN :No",
        ":s 381 me :Hello",
    ];
    assert_eq!(ends(hear(&mut client, &raw)), []);
    let ours = ["@label=l1 :s 491 me :No"];
    assert_eq!(ends(hear(&mut client, &ours)), [refused("491", "No")]);
}

#[cfg(feature = "obby")]
mod bots {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use obby_client::{BotChange, BotStatus};

    use super::*;

    const BOTS: &str = "message-tags batch labeled-response obby.world/channel-bots";

    fn manage(client: &mut Client, change: BotChange) -> Vec<String> {
        let nick = "helper".into();
        client.send(
            Command::ManageBot {
                id: 7,
                nick,
                change,
            },
            NOW,
        );
        written(client)
    }

    fn announcement(event: &str, status: &str) -> String {
        let json = format!(r#"{{"event":"{event}","nick":"helper","status":"{status}"}}"#);
        let payload = STANDARD.encode(json);
        format!("@obby.world/bot-info={payload} :s TAGMSG me")
    }

    /// An operator who sees a bot that waits for an approval.
    fn operator() -> Client {
        let mut client = registered(BOTS);
        hear(
            &mut client,
            &[":me MODE me :+o", &announcement("add", "pending")],
        );
        client
    }

    #[test]
    fn what_an_operator_does_with_a_bot_ends_after_the_server_says_what_it_is_now() {
        for (change, verb, event, status) in [
            (BotChange::Approve, "APPROVE", "update", BotStatus::Active),
            (
                BotChange::Suspend,
                "SUSPEND",
                "update",
                BotStatus::Suspended,
            ),
            (
                BotChange::Unsuspend,
                "UNSUSPEND",
                "update",
                BotStatus::Active,
            ),
            (BotChange::Delete, "DELETE", "remove", BotStatus::Deleted),
        ] {
            let mut client = operator();
            let line = manage(&mut client, change).concat();
            assert_eq!(line, format!("@label=l1 PUSHBOT {verb} helper"));
            let info = announcement(event, &format!("{status:?}").to_lowercase());
            let info = info.replace("@obby", "@batch=r;obby");
            let reply = [
                "@label=l1 :s BATCH +r labeled-response",
                "@batch=r :s NOTICE me :Bot helper status: pending -> other",
                &info,
                ":s BATCH -r",
            ];
            let events = hear(&mut client, &reply);
            let nick = "helper".into();
            let done = [Event::BotsChanged { nick }, Event::SendConfirmed { id: 7 }];
            assert!(events.ends_with(&done), "{events:?}");
            let bots = client.state().bots;
            let left = bots.first().and_then(|bot| bot.status);
            assert_eq!(left, (change != BotChange::Delete).then_some(status));
        }
    }

    #[test]
    fn what_an_operator_may_not_do_with_a_bot_ends_with_what_the_server_says() {
        let unknown = ":s NOTICE me :No such bot: helper";
        for (line, end) in [
            (":s 481 me :No", refused("481", "No")),
            (unknown, refused("NOTICE", "No such bot: helper")),
        ] {
            let mut client = operator();
            manage(&mut client, BotChange::Approve);
            let events = hear_all(&mut client, &labelled("l1", &[line]));
            assert_eq!(ends(events), [end]);
        }
        let missing = |capability: &str| SendFailure::MissingCapability {
            capability: capability.into(),
        };
        for (caps, reason) in [
            (LABELS, missing("obby.world/channel-bots")),
            ("obby.world/channel-bots", missing("labeled-response")),
        ] {
            let mut client = registered(caps);
            assert_eq!(manage(&mut client, BotChange::Delete), [] as [&str; 0]);
            assert_eq!(hear(&mut client, &[]), [failed(reason)]);
        }
    }
}
