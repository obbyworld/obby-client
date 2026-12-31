//! Falling back when a nick is taken, and taking the wanted one back when it becomes free.

use alloc::string::{String, ToString};
use obby_proto::RawMessage;

use super::link::AfterLoss;
use super::{Client, ConnectionPhase, Event};
use crate::timer::{Deadline, RECLAIM_NICK_MS};

/// How many times we add an underscore before we number the nick.
const UNDERSCORED: usize = 3;
const NUMBERED: usize = 9;
/// With its number this is nine characters, which every server accepts.
const NUMBERED_STEM: usize = 8;

/// What to try after this many refusals: the host's own list, then variations of the wanted nick.
fn fallback(wanted: &str, listed: &[String], refusals: usize) -> Option<String> {
    if let Some(nick) = listed.get(refusals) {
        return Some(nick.clone());
    }
    let step = refusals - listed.len() + 1;
    if step <= UNDERSCORED {
        return Some(alloc::format!("{wanted}{}", "_".repeat(step)));
    }
    let number = step - UNDERSCORED;
    let short: String = wanted.chars().take(NUMBERED_STEM).collect();
    (number <= NUMBERED).then(|| alloc::format!("{short}{number}"))
}

/// The server does not let us have a nick.
pub(super) const NICK_REFUSALS: [&str; 4] = ["432", "433", "436", "437"];

impl Client {
    /// One of the [`NICK_REFUSALS`].
    pub(super) fn handle_nick_refused(&mut self, message: &RawMessage) {
        let refused = message.param(1).unwrap_or(self.nick()).to_string();
        if self.phase == ConnectionPhase::Registered {
            let is_our_try = self.is_wanted_nick(&refused) && self.asked_nick_back;
            if is_our_try {
                self.asked_nick_back = false;
            } else {
                self.events.push_back(Event::RawLine {
                    message: message.clone(),
                });
            }
            return;
        }
        // a server cannot refuse a nick we never sent, and an answer would introduce us before the login
        if !self.link.introduced {
            return;
        }
        let Some(trying) = fallback(
            &self.config.nick,
            &self.config.alt_nicks,
            self.nick_refusals,
        ) else {
            self.abandon(AfterLoss::Wait);
            return;
        };
        self.nick_refusals += 1;
        self.model.me.nick.clone_from(&trying);
        self.events.push_back(Event::NickInUse {
            refused,
            trying: trying.clone(),
        });
        self.send_line(&RawMessage::new("NICK", [trying]));
    }

    fn is_wanted_nick(&self, nick: &str) -> bool {
        self.isupport.fold(nick) == self.isupport.fold(&self.config.nick)
    }

    fn wants_nick_back(&self) -> bool {
        self.timers.is_set(&Deadline::ReclaimNick)
    }

    /// Ask for the wanted nick again and again, when we came in under another one.
    pub(super) fn plan_nick_reclaim(&mut self) {
        if self.nick_refusals > 0 && !self.is_wanted_nick(self.nick()) {
            self.timers.set(
                Deadline::ReclaimNick,
                self.monotonic_ms.saturating_add(RECLAIM_NICK_MS),
            );
        }
    }

    pub(super) fn reclaim_nick(&mut self) {
        if self.is_wanted_nick(self.nick()) {
            self.keep_this_nick();
            return;
        }
        self.asked_nick_back = true;
        self.ask_for_ourselves(RawMessage::new("NICK", [self.config.nick.clone()]));
        self.plan_nick_reclaim();
    }

    pub(super) fn keep_this_nick(&mut self) {
        self.timers.clear(&Deadline::ReclaimNick);
    }

