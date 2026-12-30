//! What a binding reads from a host, as JSON.

use obby_client::{Command, Config};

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
                "context":null,"tags":null,"file":null}"#,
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
