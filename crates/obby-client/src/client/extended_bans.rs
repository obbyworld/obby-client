//! The kinds of bans a server has beside a mask, and how it writes them.

use alloc::string::String;

use obby_proto::Isupport;

/// What to put in front of a mask on the list `b`, for a ban that does something else than keep
/// somebody out for good.
///
/// Set it with [`Command::SetMode`](crate::Command::SetMode). Where a server has several of these,
/// they go in the order of the fields, as in `~time:60:~quiet:~account:bob`. A field is nothing where
/// we do not know how the server writes it. Offer only a plain mask then, because a server can take
/// the rest for the nick of somebody and set a ban that does nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct ExtendedBans {
    /// The server lifts the ban itself. The minutes, 9999 at most, and a colon follow it, as in
    /// `~time:60:`.
    pub timed: Option<String>,
    /// They may stay, and not write.
    pub mute: Option<String>,
    /// The name of an account follows it, where a mask would stand.
    pub account: Option<String>,
}

impl ExtendedBans {
    pub(super) fn of(isupport: &Isupport) -> Self {
        let value = |token: &str| isupport.get(token).flatten();
        let Some((prefix, letters)) = value("EXTBAN").and_then(|bans| bans.split_once(',')) else {
            return Self::default();
        };
        let has = |letter: char| letters.contains(letter);
        let account = value("ACCOUNTEXTBAN").and_then(|names| names.split(',').next());
        let write = |name: &str| alloc::format!("{prefix}{name}:");
        // the same letters mean something else from one server to the next, so we go by what tells
        // `UnrealIRCd` 6 and `ObbyIRCd`, which write words, and Ergo
        let has_words = prefix == "~" && account == Some("account");
        Self {
            timed: (has_words && has('t')).then(|| write("time")),
            mute: if has_words && has('q') {
                Some(write("quiet"))
            } else {
                (prefix.is_empty() && has('m')).then(|| write("m"))
            },
            account: account.filter(|name| !name.is_empty()).map(write),
        }
    }
}
