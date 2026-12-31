//! What a binding reads from a host, as JSON.

use obby_client::{Client, Command, Config, Event, Now, Refusal, SavedTarget, from_json};

#[test]
fn an_optional_field_may_be_left_out_or_null() {
    for (short, long) in [
        (
            r##"{"type":"join","channel":"#obby"}"##,
            r##"{"type":"join","channel":"#obby","key":null}"##,
        ),
        (
            r#"{"type":"send","id":1,"target":"bob","text":"hi"}"#,
            r#"{"type":"send","id":1,"target":"bob","text":"hi","kind":null,"reply_to":null,
                "context":null,"tags":null,"encrypted_only":null}"#,
        ),
        #[cfg(feature = "e2ee")]
        (
            r#"{"type":"send","id":1,"target":"bob","text":"hi"}"#,
            r#"{"type":"send","id":1,"target":"bob","text":"hi","file":null}"#,
        ),
    ] {
        let short: Command = serde_json::from_str(short).expect(short);
        assert_eq!(short, serde_json::from_str(long).expect(long));
    }
    let short: Config = serde_json::from_str(r#"{"nick":"me"}"#).expect("a nick is enough");
    let long: Config = serde_json::from_str(
        r#"{"nick":"me","username":null,"realname":null,"password":null,"sasl":null,
            "register":null,"bouncer_network":null,"allow_insecure_login":null,
            "retention":null,"alt_nicks":null}"#,
    )
    .expect("every other field may be null");
    assert_eq!(short.retention, long.retention);
    assert!(long.retention > 0);
}

/// Why this does not read.
fn why<T: serde::de::DeserializeOwned>(json: &str) -> String {
    from_json::<T>(json)
        .err()
        .map_or_else(String::new, |error| {
            assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
            error.to_string()
        })
}

fn wrong(place: &str) -> String {
    format!("the field `{place}` holds a value we cannot read")
}

#[test]
fn an_error_names_the_field_and_never_quotes_a_value() {
    for (json, place) in [
        (r#"{"type":"hunter2"}"#, "type"),
        (
            r#"{"type":"part","channel":"hunter2","reason":5}"#,
            "reason",
        ),
        (r#"{"type":"part","channel":["hunter2"]}"#, "channel"),
        (
            r##"{"type":"kick","channel":"#a","nick":7,"reason":"hunter2"}"##,
            "nick",
        ),
        (
            r#"{"type":"send","id":1,"target":"bob","text":"hi","kind":"hunter2"}"#,
            "kind",
        ),
        (
            r#"{"type":"send","id":"hunter2","target":"bob","text":"hi"}"#,
            "id",
        ),
        (
            r#"{"type":"register","registration":{"password":["hunter2"]}}"#,
            "registration.password",
        ),
        (
            r#"{"type":"watch_nicks","nicks":["bob",{"a":"hunter2"},"amy"]}"#,
            "nicks.1",
        ),
    ] {
        assert_eq!(why::<Command>(json), wrong(place), "{json}");
    }
    assert_eq!(
        why::<Command>(r#"{"type":"part"}"#),
        "the field `channel` is missing"
    );
    assert_eq!(why::<Command>("hunter2"), "this is not JSON");
    assert_eq!(
        why::<Command>(r#""hunter2""#),
        "this has another shape than we expect"
    );
}

#[test]
fn a_stored_chat_that_does_not_read_keeps_its_key_to_itself() {
    let chat = |topic: &str| {
        format!(
            r##"{{"name":"#a","is_channel":true,"key":"hunter2","topic":{topic},
                "read_marker":{{"type":"not_told"}},"messages":[]}}"##
        )
    };
    let json = format!("[{},{}]", chat("null"), chat("5"));
    assert_eq!(why::<Vec<SavedTarget>>(&json), wrong("1.topic"));
    let json = chat("null").replace(r#""hunter2""#, r#"["hunter2"]"#);
    assert_eq!(why::<SavedTarget>(&json), wrong("key"));
}

#[test]
fn a_setting_we_do_not_have_is_an_error() {
    for (json, field) in [
        (
            r#"{"nick":"me","allow_insecure_logn":true}"#,
            "allow_insecure_logn",
        ),
        (
            r#"{"nick":"me","register":{"password":"hunter2","mail":"a"}}"#,
            "mail",
        ),
        (
            r#"{"nick":"me","sasl":{"type":"bearer","token":"hunter2","kind":"jwt","name":"a"}}"#,
            "name",
        ),
    ] {
        assert_eq!(why::<Config>(json), format!("there is no field `{field}`"));
    }
}

#[test]
fn a_field_that_a_message_does_not_have_is_an_error() {
    for (rest, field) in [
        (r#""options":{"encrypted_only":true}"#, "options"),
        (r#""encryptedOnly":true"#, "encryptedOnly"),
    ] {
        let json = format!(r#"{{"type":"send","id":1,"target":"bob","text":"hunter2",{rest}}}"#);
        assert_eq!(
            why::<Command>(&json),
            format!("there is no field `{field}`")
        );
    }
    let known = r#"{"type":"send","id":1,"target":"bob","text":"hi","encrypted_only":true}"#;
    let Ok(Command::Send { options, .. }) = from_json(known) else {
        panic!("every field is known");
    };
    assert!(options.encrypted_only);
}

#[test]
fn nobody_connects_without_a_nick() {
    assert_eq!(why::<Config>("{}"), "the field `nick` is missing");
    for nick in ["", "a b", ":a"] {
        assert_eq!(
            why::<Config>(&format!(r#"{{"nick":"{nick}"}}"#)),
            wrong("nick")
        );

        let mut client = Client::new(Config::new(nick));
        let now = Now {
            monotonic_ms: 0,
            unix_ms: 0,
        };
        client.handle_connected(true, now);
        let refused = Event::CommandRefused {
            command: "set_nick".into(),
            reason: Refusal::Invalid {
                argument: "nick".into(),
            },
        };
        assert_eq!(client.poll_event(), Some(refused));
        assert_eq!(client.poll_event(), Some(Event::LinkDead));
        assert_eq!(client.poll_transmit(), None);
    }
}
