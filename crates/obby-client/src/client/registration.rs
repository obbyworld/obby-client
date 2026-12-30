//! Opening a connection, capability negotiation, and the nick we register with.

use alloc::string::ToString;
use obby_proto::Message;

use super::link::{AfterLoss, Transport};
use super::{Client, Event, Phase};
use crate::sasl::SaslFailure;

impl Client {
    /// Tell the engine the transport is up. This queues the registration burst.
    ///
    /// The host calls this once the socket is open and the TLS handshake, if any, has finished. The
    /// engine has no way to know that on its own.
    ///
    /// `secure` says whether the link is encrypted and the server's certificate was checked. Without
    /// it no password leaves this engine, unless [`super::Config::allow_insecure_login`] says so. A
    /// link that never leaves the machine, such as a unix socket, counts as secure.
    ///
    /// The nick and the user name go out at once, or after the login when there is one.
    ///
    /// ```
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_connected(true);
    ///
    /// let mut sent = Vec::new();
    /// while let Some(bytes) = client.poll_transmit() {
    ///     sent.extend_from_slice(&bytes);
    /// }
    /// assert!(sent.starts_with(b"CAP LS 302\r\n"));
    /// assert!(sent.ends_with(b"USER mynick 0 * mynick\r\n"));
    /// ```
    pub fn handle_connected(&mut self, secure: bool) {
        self.forget_connection();
        self.link.transport = if secure {
            Transport::Encrypted
        } else {
            Transport::InTheClear
        };
        self.link.after_loss = AfterLoss::Wait;
        self.phase = Phase::Negotiating;
        self.set_own_nick(self.config.nick.clone());
        self.arm_keepalive();
        // CAP LS goes first so the server holds registration open while we negotiate
        self.send_line(&Message::new("CAP", ["LS", "302"]));
        if self.holds_registration() {
            self.arm_login();
        } else {
            self.introduce_ourselves();
        }
    }

    /// Send `NICK` and `USER`, with `PASS` in front because the server reads it when they arrive.
    fn introduce_ourselves(&mut self) {
        if core::mem::replace(&mut self.link.introduced, true) {
            return;
        }
        if let Some(password) = self.config.password.clone() {
            self.send_secret("PASS", alloc::vec![password.expose().to_string()]);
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

    /// `001`: the server let us in, under the nick it names.
    pub(super) fn handle_welcome(&mut self, message: &Message) {
        if self.login_is_missing() {
            self.fail_login(SaslFailure::Unfinished);
            return;
        }
        self.phase = Phase::Registered;
        #[cfg(feature = "voice")]
        self.welcome_calls(message);
        self.link.backoff.reset();
        if let Some(nick) = message.param(0) {
            self.set_own_nick(nick.to_string());
        }
        self.events.push_back(Event::Registered {
            nick: self.nick.clone(),
        });
        self.pacer.refill();
        self.resume();
        for (channel, key) in core::mem::take(&mut self.held_joins) {
            self.join(channel, key);
        }
    }

    /// Tell the host what an `sts` policy asks for. True when it asks for an encrypted link and this
    /// one is not, which ends this connection.
    fn heed_sts(&mut self, offered: &str) -> bool {
        let Some(policy) = offered
            .split_whitespace()
            .find_map(|token| token.strip_prefix("sts="))
        else {
            return false;
        };
        let key = |name: &str| {
            policy
                .split(',')
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        };
        // the specification has each kind of link read only its own half of the policy
        let (port, duration_s) = if self.link.transport == Transport::Encrypted {
            (None, key("duration").and_then(|value| value.parse().ok()))
        } else {
            let port = key("port").and_then(|value| value.parse().ok());
            (port.filter(|port| *port != 0), None)
        };
        if port.is_none() && duration_s.is_none() {
            return false;
        }
        self.events.push_back(Event::StsPolicy { port, duration_s });
        let leaves =
            port.is_some() && self.phase == Phase::Negotiating && !self.config.allow_insecure_login;
        if leaves {
            self.stop();
        }
        leaves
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
            "LS" | "NEW" => {
                self.caps.advertise(list);
                if self.heed_sts(list) || more_to_come {
                    return;
                }
                self.link.listed = true;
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
        if !self.login_is_settled() {
            return;
        }
        self.introduce_ourselves();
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
        self.set_own_nick(trying.clone());
        self.events.push_back(Event::NickInUse {
            refused,
            trying: trying.clone(),
        });
        self.send_line(&Message::new("NICK", [trying]));
    }
}
