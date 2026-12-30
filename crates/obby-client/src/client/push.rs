//! Telling the server where to push what we miss, through `draft/webpush`.
//!
//! The host subscribes with the platform, using the key in [`super::Services::push_key`].

use alloc::string::{String, ToString};
use obby_proto::Message;

use super::{Client, Event};
use crate::command::Command;
use crate::secret::Secret;

impl Client {
    /// Ask the server to push to this address what we miss. `p256dh` and `auth` are the keys of the
    /// subscription, in base64url.
    ///
    /// The answer is an [`Event::PushRegistered`], or an [`Event::ServerReply`] about `WEBPUSH`.
    pub fn register_push(
        &mut self,
        endpoint: impl Into<String>,
        p256dh: impl Into<String>,
        auth: impl Into<Secret>,
    ) {
        self.command(Command::RegisterPush {
            endpoint: endpoint.into(),
            p256dh: p256dh.into(),
            auth: auth.into(),
        });
    }

    /// Ask the server to push nothing more to this address.
    ///
    /// The answer is an [`Event::PushUnregistered`].
    pub fn unregister_push(&mut self, endpoint: impl Into<String>) {
        self.command(Command::UnregisterPush {
            endpoint: endpoint.into(),
        });
    }

    pub(super) fn handle_push(&mut self, message: &Message) -> bool {
        let (true, Some(verb), Some(endpoint)) =
            (message.is("WEBPUSH"), message.param(0), message.param(1))
        else {
            return false;
        };
        let endpoint = endpoint.to_string();
        self.events
            .push_back(match verb.to_ascii_uppercase().as_str() {
                "REGISTER" => Event::PushRegistered { endpoint },
                "UNREGISTER" => Event::PushUnregistered { endpoint },
                _ => return false,
            });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{events, hears, sent, welcomed};
    use super::super::{Config, Refusal, Severity};
    use super::*;

    const ENDPOINT: &str = "https://push.example/send/abc";

    #[test]
    fn a_push_address_is_registered_and_removed() {
        for capability in ["draft/webpush", "soju.im/webpush"] {
            let mut client = welcomed(Config::new("me"), capability);
            client.register_push(ENDPOINT, "Bkey_-", "secret");
            assert_eq!(
                sent(&mut client),
                "WEBPUSH REGISTER https://push.example/send/abc p256dh=Bkey_-;auth=secret\r\n"
            );
            hears(
                &mut client,
                &alloc::format!(":s WEBPUSH REGISTER {ENDPOINT}"),
            );

            client.unregister_push(ENDPOINT);
            assert_eq!(
                sent(&mut client),
                "WEBPUSH UNREGISTER https://push.example/send/abc\r\n"
            );
            hears(
                &mut client,
                &alloc::format!(":s WEBPUSH UNREGISTER {ENDPOINT}"),
            );
            assert_eq!(
                events(&mut client),
                [
                    Event::PushRegistered {
                        endpoint: ENDPOINT.into()
                    },
                    Event::PushUnregistered {
                        endpoint: ENDPOINT.into()
                    }
                ]
            );
        }
    }

    #[test]
    fn a_registration_the_server_would_misread_is_not_sent() {
        for (endpoint, p256dh, argument) in [
            ("http://push.example/a", "key", "endpoint"),
            ("https://push.example/a b", "key", "endpoint"),
            ("https://push.example/a\r\nQUIT", "key", "endpoint"),
            (ENDPOINT, "key;auth=other", "p256dh"),
            (ENDPOINT, "", "p256dh"),
        ] {
            let mut client = welcomed(Config::new("me"), "draft/webpush");
            client.register_push(endpoint, p256dh, "secret");
            assert_eq!(sent(&mut client), "", "{endpoint} {p256dh}");
            assert_eq!(
                events(&mut client),
                [Event::CommandRefused {
                    command: "register_push".into(),
                    reason: Refusal::Invalid {
                        argument: argument.into()
                    }
                }]
            );
        }
    }

    #[test]
    fn a_refused_push_address_reaches_the_host_as_the_server_says_it() {
        let mut client = welcomed(Config::new("me"), "draft/webpush");
        hears(
            &mut client,
            ":s FAIL WEBPUSH INVALID_PARAMS REGISTER :Invalid endpoint",
        );
        assert!(matches!(
            events(&mut client).as_slice(),
            [Event::ServerReply { severity: Severity::Fail, command, code, .. }]
                if command == "WEBPUSH" && code == "INVALID_PARAMS"
        ));
    }
}
