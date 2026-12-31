//! What the server lets us do with messages.

use super::Client;
use crate::command::Command;

/// What ties an answer to its command.
pub(super) const LABELS: &str = "labeled-response";
const REPLY: &[&str] = &["+draft/reply"];
pub(super) const REACT: &[&str] = &["+draft/react", "+draft/reply"];
pub(super) const UNREACT: &[&str] = &["+draft/unreact", "+draft/reply"];
pub(super) const TYPING: &[&str] = &["+typing"];

/// What we can do with messages on this server, so a host offers only what works.
///
/// The server decides with its capabilities and `CLIENTTAGDENY`, so read it again after
/// [`Event::CapabilitiesAcknowledged`](super::Event::CapabilitiesAcknowledged) and
/// [`Event::IsupportToken`](super::Event::IsupportToken). Everything is false while we are
/// disconnected. A typing notice needs no check, since the command does nothing where the server
/// drops it. A reply, a reaction and a deletion also need the `msgid` of their message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Abilities {
    /// Say which message ours answers.
    pub reply: bool,
    /// React to a message.
    pub react: bool,
    /// Take a reaction back.
    pub unreact: bool,
    /// Delete a message.
    pub delete: bool,
}

impl Client {
    pub(super) fn abilities(&self) -> Abilities {
        let carries = |tags: &[&str]| self.missing_for(tags.iter().copied()).is_none();
        Abilities {
            reply: carries(REPLY),
            react: carries(REACT),
            unreact: carries(UNREACT),
            delete: self.caps.has("draft/message-redaction"),
        }
    }

    /// The first thing that keeps these client tags from arriving: the capability we lack, or a
    /// tag that the server drops.
    pub(super) fn missing_for<'a>(
        &self,
        tags: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        let mut tags = tags.into_iter().peekable();
        if tags.peek().is_some() && !self.caps.has("message-tags") {
            return Some("message-tags");
        }
        tags.find(|tag| self.is_tag_denied(tag))
    }

    /// `CLIENTTAGDENY` names tags without their `+`, and in `*,-name` the second part is an
    /// exception to the first.
    pub(super) fn is_tag_denied(&self, tag: &str) -> bool {
        let name = tag.trim_start_matches('+');
        let list = self.isupport.get("CLIENTTAGDENY").flatten().unwrap_or("");
        let is_excepted = |entry: &str| entry.strip_prefix('-') == Some(name);
        list.split(',').any(|entry| entry == "*" || entry == name)
            && !list.split(',').any(is_excepted)
    }
}

/// The client tags a command consists of.
pub(super) fn needed_tags(command: &Command) -> &'static [&'static str] {
    match command {
        Command::AddReaction { .. } => REACT,
        Command::RemoveReaction { .. } => UNREACT,
        #[cfg(feature = "obby")]
        Command::RunBotCommand { .. } => &[crate::extensions::BOT_COMMAND_TAG],
        _ => &[],
    }
}
