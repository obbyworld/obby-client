//! Finding out when the server is done with what we ask for after it let us in.
//!
//! A server answers in order. So once nothing of it waits or is open we send a `PING`, and its answer
//! comes behind all the others, however slow the server is and whatever it does not offer.

use alloc::format;

use obby_proto::RawMessage;

use super::pacing::Lane;
use super::{Client, Event};
use crate::timer::{ANSWER_TIMEOUT_MS, Deadline};

const PING_PREFIX: &str = "obby-caught-up-";

/// How far we are on this connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CatchingUp {
    /// The server did not let us in yet, or we told the host that we are done.
    #[default]
    Idle,
    /// We wait for what the server says about itself, and for the channels it puts us in, before we
    /// join the others. The answer to the `PING` of round 0 comes behind all of that.
    Entering,
    /// Something waits or is open.
    Asking { round: u32 },
    /// Nothing was open, so we sent the `PING` of this round.
    Pinged { round: u32 },
}

impl CatchingUp {
    pub(super) const START: Self = Self::Asking { round: 1 };

    /// We may still have something to ask for.
    pub(super) const fn is_asking(self) -> bool {
        matches!(self, Self::Entering | Self::Asking { .. })
    }

    /// We ask for something more, which the answer to an earlier `PING` says nothing about.
    pub(super) fn ask_more(&mut self) {
        if let Self::Pinged { round } = *self {
            *self = Self::Asking { round: round + 1 };
        }
    }
}

impl Client {
    fn is_catching_up(&self) -> bool {
        self.pending_joins.is_any_open()
            || self.history.is_catching_up()
            || self.pacer.is_asking_markers()
    }

    /// Send the `PING` once nothing is open.
    pub(super) fn chase_catch_up(&mut self) {
        let CatchingUp::Asking { round } = self.catching_up else {
            return;
        };
        if self.is_catching_up() {
            return;
        }
        self.catching_up = CatchingUp::Pinged { round };
        let ping = RawMessage::new("PING", [format!("{PING_PREFIX}{round}")]);
        self.pacer.queue(Lane::CatchUp, ping.into());
        self.release_paced();
    }

    /// Learn where we are before we join our channels.
    pub(super) fn wait_to_enter(&mut self) {
        self.catching_up = CatchingUp::Entering;
        let deadline_ms = self.monotonic_ms.saturating_add(ANSWER_TIMEOUT_MS);
        self.timers.set(Deadline::Enter, deadline_ms);
        self.send_line(&RawMessage::new("PING", [format!("{PING_PREFIX}0")]));
    }

