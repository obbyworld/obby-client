//! What a server lets us do with messages, and that we refuse the rest.

use super::{NOW, hear, registered, written};
use obby_client::{
    Abilities, Client, Command, Event, Refusal, SendFailure, SendOptions, TypingState,
};

const CAPS: &str = "message-tags draft/message-redaction";

const EVERYTHING: Abilities = Abilities {
    reply: true,
    react: true,
    unreact: true,
    delete: true,
};

fn on_server_denying(tags: &str) -> Client {
    let mut client = registered(CAPS);
    let isupport = format!(":s 005 me CHANTYPES=# CLIENTTAGDENY={tags} :are supported");
    hear(&mut client, &[&isupport, ":me!u@h JOIN #obby"]);
    written(&mut client);
    client
}

/// One command for each ability, in the order of the struct.
fn uses() -> [Command; 4] {
    let (target, msgid, emoji) = ("#obby".to_string(), "m1".to_string(), "👍".to_string());
    [
        Command::Send {
            id: 1,
            target: target.clone(),
            text: "hi".into(),
            options: SendOptions {
                reply_to: Some(msgid.clone()),
                ..SendOptions::default()
            },
        },
        Command::AddReaction {
            target: target.clone(),
            msgid: msgid.clone(),
            emoji: emoji.clone(),
        },
        Command::RemoveReaction {
            target: target.clone(),
            msgid: msgid.clone(),
            emoji,
        },
        Command::RedactMessage {
            target,
            msgid,
            reason: None,
        },
    ]
}

fn as_list(can: Abilities) -> [bool; 4] {
    [can.reply, can.react, can.unreact, can.delete]
}

#[test]
fn the_server_says_which_tags_it_lets_through() {
    let nothing_tagged = Abilities {
        delete: true,
        ..Abilities::default()
    };
    for (denied, expected) in [
        ("", EVERYTHING),
        ("draft/other", EVERYTHING),
        ("-draft/react", EVERYTHING),
        ("*", nothing_tagged),
        (
            "*,-draft/reply",
            Abilities {
                reply: true,
                ..nothing_tagged
            },
        ),
        (
            "*,-draft/reply,-draft/react",
            Abilities {
                unreact: false,
                ..EVERYTHING
            },
        ),
        (
            "draft/react",
            Abilities {
                react: false,
                ..EVERYTHING
            },
        ),
        (
            "draft/other,draft/reply",
            Abilities {
                delete: true,
                ..Abilities::default()
            },
        ),
    ] {
        assert_eq!(
            on_server_denying(denied).state().can,
            expected,
            "{denied:?}"
        );
    }
}

#[test]
fn nothing_is_offered_without_the_capabilities_it_needs() {
    let nothing = Abilities::default();
    let mut client = Client::new(obby_client::Config::new("me"));
    assert_eq!(client.state().can, nothing);
    assert_eq!(registered("server-time").state().can, nothing);

    client = registered(CAPS);
    assert_eq!(client.state().can, EVERYTHING);
    client.handle_disconnected();
    assert_eq!(client.state().can, nothing);
}

#[test]
fn a_command_goes_out_exactly_when_the_state_offers_it() {
    for denied in ["", "*", "*,-draft/reply", "draft/unreact", "draft/reply"] {
        let offered = as_list(on_server_denying(denied).state().can);
        let sent = uses().map(|command| {
            let mut client = on_server_denying(denied);
            client.send(command, NOW);
            !written(&mut client).is_empty()
        });
        assert_eq!(sent, offered, "{denied:?}");
    }
}

#[test]
fn a_refusal_names_the_tag_the_server_drops() {
    let mut client = on_server_denying("*,-draft/reply,-draft/react");
    let [_, _, unreact, _] = uses();
    client.send(unreact, NOW);
    assert_eq!(
        hear(&mut client, &[]),
        [Event::CommandRefused {
            command: "remove_reaction".into(),
            reason: Refusal::NotOffered {
                capability: "+draft/unreact".into()
            }
        }]
    );

    let mut client = on_server_denying("draft/reply");
    let [reply, ..] = uses();
    client.send(reply, NOW);
    assert_eq!(
        hear(&mut client, &[]),
        [Event::SendFailed {
            id: 1,
            reason: SendFailure::MissingCapability {
                capability: "+draft/reply".into()
            }
        }]
    );
}

#[test]
fn what_we_may_do_on_one_connection_says_nothing_about_the_next() {
    let mut client = registered(CAPS);
    hear(
        &mut client,
        &[":me!u@h MODE me :+oi", ":s CMDSLIST +KILL +OPER"],
    );
    assert_eq!(client.state().me.modes, "oi");
    #[cfg(feature = "obby")]
    assert_eq!(client.state().commands, ["KILL", "OPER"]);
    client.handle_disconnected();
    assert_eq!(client.state().me.modes, "");
    #[cfg(feature = "obby")]
    assert_eq!(client.state().commands, [] as [&str; 0]);
}

#[test]
fn a_typing_notice_the_server_would_drop_is_worth_no_error() {
    for (denied, lines) in [("*", 0), ("*,-typing", 1)] {
        let mut client = on_server_denying(denied);
        client.send(
            Command::SetTyping {
                target: "#obby".into(),
                state: TypingState::Active,
            },
            NOW,
        );
        assert_eq!(hear(&mut client, &[]), []);
        assert_eq!(written(&mut client).len(), lines, "{denied:?}");
    }
}
