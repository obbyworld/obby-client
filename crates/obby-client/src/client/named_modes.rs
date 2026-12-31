//! Channel modes by name, from `draft/named-modes`.
//!
//! A server names a mode that has a letter too, so we keep and change it by its letter, and a host
//! finds each mode in one place whatever the server speaks.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{Isupport, RawMessage};

use super::{Client, Event};

/// The most modes we take from a server.
const MAX_MODES: usize = 256;

/// A channel mode this server has, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct NamedMode {
    /// Its name, such as `limit` or `obsidianirc/nocolor`. A server without `draft/named-modes` tells
    /// only letters, and we give those with one meaning everywhere the name from there. Any other has
    /// its letter as its name.
    pub name: String,
    /// What it takes.
    pub kind: NamedModeKind,
    /// Its letter. A channel lists a mode that has one in `modes`, and any other in `named_modes`.
    pub letter: Option<char>,
}

/// What a mode takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum NamedModeKind {
    /// A mask that goes on a list, such as a ban.
    List,
    /// A value, both to set it and to unset it.
    Parameter,
    /// A value, only to set it.
    ParameterWhenSet,
    /// Nothing.
    Flag,
    /// A member, who gets a prefix.
    Membership,
}

impl NamedMode {
    /// `<type>:<name>[=<letter>]`. Nothing for a type we do not know.
    fn parse(entry: &str) -> Option<Self> {
        let (kind, mode) = entry.split_once(':')?;
        let (name, letter) = mode.split_once('=').unwrap_or((mode, ""));
        Some(Self {
            name: name.to_string(),
            kind: match kind {
                "1" => NamedModeKind::List,
                "2" => NamedModeKind::Parameter,
                "3" => NamedModeKind::ParameterWhenSet,
                "4" => NamedModeKind::Flag,
                "5" => NamedModeKind::Membership,
                _ => return None,
            },
            letter: letter.chars().next(),
        })
    }
}

/// What the server told us about its modes.
#[derive(Debug, Default)]
pub(super) struct NamedModes {
    /// The part of the list that arrived so far.
    arriving: Vec<NamedMode>,
    /// The whole list.
    pub(super) offered: Vec<NamedMode>,
    /// The modes a person can have.
    of_people: Vec<NamedMode>,
}

impl NamedModes {
    pub(super) fn letter(&self, name: &str) -> Option<char> {
        letter_of(&self.offered, name)
    }
}

fn letter_of(modes: &[NamedMode], name: &str) -> Option<char> {
    modes.iter().find(|mode| mode.name == name)?.letter
}

/// The name that `draft/named-modes` has for a letter, when every server means the same by it.
fn name_of(isupport: &Isupport, kind: NamedModeKind, letter: char) -> Option<&'static str> {
    use NamedModeKind::{Flag, List, Membership, Parameter, ParameterWhenSet};
    let letter_in = |token: &str, usual: char| {
        let letter = isupport
            .get(token)
            .flatten()
            .and_then(|value| value.chars().next());
        letter.unwrap_or(usual)
    };
    let name = match (kind, letter) {
        (Membership, 'q') => "owner",
        (Membership, 'a') => "admin",
        (Membership, 'o') => "op",
        (Membership, 'h') => "halfop",
        (Membership, 'v') => "voice",
        (List, 'b') => "ban",
        (List, _) if letter == letter_in("EXCEPTS", 'e') => "banex",
        (List, _) if letter == letter_in("INVEX", 'I') => "invex",
        // a server that lists owners without a prefix has a list of admins as well
        (List, 'q') if !isupport.chanmodes().list.contains('a') => "mute",
        (Parameter, 'k') => "key",
        (ParameterWhenSet, 'l') => "limit",
        (Flag, 'i') => "inviteonly",
        (Flag, 'm') => "moderated",
        (Flag, 'n') => "noextmsg",
        (Flag, 'p') => "private",
        (Flag, 's') => "secret",
        (Flag, 't') => "topiclock",
        _ => return None,
    };
    Some(name)
}

/// The modes of channels from `PREFIX` and `CHANMODES`.
fn from_letters(isupport: &Isupport) -> Vec<NamedMode> {
    let classes = isupport.chanmodes();
    let ranks: String = isupport
        .prefix()
        .ranks()
        .map(|(letter, _)| letter)
        .collect();
    let mut modes: Vec<NamedMode> = Vec::new();
    for (kind, letters) in [
        (NamedModeKind::Membership, &ranks),
        (NamedModeKind::List, &classes.list),
        (NamedModeKind::Parameter, &classes.always_arg),
        (NamedModeKind::ParameterWhenSet, &classes.arg_on_set),
        (NamedModeKind::Flag, &classes.flag),
    ] {
        for letter in letters.chars() {
            if modes.len() < MAX_MODES && modes.iter().all(|mode| mode.letter != Some(letter)) {
                let name = name_of(isupport, kind, letter);
                modes.push(NamedMode {
                    name: name.map_or_else(|| letter.to_string(), ToString::to_string),
                    kind,
                    letter: Some(letter),
                });
            }
        }
    }
    modes
}

