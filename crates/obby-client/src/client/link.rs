//! The life of the link: losing it, coming back, and checking that it is still there.

use alloc::string::ToString;
use alloc::vec::Vec;
use obby_proto::RawMessage;

use super::account::AccountRequests;
use super::caught_up::CatchingUp;
use super::listings::Listings;
use super::markers::Markers;
use super::named_modes::NamedModes;
use super::{Client, Config, ConnectionPhase, Event, SendFailure};
use crate::caps::Capabilities;
use crate::monitor::WatchList;
use crate::timer::{
    CHECK_LINK_MS, DEAD_LINK_MS, Deadline, Now, PING_KEEPALIVE_MS, ReconnectBackoff, STEADY_LINK_MS,
};

/// The transport, as the host described it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Transport {
    #[default]
    Down,
    InTheClear,
    Encrypted,
}

/// What losing the link leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum AfterLoss {
    #[default]
    Wait,
    ReconnectAtOnce,
    /// We asked the host for a retry, and no connection came since.
    Retrying,
    /// The host asked to leave, or the login failed.
    StayDown,
}

/// What we know about the link the host opened for us.
#[derive(Debug, Default)]
pub(super) struct Link {
    pub(super) transport: Transport,
    pub(super) after_loss: AfterLoss,
    /// True once the server listed all its capabilities.
    pub(super) listed: bool,
    /// True once `NICK` and `USER` went out.
    pub(super) introduced: bool,
    /// True once we gave up on this connection, after which nothing is sent or read on it.
    pub(super) halted: bool,
    /// True once this connection settled how it folds names. Everything we know about people goes by
    /// that, so a server that changes it later could pass one person off as another.
    pub(super) casemapping_is_settled: bool,
    pub(super) backoff: ReconnectBackoff,
    /// Settings that arrived while a connection was running on the old ones.
    next_config: Option<Config>,
}

impl Client {
    /// Tell the engine its transport died. The model survives, so a reconnect can resume from it.
    ///
    /// The engine decides when to try again and says so with [`Event::ReconnectAfter`]. After a
    /// [`Command::Quit`](crate::Command::Quit) it says nothing, because the host asked to leave. The
    /// host owns every socket, and this is the only thing it has to report.
    pub fn handle_disconnected(&mut self) {
        self.forget_connection();
        self.link.transport = Transport::Down;
        let after_ms = match self.link.after_loss {
            AfterLoss::StayDown => return,
            AfterLoss::ReconnectAtOnce => 0,
            AfterLoss::Wait | AfterLoss::Retrying => self.link.backoff.next_delay_ms(),
        };
        self.ask_to_reconnect(after_ms);
    }

    fn ask_to_reconnect(&mut self, after_ms: u64) {
        self.link.after_loss = AfterLoss::Retrying;
        self.events.push_back(Event::ReconnectAfter { after_ms });
    }

    /// Replace the settings this client was built with.
    ///
    /// They apply from the next connection on. Call [`Client::reconnect_now`] to use them at once.
    /// With another account or another network of a bouncer, the client leaves its channels and
    /// forgets their keys and every private conversation. The settings hold no address, so make a
    /// new client for another server.
    ///
    /// The encryption keys stay, because they say who must not get plain text. Make a new client for
    /// an account with keys of its own.
    ///
    /// ```
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.update_config(Config::new("othernick"));
    /// assert_eq!(client.nick(), "othernick");
    /// ```
    pub fn update_config(&mut self, config: Config) {
        self.link.next_config = Some(config);
        if self.link.transport == Transport::Down {
            self.adopt_next_config();
        }
    }

    fn adopt_next_config(&mut self) {
        if let Some(config) = self.link.next_config.take() {
            let config = config.with_defaults();
            if config.leaves_identity_of(&self.config) {
                self.forget_identity();
            }
            self.config = config;
            self.model.set_retention(self.config.retention);
            self.model.me.nick.clone_from(&self.config.nick);
        }
    }

