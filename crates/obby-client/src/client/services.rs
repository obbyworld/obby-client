//! The web services the server points us at, and the tokens it makes for them.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

use super::checks::MAX_VALUE;
use super::{Client, Event};
#[cfg(doc)]
use crate::Command;
use crate::extensions::is_safe_service_url;

/// How many addresses of each kind we keep.
const MAX_SERVICES: usize = 8;
/// The length of a web push key, a P-256 point in base64.
const PUSH_KEY_LEN: usize = 87;

/// Where the services of this server are.
///
/// Every address is https with no user name in it, or http on this machine. We leave out any other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Services {
    /// Where to upload files with a token from [`Command::GenerateToken`].
    pub file_host: Option<String>,
    /// Where to upload files with no login at all.
    pub open_file_hosts: Vec<String>,
    /// The services the server makes tokens for: the address of each, by its name.
    pub token_services: BTreeMap<String, String>,
    /// The key to subscribe to web push with.
    pub push_key: Option<String>,
}

fn safe(url: &str) -> Option<String> {
    (url.len() <= MAX_VALUE && is_safe_service_url(url)).then(|| url.to_string())
}

fn is_push_key(key: &str) -> bool {
    key.len() == PUSH_KEY_LEN
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

impl Client {
    /// Where the services of this server are. An [`Event::ServicesChanged`] says when it changed.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// Change what we know of the services, and tell the host when that made a difference.
    fn update_services(&mut self, update: impl FnOnce(&mut Services)) {
        let before = self.services.clone();
        update(&mut self.services);
        if self.services != before {
            // each event has every address, so a host needs only the newest
            self.events
                .retain(|event| !matches!(event, Event::ServicesChanged { .. }));
            self.events.push_back(Event::ServicesChanged {
                services: self.services.clone(),
            });
        }
    }

    /// An address belongs to the connection that named it, and so does a token we asked for there.
    pub(super) fn forget_services(&mut self) {
        self.tokens_asked.clear();
        self.update_services(|services| *services = Services::default());
    }

    /// Each value replaces the one before it, so a value we refuse leaves nothing behind.
    pub(super) fn note_service_token(&mut self, name: &str, value: Option<&str>) {
        let value = value.unwrap_or_default();
        self.update_services(|services| match name {
            "obby.world/FILEHOST" => {
                services.file_host = value.split_whitespace().find_map(safe);
            }
            "draft/FILEHOST" => {
                services.open_file_hosts = value
                    .split_whitespace()
                    .filter_map(safe)
                    .take(MAX_SERVICES)
                    .collect();
            }
            "VAPID" => {
                let key = value.trim_end_matches('=');
                services.push_key = is_push_key(key).then(|| key.to_string());
            }
            _ => {}
        });
    }

    /// `TOKEN GENERATE <service> <address> <token>` and `TOKEN SERVICE <service> <address>`.
    pub(super) fn handle_token(&mut self, message: &Message) -> bool {
        let (true, Some(verb), Some(service), Some(address)) = (
            message.is("TOKEN"),
            message.param(0),
            message.param(1),
            message.param(2),
        ) else {
            return false;
        };
        match (verb.to_ascii_uppercase().as_str(), message.param(3)) {
            ("GENERATE", Some(token)) => {
                // a token nobody asked for could belong to anybody
                if self.settle_token(service) {
                    self.events.push_back(Event::AuthToken {
                        service: service.to_string(),
                        endpoint: safe(address),
                        token: token.into(),
                    });
                }
            }
            ("SERVICE", _) => self.update_services(|services| {
                services.token_services.remove(service);
                if let Some(address) = safe(address)
                    && service.len() <= MAX_VALUE
                    && services.token_services.len() < MAX_SERVICES
                {
                    services.token_services.insert(service.to_string(), address);
                }
            }),
            _ => return false,
        }
        true
    }

    /// `FAIL TOKEN` names the service only for some codes, and the server answers in order.
    pub(super) fn token_refused(&mut self, command: &str, context: &[String]) {
        if command == "TOKEN"
            && !context.iter().any(|service| self.settle_token(service))
            && !self.tokens_asked.is_empty()
        {
            self.tokens_asked.remove(0);
        }
    }

    /// True when we still wait for a token for this service. Each request takes one answer.
    fn settle_token(&mut self, service: &str) -> bool {
        let asked = self
            .tokens_asked
            .iter()
            .position(|asked| asked.eq_ignore_ascii_case(service));
        asked.map(|index| self.tokens_asked.remove(index)).is_some()
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::super::Config;
    use super::super::testing::{events, hears, sent, welcomed};
    use super::*;
    use crate::Command;

    fn client() -> Client {
        welcomed(Config::new("me"), "draft/authtoken")
    }

    fn supports(client: &mut Client, tokens: &str) {
        hears(client, &format!(":s 005 me {tokens} :are supported"));
    }

    fn told(client: &mut Client) -> usize {
        events(client)
            .iter()
            .filter(|event| matches!(event, Event::ServicesChanged { .. }))
            .count()
    }

    #[test]
    fn the_host_learns_where_to_upload() {
        let mut client = client();
        supports(
            &mut client,
            "obby.world/FILEHOST=https://a.example draft/FILEHOST=https://b.example\\x20http://c.example\\x20https://d.example/up",
        );
        assert_eq!(
            client.services().file_host.as_deref(),
            Some("https://a.example")
        );
        assert_eq!(
            client.services().open_file_hosts,
            ["https://b.example", "https://d.example/up"]
        );
        assert!(events(&mut client).contains(&Event::ServicesChanged {
            services: client.services().clone()
        }));
    }

    #[test]
    fn a_bad_replacement_clears_the_address_we_had() {
        for bad in [
            "obby.world/FILEHOST=http://a.example",
            "obby.world/FILEHOST=https://user@a.example",
            "obby.world/FILEHOST=javascript:alert(1)",
            "obby.world/FILEHOST=",
            "obby.world/FILEHOST",
            "-obby.world/FILEHOST",
        ] {
            let mut client = client();
            supports(&mut client, "obby.world/FILEHOST=https://a.example");
            supports(&mut client, bad);
            assert_eq!(client.services().file_host, None, "{bad}");
            assert_eq!(told(&mut client), 1, "{bad}");
        }

        let mut client = client();
        hears(&mut client, ":s TOKEN SERVICE emoji https://e.example :");
        assert_eq!(
            client.services().token_services["emoji"],
            "https://e.example"
        );
        hears(&mut client, ":s TOKEN SERVICE emoji http://e.example :");
        assert!(client.services().token_services.is_empty());
    }

    #[test]
    fn only_a_real_push_key_is_kept() {
        let mut client = client();
        let key = "B".repeat(PUSH_KEY_LEN);
        supports(&mut client, &format!("VAPID={key}"));
        assert_eq!(client.services().push_key.as_ref(), Some(&key));
        supports(&mut client, "VAPID=short");
        assert_eq!(client.services().push_key, None);
    }

    #[test]
    fn an_address_ends_with_the_connection_that_named_it() {
        let mut client = client();
        supports(&mut client, "obby.world/FILEHOST=https://a.example");
        events(&mut client);
        client.handle_disconnected();
        assert_eq!(client.services(), &Services::default());
        assert_eq!(told(&mut client), 1);
    }

    #[test]
    fn a_server_cannot_fill_our_memory_with_services() {
        let mut client = client();
        let long = "x".repeat(MAX_VALUE);
        for id in 0..MAX_SERVICES + 5 {
            for line in [
                format!(":s TOKEN SERVICE s{id} https://e.example :"),
                format!(":s TOKEN SERVICE {long}{id} https://e.example :"),
                format!(":s TOKEN SERVICE long{id} https://{long} :"),
                ":s 901 me :Logged out".into(),
            ] {
                hears(&mut client, &line);
            }
        }
        let services = &client.services().token_services;
        assert_eq!(services.len(), MAX_SERVICES);
        assert!(services.keys().all(|name| name.len() < 4));
        assert_eq!(told(&mut client), 1, "only the newest is of any use");
    }

    #[test]
    fn a_token_counts_once_and_only_when_we_asked_for_it() {
        let token = |client: &mut Client| {
            events(client)
                .iter()
                .any(|event| matches!(event, Event::AuthToken { .. }))
        };
        let reply = ":s TOKEN GENERATE FILEHOST https://a.example tok3n";
        let mut client = client();
        hears(&mut client, reply);
        assert!(!token(&mut client));

        client.command(Command::GenerateToken {
            service: "filehost".into(),
        });
        assert_eq!(sent(&mut client), "TOKEN GENERATE filehost\r\n");
        hears(
            &mut client,
            ":s TOKEN GENERATE emoji https://e.example tok3n",
        );
        assert!(!token(&mut client));
        hears(&mut client, reply);
        assert!(token(&mut client));
        hears(&mut client, reply);
        assert!(!token(&mut client));
    }

    #[test]
    fn a_token_reaches_the_host_with_no_address_but_a_safe_one() {
        for (address, endpoint) in [
            ("https://a.example", Some("https://a.example")),
            ("http://a.example", None),
        ] {
            let mut client = client();
            client.command(Command::GenerateToken {
                service: "FILEHOST".into(),
            });
            hears(
                &mut client,
                &format!(":s TOKEN GENERATE filehost {address} tok3n"),
            );
            assert_eq!(
                events(&mut client),
                [Event::AuthToken {
                    service: "filehost".into(),
                    endpoint: endpoint.map(Into::into),
                    token: "tok3n".into()
                }]
            );
        }
    }

    #[test]
    fn a_refused_token_is_no_longer_expected() {
        for refusal in [
            ":s FAIL TOKEN UNKNOWN_SERVICE filehost :No such service",
            ":s FAIL TOKEN ACCOUNT_REQUIRED :Log in first",
        ] {
            let mut client = client();
            client.command(Command::GenerateToken {
                service: "filehost".into(),
            });
            hears(&mut client, refusal);
            assert!(client.tokens_asked.is_empty(), "{refusal}");
        }
    }

    #[test]
    fn a_token_never_prints_itself() {
        let mut client = client();
        client.command(Command::GenerateToken {
            service: "filehost".into(),
        });
        hears(
            &mut client,
            ":s TOKEN GENERATE filehost https://a.example tok3n",
        );
        assert!(!format!("{:?}", events(&mut client)).contains("tok3n"));
    }
}
