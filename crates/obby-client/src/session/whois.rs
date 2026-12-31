//! What a `WHOIS` says about someone, collected numeric by numeric.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::RawMessage as Line;

use super::{Context, ModelChange, time_ms};
use crate::model::{LinkEncryption, Whois, WhoisSession};

/// The batch that holds the numerics of one session.
const SESSION_BATCH: &str = "obby.world/whois-session";
/// The batch that holds one numeric for each security group.
const GROUPS_BATCH: &str = "obby.world/whois-security-groups";

/// The most sessions, groups or extra lines we keep of one reply.
const MAX_ENTRIES: usize = 64;

/// Collect one numeric of a reply, reporting the record only once `318` closes it.
///
/// Every numeric here is `<us> <them> ...`, so the second parameter names who the reply is about.
pub(super) fn numeric(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let nick = line.param(1)?;
    let key = ctx.fold(nick);
    if line.is("318") {
        let record = ctx.model.whois_mut(&key);
        // a reply can end twice, and end after a `401` that said it all
        let Some(record) = record.filter(|record| !record.complete) else {
            return Some(Vec::new());
        };
        record.complete = true;
        return Some(alloc::vec![ModelChange::WhoisReceived {
            nick: nick.to_string(),
            whois: (!record.is_empty()).then(|| Box::new(record.clone())),
        }]);
    }

    let param = |index| line.param(index).map(ToString::to_string);
    let text = line.trailing().map(ToString::to_string);
    let record = ctx.model.whois_or_insert(key, nick);
    match line.command.as_str() {
        "311" => (record.username, record.host, record.realname) = (param(2), param(3), text),
        "312" => (record.server, record.server_info) = (param(2), text),
        "313" => record.operator = text,
        "319" => {
            let channels = line.param(2).unwrap_or_default().split_whitespace();
            record.channels = channels.map(ToString::to_string).collect();
        }
        "330" => record.account = param(2),
        "379" => record.modes = text.map(|text| after(&text, "is using modes ")),
        "307" | "320" | "335" => match text.as_deref().and_then(hidden_sessions) {
            count @ Some(_) => record.session_count = count,
            None => push(&mut record.notes, text),
        },
        // a server that does not group its sessions tells us about one
        _ => {
            if record.sessions.is_empty() {
                record.sessions.push(WhoisSession::default());
            }
            if let Some(session) = record.sessions.first_mut() {
                describe(session, line);
            }
        }
    }
    Some(Vec::new())
}

/// Take in a batch of numerics that belong together. False for a batch of any other kind.
pub(crate) fn batch(ctx: &mut Context<'_>, kind: &str, lines: &[Line]) -> bool {
    let is_session = kind == SESSION_BATCH;
    if !is_session && kind != GROUPS_BATCH {
        return false;
    }
    let Some(nick) = lines.first().and_then(|line| line.param(1)) else {
        return true;
    };
    let record: &mut Whois = ctx.model.whois_or_insert(ctx.isupport.fold(nick), nick);
    if is_session {
        // the server shows us everything about this one, so it says when it is encrypted
        let mut session = WhoisSession {
            encryption: LinkEncryption::Plain,
            ..WhoisSession::default()
        };
        for line in lines {
            describe(&mut session, line);
        }
        push(&mut record.sessions, Some(session));
        record.session_count = u32::try_from(record.sessions.len()).ok();
    } else {
        for line in lines {
            push(
                &mut record.security_groups,
                line.trailing().map(ToString::to_string),
            );
        }
    }
    true
}

/// Note what one numeric says about a connection.
fn describe(session: &mut WhoisSession, line: &Line) {
    let param = |index| line.param(index).map(ToString::to_string);
    let text = line.trailing().unwrap_or_default();
    match line.command.as_str() {
        "276" => session.certificate = text.split_whitespace().last().map(ToString::to_string),
        "317" => {
            session.idle_s = line.param(2).and_then(|secs| secs.parse().ok());
            session.signon_ms = time_ms(line, 3);
        }
        // the last parameter only describes the others
        "338" => {
            let count = line.params.len();
            session.host = param(2).filter(|_| count > 3);
            session.ip = param(3).filter(|_| count > 4);
        }
        "344" => (session.country_code, session.country) = (param(2), Some(origin(text))),
        "378" => {
            let origin = origin(text);
            let mut words = origin.split_whitespace().map(ToString::to_string);
            session.host = words.next();
            session.ip = words.next();
        }
        "569" => session.network = Some(origin(text)),
        "671" => {
            session.encryption = LinkEncryption::Encrypted {
                text: text.to_string(),
            }
        }
        _ => {}
    }
}

/// `is connected from <count> sessions`, which `ObbyIRCd` says to those who may not see them.
fn hidden_sessions(text: &str) -> Option<u32> {
    let text = text.strip_prefix("is connected from ")?;
    text.strip_suffix(" sessions")?.parse().ok()
}

fn origin(text: &str) -> String {
    after(text, "is connecting from ")
}

fn after(text: &str, start: &str) -> String {
    text.strip_prefix(start).unwrap_or(text).trim().to_string()
}

fn push<T>(list: &mut Vec<T>, entry: Option<T>) {
    if list.len() < MAX_ENTRIES {
        list.extend(entry);
    }
}