    /// Forget what belongs to the account we had, before we connect as someone else.
    fn forget_identity(&mut self) {
        self.account = AccountRequests::default();
        self.channel_keys.clear();
        self.away = None;
        self.monitor = WatchList::default();
        self.markers = Markers::default();
        self.model.forget_conversations();
        let channels: Vec<_> = self.model.channels().map(|(key, _)| key.clone()).collect();
        for channel in channels {
            self.forget_channel(&channel);
        }
    }

    /// Give up on this connection: the host closes it, and nothing starts another one until the host
    /// changes something and calls [`Client::reconnect_now`].
    pub(super) fn stop(&mut self) {
        self.abandon(AfterLoss::StayDown);
    }

    /// End this connection: nothing more is sent or read on it, and the host closes it.
    pub(super) fn abandon(&mut self, after_loss: AfterLoss) {
        self.link.after_loss = after_loss;
        self.link.halted = true;
        self.phase = ConnectionPhase::Disconnected;
        self.forget_login();
        self.held_joins.clear();
        self.abandon_requests();
        self.timers.clear(&Deadline::PingKeepalive);
        self.timers.clear(&Deadline::DeadLink);
        self.events.push_back(Event::LinkDead);
    }

    /// Connect again without waiting.
    ///
    /// With no link this sends [`Event::ReconnectAfter`] with no delay, which replaces the wait the
    /// host may be in. With a link it sends [`Event::LinkDead`] first, so the host closes that one.
    /// This also ends the pause after a [`Command::Quit`](crate::Command::Quit) or a failed login.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Event};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.reconnect_now();
    /// assert_eq!(client.poll_event(), Some(Event::ReconnectAfter { after_ms: 0 }));
    /// ```
    pub fn reconnect_now(&mut self) {
        self.link.backoff.reset();
        if self.link.transport == Transport::Down {
            self.ask_to_reconnect(0);
        } else {
            self.abandon(AfterLoss::ReconnectAtOnce);
        }
    }

    /// Ask the server for a sign of life now, and give up on the link soon if none comes.
    ///
    /// A host calls this when its app resumes or the network changes, because a link that died in
    /// the meantime still looks open. It ends in [`Event::LinkDead`] or in nothing at all.
    ///
    /// While the host waits for a retry this asks for one now, like [`Client::reconnect_now`].
    pub fn check_link(&mut self, now: Now) {
        self.set_clocks(now);
        if self.link.transport == Transport::Down {
            if self.link.after_loss == AfterLoss::Retrying {
                self.reconnect_now();
            }
            return;
        }
        if self.link.halted {
            return;
        }
        self.timers.clear(&Deadline::PingKeepalive);
        // a server that holds back what we sent answers our PING only after it
        self.ping(if self.sending.is_unanswered() {
            DEAD_LINK_MS
        } else {
            CHECK_LINK_MS
        });
    }

    /// Ask for a sign of life, and take the link for dead when none comes in this time.
    pub(super) fn ping(&mut self, wait_ms: u64) {
        let ping = RawMessage::new("PING", [self.nick().to_string()]);
        self.write_counted(&ping, false);
        self.timers.set(
            Deadline::DeadLink,
            self.monotonic_ms.saturating_add(wait_ms),
        );
    }

    pub(super) fn set_clocks(&mut self, now: Now) {
        self.monotonic_ms = now.monotonic_ms;
        self.wall_clock.set(now.unix_ms);
    }

    /// The time the host told us last.
    pub(super) fn clock(&self) -> Now {
        Now {
            monotonic_ms: self.monotonic_ms,
            unix_ms: self.wall_clock.latest_ms(),
        }
    }

    /// A server that lets us in and drops us at once keeps the waits growing, so only a connection
    /// that lasted ends them.
    pub(super) fn arm_steady_link(&mut self) {
        self.timers.set(
            Deadline::SteadyLink,
            self.monotonic_ms.saturating_add(STEADY_LINK_MS),
        );
    }

    pub(super) fn arm_keepalive(&mut self) {
        self.timers.clear(&Deadline::DeadLink);
        self.timers.set(
            Deadline::PingKeepalive,
            self.monotonic_ms.saturating_add(PING_KEEPALIVE_MS),
        );
    }

