//! Opening a connection, capability negotiation, and the nick we register with.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

use super::link::{AfterLoss, Transport};
use super::{Client, Event, Phase};
use crate::command::Command;
use crate::sasl::SaslFailure;

/// How many bytes of names one `CAP REQ` carries, which leaves the server room to repeat them.
const MAX_REQUEST: usize = 300;

impl Client {
    /// Tell the engine the transport is up. This queues the registration burst.
    ///
    /// The host calls this once the socket is open and the TLS handshake, if any, has finished. The
    /// engine has no way to know that on its own.
    ///
    /// Call [`Client::tick`] right after it, before the first [`Client::handle_bytes`]. The deadlines
    /// of this connection count from that tick, and it gives the time to a message the server sends
    /// without one.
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
        // the last time we heard may be hours old, or the host's clock may have started long before
        // us, so the first tick on this link sets its deadlines again
        self.clock_is_stale = true;
        self.phase = Phase::Negotiating;
        self.model.me.nick.clone_from(&self.config.nick);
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
    pub(super) fn introduce_ourselves(&mut self) {
        if core::mem::replace(&mut self.link.introduced, true) {
            return;
        }
        if let Some(password) = self.config.password.clone() {
            self.send_line(&Message::new("PASS", [password.expose()]));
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
        if self.phase == Phase::Registered {
            return;
        }
        if self.login_is_missing() {
            self.fail_login(SaslFailure::Unfinished);
            return;
        }
        self.phase = Phase::Registered;
        #[cfg(feature = "voice")]
        self.welcome_calls(message);
        self.arm_steady_link();
        if let Some(nick) = message.param(0) {
            self.model.me.nick = nick.to_string();
        }
        self.events.push_back(Event::Registered {
            nick: self.nick().to_string(),
        });
        self.pacer.refill();
        self.plan_nick_reclaim();
        self.register_after_welcome();
        if !self.is_registering() {
            self.enter_channels();
        }
    }

    /// Go back to where we were, and join what the host asked for in the meantime.
    pub(super) fn enter_channels(&mut self) {
        self.resume();
        for (channel, key) in core::mem::take(&mut self.held_joins) {
            self.command(Command::Join { channel, key });
        }
        #[cfg(feature = "e2ee")]
        self.encryption_connected();
    }

    /// Tell the host what an `sts` policy asks for. True when it asks for an encrypted link and this
    /// one is not, which ends this connection even for a person who trusts the server in the clear.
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
            let seconds = key("duration").and_then(|value| value.parse::<u64>().ok());
            let duration_s = seconds.map(|seconds| u32::try_from(seconds).unwrap_or(u32::MAX));
            (None, duration_s)
        } else {
            let port = key("port").and_then(|value| value.parse().ok());
            (port.filter(|port| *port != 0), None)
        };
        if port.is_none() && duration_s.is_none() {
            return false;
        }
        self.events.push_back(Event::StsPolicy { port, duration_s });
        let leaves = port.is_some() && self.phase == Phase::Negotiating;
        if leaves {
            self.abandon(AfterLoss::Wait);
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
            "NAK" => self.handle_refused_request(list),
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
        // servers slow a client down for every line it sends, so we ask for many at once
        let mut line = String::new();
        for name in wanted {
            if !line.is_empty() && line.len() + name.len() >= MAX_REQUEST {
                self.request_capabilities(core::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&name);
        }
        self.request_capabilities(line);
    }

    fn request_capabilities(&mut self, names: String) {
        self.send_line(&Message::new("CAP", ["REQ".to_string(), names]));
    }

    /// A server refuses a whole line for one name on it, so we ask again for each name alone.
    fn handle_refused_request(&mut self, list: &str) {
        let refused: Vec<String> = list
            .split_whitespace()
            .filter(|name| self.caps.is_pending(name))
            .map(ToString::to_string)
            .collect();
        if refused.len() > 1 {
            for name in refused {
                self.request_capabilities(name);
            }
            return;
        }
        self.caps.reject(list);
        self.finish_negotiation_if_settled();
    }

    pub(super) fn finish_negotiation_if_settled(&mut self) {
        if self.phase != Phase::Negotiating || !self.caps.settled() {
            return;
        }
        if !self.login_is_settled() {
            return;
        }
        self.introduce_ourselves();
        if !self.bind_bouncer_network() {
            return;
        }
        self.phase = Phase::Registering;
        self.send_line(&Message::new("CAP", ["END"]));
    }
}
