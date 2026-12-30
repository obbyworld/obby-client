//! Telling the server where to push what we miss, through `draft/webpush`.
//!
//! The host subscribes with the platform, using the key in [`super::Services::push_key`].

use alloc::string::{String, ToString};
use obby_proto::Message;

use super::request::{Refusal, Request};
use super::{Client, Event};
use crate::command::Command;
use crate::extensions::is_safe_service_url;

const PUSH: &[&str] = &["draft/webpush", "soju.im/webpush"];

impl Client {
    /// Ask the server to push to this address what we miss. `p256dh` and `auth` are the keys of the
    /// subscription, in base64url.
    ///
    /// The answer is an [`Event::PushRegistered`], or an [`Event::ServerReply`] about `WEBPUSH`.
    pub fn register_push(
        &mut self,
        endpoint: impl Into<String>,
        p256dh: impl Into<String>,
        auth: impl Into<String>,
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

    pub(super) fn send_push_registration(&mut self, endpoint: &str, p256dh: &str, auth: &str) {
        let is_key = |key: &str| {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_=".contains(&byte))
        };
        if !is_safe_service_url(endpoint) || !is_key(p256dh) || !is_key(auth) {
            self.refuse_request("WEBPUSH", Refusal::Invalid);
            return;
        }
        let keys = alloc::format!("p256dh={p256dh};auth={auth}");
        self.request(Request::new(PUSH, "WEBPUSH", ["REGISTER", endpoint, &keys]));
    }

    pub(super) fn send_push_removal(&mut self, endpoint: &str) {
        self.request(Request::new(PUSH, "WEBPUSH", ["UNREGISTER", endpoint]));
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
    use super::super::{Config, Severity};
    use super::*;

    const ENDPOINT: &str = "https://push.example/send/abc";

    #[test]
    fn a_push_address_is_registered_and_removed() {
        for capability in PUSH {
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
        let long = alloc::format!("https://push.example/{}", "a".repeat(500));
        for (endpoint, p256dh) in [
            ("http://push.example/a", "key"),
            ("https://push.example/a b", "key"),
            ("https://push.example/a\r\nQUIT", "key"),
            (ENDPOINT, "key;auth=other"),
            (ENDPOINT, ""),
            (long.as_str(), "key"),
        ] {
            let mut client = welcomed(Config::new("me"), "draft/webpush");
            client.register_push(endpoint, p256dh, "secret");
            assert_eq!(sent(&mut client), "", "{endpoint} {p256dh}");
            assert_eq!(
                events(&mut client),
                [Event::RequestRefused {
                    command: "WEBPUSH".into(),
                    reason: Refusal::Invalid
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