    /// Drop everything that was only true on the connection that just ended.
    pub(super) fn forget_connection(&mut self) {
        #[cfg(feature = "voice")]
        self.end_call(crate::call::CallEnd::Disconnected);
        self.phase = ConnectionPhase::Disconnected;
        // a line written for one connection means something else to the next one, so none of them
        // outlives it
        self.outbox.clear();
        self.partial.clear();
        self.discarding = false;
        self.batches.drop_all();
        self.caps = Capabilities::default();
        self.forget_login();
        self.forget_account_requests();
        self.bouncer_networks.clear();
        self.persistence = None;
        self.held_joins.clear();
        self.link.listed = false;
        self.link.introduced = false;
        self.link.halted = false;
        self.link.casemapping_is_settled = false;
        self.adopt_next_config();
        self.model.me.account = None;
        self.model.me.away = None;
        self.model.me.modes.clear();
        #[cfg(feature = "obby")]
        {
            self.commands = crate::extensions::Commands::default();
        }
        self.nick_refusals = 0;
        self.asked_nick_back = false;
        self.keep_this_nick();
        self.monitor.forget_presence();
        self.model.forget_whois();
        #[cfg(feature = "obby")]
        self.bots.forget();
        #[cfg(feature = "obby")]
        self.forget_services();
        // who was in a channel, and its modes, are only true while we are connected to hear about
        // them. The messages stay, because they happened
        for (_, channel) in self.model.channels_mut() {
            channel.members.clear();
            channel.modes.clear();
            channel.named_modes.clear();
            channel.has_all_modes = false;
        }
        self.model.forget_identities();
        #[cfg(feature = "e2ee")]
        self.encryption_disconnected();
        self.pending_joins.clear();
        if self.timers.is_set(&Deadline::ChannelList) {
            self.end_channel_list(SendFailure::Disconnected);
        }
        self.listings = Listings::default();
        self.named_modes = NamedModes::default();
        self.markers.reset();
        self.abandon_requests();
        self.timers.clear(&Deadline::Enter);
        self.timers.clear(&Deadline::PingKeepalive);
        self.timers.clear(&Deadline::DeadLink);
        self.timers.clear(&Deadline::SteadyLink);
    }

    /// End every message and history request, because nothing can answer them any more.
    fn abandon_requests(&mut self) {
        self.catching_up = CatchingUp::Idle;
        self.pacer.clear();
        self.abandon_sends();
        self.abandon_history();
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{events, sent};
    use super::*;
    use crate::{Command, ModelChange, Parted, Registration, SaslCredentials, SendOptions};

    fn at(ms: u64) -> Now {
        Now {
            monotonic_ms: ms,
            unix_ms: 1_700_000_000_000 + ms,
        }
    }

    fn delays(client: &mut Client) -> Vec<u64> {
        events(client)
            .into_iter()
            .filter_map(|event| match event {
                Event::ReconnectAfter { after_ms } => Some(after_ms),
                _ => None,
            })
            .collect()
    }

    fn registered() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        sent(&mut client);
        events(&mut client);
        client
    }

