//! A message a host stored long ago still loads.
#![cfg(feature = "serde")]

use obby_client::{ChatMessage, MessageKind};

#[test]
fn a_message_stored_by_an_older_version_still_loads() {
    let stored = include_str!("stored/messages-0.4.1.json");
    let messages: Vec<ChatMessage> = serde_json::from_str(stored).unwrap();
    assert_eq!(messages[0].text, "hello");
    assert_eq!(messages[0].reactions["👍"], ["bob"]);
    assert!(messages[0].redacted, "a deleted message stays deleted");
    assert!(messages[0].redaction.is_none());
    assert!(messages[0].tags.is_empty());
    assert!(!messages[0].mentions_me);
    assert_eq!(messages[1].kind, MessageKind::Tagmsg);
}