    /// The server answered a `PING`, and with it everything before it when it is the one of this round.
    pub(super) fn settle_catch_up(&mut self, token: &str) {
        let round = match self.catching_up {
            CatchingUp::Entering => 0,
            CatchingUp::Pinged { round } => round,
            CatchingUp::Idle | CatchingUp::Asking { .. } => return,
        };
        if token.strip_prefix(PING_PREFIX) != Some(format!("{round}").as_str()) {
            return;
        }
        if self.catching_up == CatchingUp::Entering {
            self.join_channels();
            return;
        }
        if self.is_catching_up() {
            self.catching_up.ask_more();
            return;
        }
        self.catching_up = CatchingUp::Idle;
        let since_ms = self.history.away_since_ms;
        let at_ms = since_ms.unwrap_or_else(|| self.model.heard_ms());
        // in C and TypeScript 0 says that a host has no time to give back
        let at_ms = at_ms.max(1);
        self.events.push_back(Event::CaughtUp { at_ms });
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use super::super::testing::{events, hears, negotiate, sent};
    use super::*;
    use crate::{
        ChatMessage, Config, MessageKey, MessageKind, ModelChange, Now, Parted, SavedTarget,
    };

    const EVERYTHING: &str = "batch server-time message-tags draft/chathistory draft/read-marker";

    fn saved(name: &str) -> SavedTarget {
        let key = MessageKey {
            time_ms: 1_000,
            seq: 1,
        };
        SavedTarget {
            name: name.to_string(),
            is_channel: name.starts_with('#'),
            messages: alloc::vec![ChatMessage::new(key, "bob", MessageKind::Privmsg)],
            ..SavedTarget::default()
        }
    }

    /// A client that holds these chats, up to the welcome of a server with these capabilities.
    fn back_in(chats: &[&str], caps: &str) -> Client {
        let mut client = Client::new(Config::new("me"));
        client.restore(chats.iter().map(|name| saved(name)).collect(), None);
        negotiate(&mut client, true, caps);
        hears(&mut client, ":s 900 me me!u@h me :You are logged in");
        hears(&mut client, ":s 001 me :Welcome");
        client
    }

    /// Answer the `PING`s among these lines.
    fn answer(client: &mut Client, sent: &str) {
        for token in sent.lines().filter_map(|line| line.strip_prefix("PING ")) {
            hears(client, &format!(":s PONG s :{token}"));
        }
    }

    /// Answer them, and say how many times the client then caught up.
    fn pong(client: &mut Client, sent: &str) -> usize {
        answer(client, sent);
        caught_up(&events(client))
    }

    fn caught_up(events: &[Event]) -> usize {
        let is_it = |event: &&Event| matches!(event, Event::CaughtUp { .. });
        events.iter().filter(is_it).count()
    }

    fn tick(client: &mut Client, monotonic_ms: u64) {
        client.tick(Now {
            monotonic_ms,
            unix_ms: 0,
        });
    }

    fn page(target: &str, messages: usize) -> String {
        let said = (0..messages).map(|number| {
            let (minute, second) = (number / 60, number % 60);
            format!(
                "@batch=h;msgid=m{number};time=1970-01-01T01:{minute:02}:{second:02}.000Z \
                 :bob!u@h PRIVMSG {target} :hi\r\n"
            )
        });
        let said: String = said.collect();
        format!(":s BATCH +h chathistory {target}\r\n{said}:s BATCH -h")
    }

    #[test]
    fn a_server_that_offers_nothing_catches_us_up_once() {
        let mut client = back_in(&[], "");
        let lines = sent(&mut client);
        assert_eq!(lines, "PING obby-caught-up-1\r\n");
        assert_eq!(caught_up(&events(&mut client)), 0);
        assert_eq!(pong(&mut client, &lines), 1);
        assert_eq!(pong(&mut client, &lines), 0);
        hears(&mut client, ":me!u@h JOIN #later");
        assert!(!sent(&mut client).contains("PING"));
    }

    #[test]
    fn a_channel_that_refuses_us_is_answered() {
        let mut client = back_in(&["#in", "#out"], "");
        assert_eq!(sent(&mut client), "PING obby-caught-up-0\r\n");
        hears(&mut client, ":s PONG s :obby-caught-up-0");
        hears(&mut client, ":me!u@h JOIN #in");
        assert!(!sent(&mut client).contains("PING"));
        hears(&mut client, ":s 474 me #out :Cannot join channel (+b)");
        let lines = sent(&mut client);
        assert!(lines.starts_with("PING"), "before the member list: {lines}");
        answer(&mut client, &lines);
        let events = events(&mut client);
        let refused = |event: &Event| {
            let Event::ModelChanged { change } = event else {
                return false;
            };
            matches!(
                change,
                ModelChange::ChannelParted {
                    why: Parted::Refused { .. },
                    ..
                }
            )
        };
        assert!(events.iter().any(refused));
        assert!(matches!(events.last(), Some(Event::CaughtUp { .. })));
    }

    #[test]
    fn a_channel_we_join_again_later_is_waited_for() {
        let mut client = back_in(&["#in"], "");
        hears(&mut client, ":s 500 me #in :Too many join requests");
        assert!(!sent(&mut client).contains("PING"));
        tick(&mut client, ANSWER_TIMEOUT_MS);
        assert_eq!(sent(&mut client), "JOIN #in\r\n");
        hears(&mut client, ":me!u@h JOIN #in");
        let lines = sent(&mut client);
        assert_eq!(pong(&mut client, &lines), 1);
    }

    #[test]
    fn a_channel_that_never_answers_holds_us_up_until_the_server_answers_something_later() {
        let mut client = back_in(&["#silent"], "");
        tick(&mut client, ANSWER_TIMEOUT_MS - 1);
        assert!(!sent(&mut client).contains("PING"));
        tick(&mut client, ANSWER_TIMEOUT_MS);
        let lines = sent(&mut client);
        assert_eq!(caught_up(&events(&mut client)), 0);
        assert_eq!(pong(&mut client, &lines), 1);
    }

    #[test]
    fn a_server_that_never_says_what_it_takes_is_joined_all_the_same() {
        let mut client = back_in(&["#a", "#b"], "");
        assert_eq!(sent(&mut client), "PING obby-caught-up-0\r\n");
        tick(&mut client, ANSWER_TIMEOUT_MS - 1);
        assert_eq!(sent(&mut client), "");
        assert_eq!(client.poll_timeout(), Some(ANSWER_TIMEOUT_MS));
        tick(&mut client, ANSWER_TIMEOUT_MS);
        assert_eq!(sent(&mut client), "JOIN #a,#b\r\n");
    }

    #[test]
    fn what_sends_nothing_waits_for_no_channel() {
        let mut client = back_in(&["#a", "#b"], "");
        sent(&mut client);
        let line = "@time=1970-01-01T00:00:00.000Z :bob!u@h PRIVMSG me :hi".into();
        for command in [
            crate::Command::ReadPushed { line },
            crate::Command::SetHighlights { words: Vec::new() },
            crate::Command::SetIgnored { masks: Vec::new() },
        ] {
            client.send(command, client.clock());
            assert_eq!(sent(&mut client), "");
        }
    }

    #[test]
    fn a_client_that_heard_nothing_yet_still_names_a_time() {
        let mut client = back_in(&[], "");
        let lines = sent(&mut client);
        answer(&mut client, &lines);
        assert!(events(&mut client).contains(&Event::CaughtUp { at_ms: 1 }));
    }

    #[test]
    fn everything_missed_comes_before_we_are_caught_up() {
        let mut client = back_in(&["#room", "bob"], EVERYTHING);
        hears(&mut client, ":me!u@h JOIN #room");
        hears(&mut client, &page("#room", 100));
        assert!(!sent(&mut client).contains("PING"));
        hears(
            &mut client,
            ":s BATCH +t draft/chathistory-targets\r\n\
             @batch=t :s CHATHISTORY TARGETS ann 1970-01-01T01:00:00.000Z\r\n\
             :s BATCH -t",
        );
        let lines = sent(&mut client);
        assert!(lines.contains("CHATHISTORY LATEST ann"), "{lines}");
        assert!(!lines.contains("PING"), "{lines}");
        hears(&mut client, &page("ann", 1));
        // the burst is over by now
        tick(&mut client, 5_000);
        let lines = sent(&mut client);
        assert!(lines.contains("MARKREAD ann\r\nPING"), "{lines}");
        answer(&mut client, &lines);
        let events = events(&mut client);
        let gap =
            |event: &Event| matches!(event, Event::HistoryGap { target, .. } if target == "#room");
        assert!(events.iter().any(gap));
        let pages: Vec<_> = events
            .iter()
            .filter(|event| matches!(event, Event::HistoryPage { .. }))
            .collect();
        // an empty one says that nobody else wrote, and Bob is not in the list
        assert_eq!(pages.len(), 2, "{pages:?}");
        assert!(matches!(events.last(), Some(Event::CaughtUp { .. })));
    }

    #[test]
    fn history_the_host_asks_for_holds_nothing_up() {
        let mut client = back_in(&[], EVERYTHING);
        client.send(
            crate::Command::History {
                id: 1,
                target: "ann".into(),
                range: crate::HistoryRange::Latest,
                limit: 50,
            },
            client.clock(),
        );
        hears(&mut client, ":s FAIL CHATHISTORY MESSAGE_ERROR TARGETS :No");
        let lines = sent(&mut client);
        assert_eq!(pong(&mut client, &lines), 1);
    }

    #[test]
    fn a_later_question_needs_a_later_answer() {
        let mut client = back_in(&["bob"], "draft/read-marker");
        let first = sent(&mut client);
        assert!(first.contains("MARKREAD bob\r\nPING"), "{first}");
        hears(&mut client, ":ann!u@h PRIVMSG me :hi");
        let second = sent(&mut client);
        assert_eq!(second, "MARKREAD ann\r\nPING obby-caught-up-2\r\n");
        assert_eq!(pong(&mut client, &first), 0);
        assert_eq!(pong(&mut client, &second), 1);
    }

    #[test]
    fn the_answer_to_another_ping_says_nothing() {
        let mut client = back_in(&[], "");
        sent(&mut client);
        for token in [
            "me",
            "obby-sent-1-1",
            "obby-caught-up-",
            "obby-caught-up-2",
            "1",
            "",
        ] {
            hears(&mut client, &format!(":s PONG s :{token}"));
        }
        assert_eq!(caught_up(&events(&mut client)), 0);
    }

    #[test]
    fn a_link_that_drops_first_leaves_it_to_the_next_one() {
        let mut client = back_in(&["#room"], "");
        hears(&mut client, ":me!u@h JOIN #room");
        assert!(sent(&mut client).contains("PING"));
        client.handle_disconnected();
        tick(&mut client, ANSWER_TIMEOUT_MS * 2);
        assert_eq!(caught_up(&events(&mut client)), 0);

        negotiate(&mut client, true, "");
        hears(&mut client, ":s 001 me :Welcome");
        hears(&mut client, ":me!u@h JOIN #room");
        let lines = sent(&mut client);
        assert_eq!(pong(&mut client, &lines), 1);
    }
}