    #[test]
    fn a_command_without_a_link_is_refused_or_remembered() {
        let mut client = registered();
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", at(1));
        client.handle_disconnected();
        events(&mut client);
        let nick = || "bob".to_string();
        let channel = || "#new".to_string();
        for command in [
            Command::Join {
                channel: channel(),
                key: None,
            },
            Command::Part {
                channel: channel(),
                reason: None,
            },
            Command::SetNick { nick: nick() },
            Command::SetTopic {
                id: None,
                channel: channel(),
                topic: None,
            },
            Command::Kick {
                id: None,
                channel: channel(),
                nick: nick(),
                reason: None,
            },
            Command::Whois { nick: nick() },
            Command::RedactMessage {
                target: channel(),
                msgid: "a".into(),
                reason: None,
            },
            Command::SendRawLine {
                line: "LUSERS".into(),
            },
        ] {
            client.send(command.clone(), at(2));
            let refused = Event::CommandRefused {
                command: super::super::checks::name(&command).into(),
                reason: crate::Refusal::Disconnected,
            };
            assert_eq!(events(&mut client), [refused], "{command:?}");
        }
        let away = Some("asleep".to_string());
        client.send(Command::SetAway { message: away }, at(3));
        client.send(
            Command::WatchNicks {
                nicks: [nick()].into(),
            },
            at(3),
        );
        assert_eq!(events(&mut client), []);
        let held = Command::Part {
            channel: "#obby".into(),
            reason: None,
        };
        client.send(held, at(3));
        assert!(matches!(
            events(&mut client).as_slice(),
            [Event::ModelChanged {
                change: ModelChange::ChannelParted { .. }
            }]
        ));
        assert_eq!(sent(&mut client), "");

        client.handle_connected(true, at(4));
        client.handle_bytes(
            b":s 001 me :Welcome\r\n:s 005 me MONITOR=9 :ok\r\n:s 422 me :-\r\n",
            at(5),
        );
        let sent = sent(&mut client);
        assert!(
            sent.contains("AWAY asleep") && sent.contains("MONITOR + bob"),
            "{sent}"
        );
    }

    #[test]
    fn a_line_never_outlives_the_connection_it_was_written_for() {
        let mut client = registered();
        client.send(
            Command::Send {
                id: 1,
                target: "#c".into(),
                text: "said to the old link".into(),
                options: SendOptions::default(),
            },
            client.clock(),
        );
        client.handle_disconnected();
        assert_eq!(sent(&mut client), "");

        client.send(
            Command::Send {
                id: 2,
                target: "#c".into(),
                text: "said while offline".into(),
                options: SendOptions::default(),
            },
            client.clock(),
        );
        client.handle_connected(true, client.clock());
        assert_eq!(
            sent(&mut client),
            "CAP LS 302\r\nNICK me\r\nUSER me 0 * me\r\n"
        );
    }

    #[test]
    fn half_a_line_never_joins_the_next_connection() {
        let mut client = registered();
        client.handle_bytes(b"PING :old", client.clock());
        client.handle_disconnected();
        client.handle_connected(true, client.clock());
        sent(&mut client);
        client.handle_bytes(b"PING :new\r\n", client.clock());
        assert_eq!(sent(&mut client), "PONG new\r\n");
    }

    #[test]
    fn the_wait_grows_until_a_server_lets_us_in() {
        let mut client = Client::new(Config::new("me"));
        let mut waits = Vec::new();
        for _ in 0..3 {
            client.handle_connected(true, client.clock());
            client.handle_disconnected();
            waits.extend(delays(&mut client));
        }
        assert_eq!(waits, [2_000, 4_000, 8_000]);

        let mut lasts = |ms| {
            client.handle_connected(true, client.clock());
            client.tick(at(0));
            client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
            client.tick(at(ms));
            client.handle_disconnected();
            delays(&mut client)
        };
        assert_eq!(lasts(STEADY_LINK_MS - 1), [16_000]);
        assert_eq!(lasts(STEADY_LINK_MS), [2_000]);
    }

    #[test]
    fn we_never_stop_trying() {
        let mut client = Client::new(Config::new("me"));
        for _ in 0..200 {
            client.handle_disconnected();
        }
        let waits = delays(&mut client);
        assert_eq!((waits.len(), waits[199]), (200, 300_000));
    }

    #[test]
    fn one_lost_link_asks_for_one_reconnect() {
        let mut client = registered();
        client.handle_disconnected();
        assert_eq!(delays(&mut client), [2_000]);
        client.tick(at(10_000));
        assert_eq!(delays(&mut client), [] as [u64; 0]);
        assert_eq!(client.poll_timeout(), None);
    }

    #[test]
    fn leaving_on_purpose_never_comes_back_by_itself() {
        let mut client = registered();
        client.send(Command::Quit { reason: None }, client.clock());
        client.handle_disconnected();
        assert_eq!(events(&mut client), [] as [Event; 0]);

        client.reconnect_now();
        assert_eq!(delays(&mut client), [0]);
    }

