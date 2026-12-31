//! What our rank in a channel lets us do there.
//!
//! No server sends its rules. We say what `UnrealIRCd`, `ObbyIRCd` and Ergo have in common, by the
//! letters all of them use for a rank, and that we do not know the rest.

use alloc::vec::Vec;

use obby_proto::Prefix;

use super::Client;
use crate::model::{Channel, Member, Membership};

/// Whether the server lets us do something, as far as the ranks tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum Allowed {
    /// It does. It can still refuse for a reason of its own, such as a list of bans that is full.
    Yes,
    /// It does not.
    #[default]
    No,
    /// Servers differ here, and this one does not say. Offer it, and show what the server answers.
    Unknown,
}

/// A rank, and whether we may give it to somebody and take it from them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct RankRight {
    /// The mode that gives it, such as `o`.
    pub mode: char,
    /// What stands in front of the nick of who has it, such as `@`.
    pub prefix: char,
    /// Whether we may give and take it.
    pub may_change: Allowed,
}

/// One person in one channel, and what we may do with them there.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct MemberDetails {
    /// Who they are, and the ranks they have.
    pub member: Member,
    /// Kick them.
    pub may_kick: Allowed,
    /// Ban them. It is a no as well when we may not kick them, because a ban leaves them in.
    pub may_ban: Allowed,
    /// Every rank of this server, the highest first.
    pub ranks: Vec<RankRight>,
}

/// The mode of the highest rank somebody has, or nothing for somebody without one.
fn rank_of(member: &Membership, order: &Prefix) -> Option<char> {
    let highest = member.prefixes.chars().next()?;
    Some(order.mode_for_char(highest).unwrap_or(highest))
}

/// Whether somebody with our rank may kick one with theirs, or give and take that rank.
fn over(ours: Option<char>, theirs: Option<char>) -> Allowed {
    match (ours, theirs) {
        (Some('q'), None | Some('q' | 'a' | 'o' | 'h' | 'v'))
        | (Some('a' | 'o'), None | Some('o' | 'h' | 'v'))
        | (Some('h'), None | Some('v')) => Allowed::Yes,
        (None | Some('v'), _) | (Some('a' | 'o' | 'h'), Some('q' | 'a' | 'o' | 'h')) => Allowed::No,
        _ => Allowed::Unknown,
    }
}

fn has_mode(channel: &Channel, letter: char, name: &str) -> bool {
    channel.modes.contains_key(&letter) || channel.named_modes.contains_key(name)
}

/// Who we are in a channel.
pub(super) struct Standing {
    is_member: bool,
    rank: Option<char>,
    is_operator: bool,
}

impl Standing {
    /// Operators of the server get around the rules of a channel, on some servers and with some
    /// privileges.
    fn may(&self, by_rank: Allowed) -> Allowed {
        match by_rank {
            _ if !self.is_member => Allowed::No,
            Allowed::No if self.is_operator => Allowed::Unknown,
            by_rank => by_rank,
        }
    }

    pub(super) fn may_write(&self, channel: &Channel) -> bool {
        !has_mode(channel, 'm', "moderated") || self.rank.is_some()
    }

    pub(super) fn may_set_topic(&self, channel: &Channel) -> Allowed {
        let is_locked = has_mode(channel, 't', "topiclock");
        self.may(match self.rank {
            Some('q' | 'a' | 'o' | 'h') => Allowed::Yes,
            _ if !is_locked && channel.has_all_modes => Allowed::Yes,
            None | Some('v') if is_locked => Allowed::No,
            _ => Allowed::Unknown,
        })
    }

    pub(super) fn may_change_modes(&self) -> Allowed {
        self.may(match self.rank {
            None | Some('v') => Allowed::No,
            Some('q' | 'a' | 'o') => Allowed::Yes,
            _ => Allowed::Unknown,
        })
    }

    pub(super) fn may_invite(&self, channel: &Channel) -> Allowed {
        self.may(match self.rank {
            None | Some('v') if has_mode(channel, 'i', "inviteonly") => Allowed::No,
            Some('q' | 'a' | 'o') => Allowed::Yes,
            _ => Allowed::Unknown,
        })
    }

    /// Who may is a setting on `ObbyIRCd` and on Ergo, and neither of them tells us.
    pub(super) fn may_delete_others(&self) -> Allowed {
        self.may(match self.rank {
            None | Some('v' | 'h') => Allowed::No,
            _ => Allowed::Unknown,
        })
    }

    fn may_ban(&self, theirs: Option<char>) -> Allowed {
        match self.may(over(self.rank, theirs)) {
            Allowed::No => Allowed::No,
            _ => self.may_change_modes(),
        }
    }
}

impl Client {
    pub(super) fn standing_in(&self, channel: &Channel) -> Standing {
        let us = channel.members.get(&self.our_key());
        Standing {
            is_member: us.is_some(),
            rank: us.and_then(|us| rank_of(us, self.isupport.prefix())),
            is_operator: self.model.me.modes.contains('o'),
        }
    }

    /// Somebody in a channel, and what we may do with them there.
    ///
    /// Nothing for somebody who is not there, and every permission is a no for ourselves. The answer
    /// changes with their ranks, with ours and with what the server says about itself, so read it
    /// again after [`ModelChange::MemberChanged`](crate::ModelChange::MemberChanged),
    /// [`ModelChange::MembersReset`](crate::ModelChange::MembersReset),
    /// [`ModelChange::OurModesChanged`](crate::ModelChange::OurModesChanged) and
    /// [`Event::IsupportToken`](super::Event::IsupportToken).
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now, Allowed};
    /// let mut client = Client::new(Config::new("me"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.handle_bytes(b":me!u@h JOIN #obby\r\n", now);
    /// client.handle_bytes(b":s 353 me = #obby :@me bob\r\n", now);
    /// let bob = client.member("#obby", "bob").expect("bob is there");
    /// assert_eq!(bob.may_kick, Allowed::Yes);
    /// ```
    pub fn member(&self, channel: &str, nick: &str) -> Option<MemberDetails> {
        let (channel, who) = (self.isupport.fold(channel), self.isupport.fold(nick));
        let member = self.model.member(&channel, &who)?;
        let channel = self.model.channel(&channel)?;
        let order = self.isupport.prefix();
        let theirs = rank_of(channel.members.get(&who)?, order);
        let mut us = self.standing_in(channel);
        us.is_member &= who != self.our_key();
        let ranks = order.ranks().map(|(mode, prefix)| RankRight {
            mode,
            prefix,
            may_change: us.may(over(us.rank, Some(mode))),
        });
        Some(MemberDetails {
            member,
            may_kick: us.may(over(us.rank, theirs)),
            may_ban: us.may_ban(theirs),
            ranks: ranks.collect(),
        })
    }
}
