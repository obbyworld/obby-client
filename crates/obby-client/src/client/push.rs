//! Telling the server where to push what we miss, through `draft/webpush`.
//!
//! The host subscribes with the platform, using the key in [`super::Services::push_key`].

use alloc::string::ToString;
use obby_proto::Message;

use super::{Client, Event};

impl Client {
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
    use crate::Command;

    const ENDPOINT: &str = "https://push.example/send/abc";

    #[test]
    fn a_push_address_is_registered_and_removed() {
        for capability in ["draft/webpush", "soju.im/webpush"] {
            let mut client = welcomed(Config::new("me"), capability);
            client.command(
                Command::RegisterPush {
                    endpoint: ENDPOINT.into(),
                    p256dh: "Bkey_-".into(),
                    auth: "secret".into(),
                },
                client.clock(),
            );
            assert_eq!(
                sent(&mut client),
                "WEBPUSH REGISTER https://push.example/send/abc p256dh=Bkey_-;auth=secret\r\n"
            );
            hears(
                &mut client,
                &alloc::format!(":s WEBPUSH REGISTER {ENDPOINT}"),
            );

            client.command(
                Command::UnregisterPush {
                    endpoint: ENDPOINT.into(),
                },
                client.clock(),
            );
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
            client.command(
                Command::RegisterPush {
                    endpoint: endpoint.into(),
                    p256dh: p256dh.into(),
                    auth: "secret".into(),
                },
                client.clock(),
            );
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