/// `<client> [*] <mode>...`
fn listed(message: &RawMessage) -> impl Iterator<Item = NamedMode> {
    let entries = message.params.iter().skip(1);
    let entries = entries.flat_map(|param| param.split_whitespace());
    entries.filter_map(NamedMode::parse)
}

impl Client {
    /// Name the modes of a server that tells only their letters.
    pub(super) fn name_modes(&mut self) {
        if self.caps.has("draft/named-modes") {
            return;
        }
        let modes = from_letters(&self.isupport);
        if modes != self.named_modes.offered {
            self.named_modes.offered.clone_from(&modes);
            let is_offer = |event: &Event| matches!(event, Event::NamedModesOffered { .. });
            self.events
                .replace(Event::NamedModesOffered { modes }, is_offer);
        }
    }

    /// `964` for the modes of channels and `965` for those of people, with a star on every line but
    /// the last.
    pub(super) fn handle_offered_modes(&mut self, message: &RawMessage) -> bool {
        if message.is("965") {
            let known = &mut self.named_modes.of_people;
            for mode in listed(message) {
                known.retain(|held| held.name != mode.name);
                if known.len() < MAX_MODES {
                    known.push(mode);
                }
            }
            return true;
        }
        if !message.is("964") {
            return false;
        }
        let arriving = &mut self.named_modes.arriving;
        arriving.extend(listed(message).take(MAX_MODES.saturating_sub(arriving.len())));
        if message.param(1) != Some("*") {
            let modes = core::mem::take(arriving);
            self.named_modes.offered.clone_from(&modes);
            self.events.push_back(Event::NamedModesOffered { modes });
        }
        true
    }

    /// `PROP <target> <change>...`, or `961 <client> <channel> <mode>...` for the modes it has.
    pub(super) fn handle_named_modes(&mut self, message: &RawMessage) -> bool {
        let is_change = message.is("PROP");
        if !is_change && !message.is("961") {
            return false;
        }
        let first = if is_change { 1 } else { 2 };
        let (target, entries) = message.params.split_at(first.min(message.params.len()));
        let is_ours = is_change && !target.iter().any(|name| self.isupport.is_channel(name));
        let known = if is_ours {
            &self.named_modes.of_people
        } else {
            &self.named_modes.offered
        };
        let mut named = target.to_vec();
        let (mut letters, mut args, mut last_sign) = (String::new(), Vec::new(), None);
        for entry in entries.iter().flat_map(|param| param.split_whitespace()) {
            let (change, value) = entry
                .split_once('=')
                .map_or((entry, None), |(change, value)| (change, Some(value)));
            let name = change.trim_start_matches(['+', '-']);
            if let Some(letter) = letter_of(known, name) {
                let sign = if change.starts_with('-') { '-' } else { '+' };
                if last_sign.replace(sign) != Some(sign) {
                    letters.push(sign);
                }
                letters.push(letter);
                args.extend(value.map(ToString::to_string));
            } else {
                named.push(entry.to_string());
            }
        }
        let has_named = named.len() > target.len();
        let with = |command: &str, params: Vec<String>| {
            let mut line = RawMessage::new(command, params);
            line.tags.clone_from(&message.tags);
            line.source.clone_from(&message.source);
            line
        };
        // the letters of a listing come in a 324 as well
        let mut named = with(&message.command, named);
        if is_change && !letters.is_empty() {
            // two rows come from this line, and we keep only one row for each id
            named.tags.remove("msgid");
            let params = target.iter().cloned().chain([letters]).chain(args);
            self.fold(&with("MODE", params.collect()), None);
        }
        if has_named {
            self.fold(&named, None);
        }
        true
    }

    /// The line that sets or unsets a mode by name, with its letter when it has one.
    pub(super) fn named_mode_line(
        &self,
        channel: String,
        name: &str,
        set: bool,
        value: Option<String>,
    ) -> RawMessage {
        let sign = if set { '+' } else { '-' };
        if let Some(letter) = self.named_modes.letter(name) {
            let params = [channel, alloc::format!("{sign}{letter}")];
            return RawMessage::new("MODE", params.into_iter().chain(value));
        }
        let value = value.map_or_else(String::new, |value| alloc::format!("={value}"));
        RawMessage::new("PROP", [channel, alloc::format!("{sign}{name}{value}")])
    }
}