    /// Whoever has our wanted nick is leaving it, so we take it at once.
    pub(super) fn notice_free_nick(&mut self, message: &RawMessage) {
        let taken = message.param(0).filter(|_| message.is("NICK"));
        let takes_another = taken.is_some_and(|nick| !self.is_wanted_nick(nick));
        if taken.is_some() && !takes_another {
            self.asked_nick_back = false;
        }
        let leaves = (message.is("QUIT") || takes_another) && message.tag("batch").is_none();
        if leaves
            && self.wants_nick_back()
            && let Some(source) = &message.source
            && self.is_wanted_nick(&source.name)
        {
            self.reclaim_nick();
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::super::Config;
    use super::super::testing::{events, hears, negotiated, sent};
    use super::*;
    use crate::Command;
    use crate::timer::Now;

    fn tick(client: &mut Client, monotonic_ms: u64) {
        client.tick(Now {
            monotonic_ms,
            unix_ms: 0,
        });
    }

    /// A client that asked for `me` and came in as `me_`.
    fn renamed() -> Client {
        let mut client = negotiated(Config::new("me"), true, "batch");
        tick(&mut client, 1_000);
        hears(&mut client, ":s 433 * me :Nickname is already in use");
        hears(&mut client, ":s 001 me_ :Welcome");
        sent(&mut client);
        events(&mut client);
        client
    }

    #[test]
    fn a_taken_nick_falls_back_through_the_list_and_then_through_variations() {
        let tried: Vec<String> = (0..)
            .map_while(|refusals| fallback("mylongnickname", &["other".into()], refusals))
            .collect();
        assert_eq!(
            tried[..6],
            [
                "other",
                "mylongnickname_",
                "mylongnickname__",
                "mylongnickname___",
                "mylongni1",
                "mylongni2"
            ]
        );
        assert_eq!(tried.len(), 1 + UNDERSCORED + NUMBERED);
    }

    #[test]
    fn a_server_that_refuses_every_nick_loses_us_instead_of_looping() {
        let mut client = negotiated(Config::new("me"), true, "batch");
        for _ in 0..50 {
            hears(&mut client, ":s 433 * me :Nickname is already in use");
        }
        assert!(events(&mut client).contains(&Event::LinkDead));
        let asked = sent(&mut client).matches("NICK").count();
        assert_eq!(asked, UNDERSCORED + NUMBERED);
    }

    #[test]
    fn a_wanted_nick_is_asked_for_again_while_we_have_another() {
        let mut client = renamed();
        tick(&mut client, 1_000 + RECLAIM_NICK_MS);
        assert!(sent(&mut client).contains("NICK me\r\n"));
        hears(&mut client, ":s 433 me_ me :Nickname is already in use");
        assert_eq!(events(&mut client), [], "our own try is no news to a host");

        tick(&mut client, 1_000 + 2 * RECLAIM_NICK_MS);
        assert!(sent(&mut client).contains("NICK me\r\n"));
        hears(&mut client, ":me_!u@h NICK me");
        assert_eq!(client.nick(), "me");
        tick(&mut client, 1_000 + 3 * RECLAIM_NICK_MS);
        assert!(!sent(&mut client).contains("NICK"));
    }

    #[test]
    fn a_wanted_nick_is_taken_the_moment_its_owner_leaves_it() {
        for line in [":ME!u@h QUIT :bye", ":me!u@h NICK other"] {
            let mut client = renamed();
            hears(&mut client, line);
            assert_eq!(sent(&mut client), "NICK me\r\n", "{line}");
        }
        for line in ["@batch=h1 :me!u@h QUIT :a long time ago", ":me!u@h NICK ME"] {
            let mut client = renamed();
            hears(&mut client, line);
            assert_eq!(sent(&mut client), "", "{line}");
        }
    }

    #[test]
    fn a_nick_we_never_asked_for_cannot_be_refused() {
        let mut config = Config::new("me");
        config.sasl = Some(crate::SaslCredentials::Anonymous);
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        sent(&mut client);
        hears(&mut client, ":s 433 * me :Nickname is already in use");
        assert_eq!(sent(&mut client), "");
        assert_eq!(client.nick(), "me");
    }

    #[test]
    fn a_second_welcome_changes_nothing() {
        let mut client = renamed();
        hears(&mut client, ":s 001 other :Welcome");
        assert_eq!(events(&mut client), [] as [Event; 0]);
        assert_eq!(client.nick(), "me_");
    }

    #[test]
    fn a_nick_the_person_picks_ends_the_wait_for_the_wanted_one() {
        let mut client = renamed();
        client.send(
            Command::SetNick {
                nick: "chosen".into(),
            },
            client.clock(),
        );
        sent(&mut client);
        hears(&mut client, ":s 433 me_ chosen :Nickname is already in use");
        assert!(matches!(
            events(&mut client).as_slice(),
            [Event::RawLine { .. }]
        ));
        tick(&mut client, 1_000 + RECLAIM_NICK_MS);
        assert!(!sent(&mut client).contains("NICK"));
    }

    #[test]
    fn a_refusal_of_what_the_person_asked_for_reaches_the_host_while_we_want_our_nick_back() {
        let refusal = ":s 433 me_ me :Nickname is already in use";
        let set_nick = Command::SetNick { nick: "me".into() };
        let line = "NICK me".into();
        for command in [set_nick, Command::SendRawLine { line }] {
            let mut client = renamed();
            client.send(command.clone(), client.clock());
            assert_eq!(sent(&mut client), "NICK me\r\n");
            hears(&mut client, refusal);
            let heard = events(&mut client);
            assert!(matches!(&heard[..], [Event::RawLine { .. }]), "{heard:?}");

            let mut client = renamed();
            tick(&mut client, 1_000 + RECLAIM_NICK_MS);
            client.send(command, client.clock());
            assert!(sent(&mut client).ends_with("NICK me\r\nNICK me\r\n"));
            hears(&mut client, refusal);
            assert_eq!(events(&mut client), [], "the first is for our own try");
            hears(&mut client, refusal);
            let heard = events(&mut client);
            assert!(matches!(&heard[..], [Event::RawLine { .. }]), "{heard:?}");
        }
    }

    #[test]
    fn a_nick_the_server_changed_is_the_one_the_host_reads() {
        let mut client = renamed();
        hears(&mut client, ":me_!u@h NICK Guest123");
        assert_eq!(client.nick(), "Guest123");
        assert_eq!(client.model().me.nick, "Guest123");
    }

    #[test]
    fn a_nick_the_server_shortened_is_not_asked_for_again() {
        let mut client = negotiated(Config::new("averylongnick"), true, "batch");
        tick(&mut client, 1_000);
        hears(&mut client, ":s 001 averylong :Welcome");
        sent(&mut client);
        tick(&mut client, 1_000 + RECLAIM_NICK_MS);
        assert_eq!(
            sent(&mut client).lines().collect::<Vec<_>>(),
            vec!["PING averylong"]
        );
    }
}