    #[test]
    fn reconnecting_now_drops_a_live_link_first() {
        let mut client = registered();
        client.reconnect_now();
        client.handle_bytes(b":s PONG s :me\r\n:s PING :late\r\n", client.clock());
        client.tick(at(PING_KEEPALIVE_MS));
        assert_eq!(events(&mut client), [Event::LinkDead]);
        assert_eq!(sent(&mut client), "", "the old link is over");
        client.handle_disconnected();
        assert_eq!(delays(&mut client), [0]);

        client.handle_connected(true, client.clock());
        client.handle_disconnected();
        assert_eq!(
            delays(&mut client),
            [2_000],
            "only one connection is hurried"
        );
    }

    #[test]
    fn new_settings_apply_to_the_next_connection() {
        let mut client = registered();
        client.update_config(Config::new("other"));
        assert_eq!(client.nick(), "me", "the server still knows us as this");
        client.handle_disconnected();
        client.handle_connected(true, client.clock());
        assert_eq!(
            sent(&mut client),
            "CAP LS 302\r\nNICK other\r\nUSER other 0 * other\r\n"
        );
    }

    /// A client that logs in as alice, and is in a channel with a key.
    fn settled(config: Config) -> Client {
        let mut client = registered();
        client.update_config(config);
        client.handle_disconnected();
        let staff = client.isupport.fold("#staff");
        client.channel_keys.insert(staff, "opensesame".into());
        let nicks = alloc::vec!["amy".to_string()];
        client.send(Command::WatchNicks { nicks }, client.clock());
        client.handle_bytes(
            b":me!u@h JOIN #staff\r\n:amy!u@h PRIVMSG me :just between us\r\n",
            client.clock(),
        );
        events(&mut client);
        client
    }

    fn as_alice() -> Config {
        let mut config = Config::new("me");
        config.sasl = Some(SaslCredentials::Password {
            username: "alice".into(),
            password: "hunter2".into(),
        });
        config
    }

    #[test]
    fn another_account_starts_without_the_chats_of_the_last_one() {
        let mut bob = Config::new("me");
        bob.sasl = Some(SaslCredentials::Passkey {
            username: "bob".into(),
        });
        let mut network = as_alice();
        network.bouncer_network = Some("42".into());
        for config in [bob, network, Config::new("me")] {
            let mut client = settled(as_alice());
            client.update_config(config);
            assert_eq!(
                events(&mut client),
                [Event::ModelChanged {
                    change: ModelChange::ChannelParted {
                        channel: "#staff".into(),
                        why: Parted::Left,
                    }
                }]
            );
            assert_eq!(client.targets(), []);
            assert!(client.person("amy").is_none());
            assert!(client.channel_keys.is_empty());
            assert_eq!(client.state().watched, []);
        }
    }

    #[test]
    fn the_same_account_keeps_its_channels() {
        let mut changed_password = as_alice();
        changed_password.sasl = Some(SaslCredentials::Scram {
            username: "Alice".into(),
            password: "new".into(),
        });
        let mut registers = Config::new("me");
        registers.register = Some(Registration {
            account: Some("alice".into()),
            email: None,
            password: "hunter2".into(),
        });
        for (before, after) in [
            (as_alice(), changed_password),
            (registers, as_alice()),
            (Config::new("me"), as_alice()),
        ] {
            let mut client = settled(before);
            client.update_config(after);
            assert_eq!(events(&mut client), [] as [Event; 0]);
            assert_eq!(client.channel_keys.len(), 1);
            assert_eq!(client.targets().len(), 2);
            assert_eq!(client.state().watched.len(), 1);
        }
    }

    #[test]
    fn a_checked_link_that_stays_silent_is_dead_within_seconds() {
        let mut client = registered();
        let resumed = 3_600_000;
        client.check_link(at(resumed));
        assert_eq!(sent(&mut client), "PING me\r\n");

        client.tick(at(resumed + CHECK_LINK_MS - 1));
        assert_eq!(events(&mut client), [] as [Event; 0]);
        client.tick(at(resumed + CHECK_LINK_MS));
        assert_eq!(events(&mut client), [Event::LinkDead]);
    }

