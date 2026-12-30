//! Opening a connection, capability negotiation, and the nick we register with.

use alloc::string::ToString;
use obby_proto::Message;

use super::markers::Markers;
use super::{Client, Event, Phase};
use crate::caps::Capabilities;
use crate::sasl::SaslState;
use crate::timer::Deadline;

impl Client {
    /// Tell the engine the transport is up. This queues the registration burst.
    ///
    /// The host calls this once the socket is open and the TLS handshake, if any, has finished. The
    /// engine has no way to know that on its own.
    ///
    /// ```
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_connected();
    ///
    /// let mut sent = Vec::new();
    /// while let Some(bytes) = client.poll_transmit() {
    ///     sent.extend_from_slice(&bytes);
    /// }
    /// assert!(sent.starts_with(b"CAP LS 302\r\n"));
    /// assert!(sent.ends_with(b"USER mynick 0 * mynick\r\n"));
    /// ```
    pub fn handle_connected(&mut self) {
        self.phase = Phase::Negotiating;
        self.backoff.reset();
        self.timers.clear(&Deadline::Reconnect);
        self.arm_keepalive();
        // CAP LS goes first so the server holds registration open while we negotiate. PASS has to
        // precede NICK and USER, and NICK and USER may be sent during negotiation.
        self.send_line(&Message::new("CAP", ["LS", "302"]));
        if let Some(password) = self.config.password.clone() {
            self.send_line(&Message::new("PASS", [password]));
        }
        self.send_line(&Message::new("NICK", [self.config.nick.clone()]));
        self.send_line(&Message::new(
            "USER",
            [
                self.config.username.clone(),
                "0".to_string(),
                "*".to_string(),
                self.config.realname.clone(),
            ],
        ));
    }

    /// Tell the engine its transport died. The model survives, so a reconnect can resume from it.
    ///
    /// The engine decides when to try again and says so with [`Event::ReconnectAfter`]. The host owns
    /// every socket, and this is the only thing it has to report.
    pub fn handle_disconnected(&mut self) {
        #[cfg(feature = "voice")]
        self.end_call(crate::call::CallEnd::Disconnected);
        self.phase = Phase::Disconnected;
        self.batches.drop_all();
        self.caps = Capabilities::default();
        self.sasl = SaslState::default();
        self.monitor.forget_presence();
        self.model.forget_whois();
        #[cfg(feature = "obby")]
        self.bots.forget();
        // who was in a channel is only true while we are connected to hear about it. The messages
        // stay, because they happened; the member lists do not, because they are a live view
        for (_, channel) in self.model.channels_mut() {
            channel.members.clear();
        }
        self.pending_joins.clear();
        // what was meant for this link must not open the next one
        self.outbox.clear();
        self.pacer.clear();
        self.markers = Markers::default();
        self.abandon_sends();
        self.catch_up.clear();
        self.timers.clear(&Deadline::CatchUp);
        self.timers.clear(&Deadline::PingKeepalive);
        self.timers.clear(&Deadline::DeadLink);
        match self.backoff.next_delay_ms() {
            Some(after_ms) => {
                self.timers.set(
                    Deadline::Reconnect,
                    self.monotonic_ms.saturating_add(after_ms),
                );
                self.events.push_back(Event::ReconnectAfter { after_ms });
            }
            None => self.events.push_back(Event::ReconnectAbandoned),
        }
    }

    pub(super) fn handle_cap(&mut self, message: &Message) {
        // CAP replies are `CAP <target> <subcommand> [*] :<list>`, where the `*` marks a
        // continuation and the list is the last parameter either way.
        let Some(subcommand) = message.param(1) else {
            return;
        };
        let list = message.trailing().unwrap_or_default();
        let more_to_come = message.param(2) == Some("*");

        match subcommand.to_ascii_uppercase().as_str() {
            "LS" => {
                self.caps.advertise(list);
                if !more_to_come {
                    self.request_wanted();
                }
            }
            "NEW" => {
                self.caps.advertise(list);
                self.request_wanted();
            }
            "DEL" => self.caps.withdraw(list),
            "ACK" => {
                let names = self.caps.acknowledge(list);
                if !names.is_empty() {
                    self.events
                        .push_back(Event::CapabilitiesAcknowledged { names });
                }
                self.finish_negotiation_if_settled();
            }
            "NAK" => {
                self.caps.reject(list);
                self.finish_negotiation_if_settled();
            }
            _ => {}
        }
    }

    fn request_wanted(&mut self) {
        let wanted = self.caps.to_request();
        if wanted.is_empty() {
            self.finish_negotiation_if_settled();
            return;
        }
        self.caps.requested(&wanted);
        // one REQ per line, and the server answers each atomically: all of a REQ is acked or none of
        // it is, so a rejected capability never takes the rest of the line down with it
        for name in wanted {
            self.send_line(&Message::new("CAP", ["REQ".to_string(), name]));
        }
    }

    pub(super) fn finish_negotiation_if_settled(&mut self) {
        if self.phase != Phase::Negotiating || !self.caps.settled() {
            return;
        }
        if self.start_sasl_if_wanted() || self.sasl.in_flight() {
            return;
        }
        self.phase = Phase::Registering;
        self.send_line(&Message::new("CAP", ["END"]));
    }

    /// Walk the fallback nicks, then append underscores. Only during registration: after `001` the
    /// host asked for the rename and gets to decide what to do about it.
    pub(super) fn handle_nick_refused(&mut self, message: &Message) {
        if self.phase == Phase::Registered {
            self.events.push_back(Event::RawLine {
                message: message.clone(),
            });
            return;
        }
        let refused = message.param(1).unwrap_or(&self.nick).to_string();
        let trying = match self.config.alt_nicks.get(self.nick_attempt) {
            Some(alt) => alt.clone(),
            None => alloc::format!("{}_", self.nick),
        };
        self.nick_attempt += 1;
        self.nick.clone_from(&trying);
        self.model.me.nick.clone_from(&trying);
        self.events.push_back(Event::NickInUse {
            refused,
            trying: trying.clone(),
        });
        self.send_line(&Message::new("NICK", [trying]));
    }
}