    #[test]
    fn a_checked_link_gets_its_full_wait_while_the_server_holds_back_our_messages() {
        let mut client = registered();
        client.tick(at(0));
        client.send(
            Command::Send {
                id: 1,
                target: "bob".into(),
                text: "hi".into(),
                options: SendOptions::default(),
            },
            client.clock(),
        );
        client.check_link(at(1_000));
        client.tick(at(DEAD_LINK_MS));
        assert!(!events(&mut client).contains(&Event::LinkDead));
        client.tick(at(1_000 + DEAD_LINK_MS));
        assert!(events(&mut client).contains(&Event::LinkDead));
    }

    #[test]
    fn deadlines_count_from_the_connection() {
        let mut client = Client::new(Config::new("me"));
        let opened = 3_600_000;
        client.handle_connected(true, at(opened));
        assert_eq!(client.poll_timeout(), Some(opened + PING_KEEPALIVE_MS));
    }

    #[test]
    fn a_line_without_a_time_has_the_time_it_arrived() {
        let mut client = registered();
        client.handle_bytes(b":bob!u@h PRIVMSG me :hi\r\n", at(60_000));
        let times = client.messages("bob", None, 9).into_iter();
        let times: Vec<u64> = times.map(|message| message.key.time_ms).collect();
        assert_eq!(times, [at(60_000).unix_ms]);
    }

    #[test]
    fn an_answer_read_after_the_deadline_keeps_the_link() {
        let mut client = registered();
        client.tick(at(PING_KEEPALIVE_MS));
        assert_eq!(sent(&mut client), "PING me\r\n");
        let woke = at(3_600_000);
        client.handle_bytes(b":s PONG s :me\r\n", woke);
        client.tick(woke);
        assert_eq!(events(&mut client), [] as [Event; 0]);
        let next = woke.monotonic_ms + PING_KEEPALIVE_MS;
        assert_eq!(client.poll_timeout(), Some(next));
    }

    #[test]
    fn a_deadline_that_passed_waits_for_the_tick() {
        let mut client = registered();
        let woke = at(3_600_000);
        client.send(Command::SetNick { nick: "bob".into() }, woke);
        assert_eq!(sent(&mut client), "NICK bob\r\n");
        assert_eq!(client.poll_timeout(), Some(PING_KEEPALIVE_MS), "due now");
        client.tick(woke);
        assert_eq!(sent(&mut client), "PING me\r\n");
    }

    #[test]
    fn a_checked_link_that_answers_goes_on() {
        let mut client = registered();
        client.check_link(at(3_600_000));
        client.handle_bytes(b":s PONG s :me\r\n", client.clock());
        client.tick(at(3_600_000 + CHECK_LINK_MS));
        assert_eq!(events(&mut client), [] as [Event; 0]);
    }

    #[test]
    fn checking_while_a_retry_waits_asks_for_it_now() {
        let mut client = registered();
        for _ in 0..3 {
            client.handle_disconnected();
        }
        assert_eq!(delays(&mut client), [2_000, 4_000, 8_000]);
        client.check_link(at(1));
        assert_eq!(delays(&mut client), [0]);
        client.handle_disconnected();
        assert_eq!(delays(&mut client), [2_000], "the waits start again");
    }

    #[test]
    fn checking_does_nothing_where_no_connection_is_wanted() {
        let fresh = Client::new(Config::new("me"));
        let mut left = registered();
        left.send(Command::Quit { reason: None }, left.clock());
        left.handle_disconnected();
        let mut gave_up = registered();
        gave_up.handle_disconnected();
        gave_up.send(Command::Quit { reason: None }, gave_up.clock());
        for mut client in [fresh, left, gave_up] {
            events(&mut client);
            sent(&mut client);
            client.check_link(at(1));
            assert_eq!(sent(&mut client), "");
            assert_eq!(events(&mut client), [] as [Event; 0]);
            assert_eq!(client.poll_timeout(), None);
        }
    }
}
