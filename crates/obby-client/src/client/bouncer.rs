//! The networks a bouncer connects to for us, through `soju.im/bouncer-networks`.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use obby_proto::{MessageTag, MessageTags, RawMessage};

use super::checks::{MAX_VALUE, is_name};
use super::{Client, ConnectionPhase, Event, Refusal};
use crate::secret::Secret;

pub(super) const NETWORKS: &str = "soju.im/bouncer-networks";
const NOTIFY: &str = "soju.im/bouncer-networks-notify";

/// How many networks, and how many attributes of each, we keep for one bouncer.
const MAX_NETWORKS: usize = 500;
const MAX_ATTRIBUTES: usize = 20;

/// A network the bouncer connects to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct BouncerNetwork {
    /// Its id, which `bouncer_network` in the config takes to connect to it.
    pub id: String,
    /// Everything the bouncer told us about it, such as `name`, `host`, `nickname`, and a `state` of
    /// `connected`, `connecting` or `disconnected`.
    pub attributes: BTreeMap<String, String>,
}

/// Something to do with the bouncer's networks.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum BouncerRequest {
    /// Ask for all of them.
    List,
    /// Add one.
    Add {
        /// At least its `host`.
        attributes: BTreeMap<String, Secret>,
    },
    /// Change one.
    Change {
        /// Which one.
        id: String,
        /// The attributes to set. An empty value removes one.
        attributes: BTreeMap<String, Secret>,
    },
    /// Remove one, with everything the bouncer keeps for it.
    Delete {
        /// Which one.
        id: String,
    },
}

/// True for attributes the bouncer reads the way we mean them.
pub(super) fn are_attributes(attributes: &BTreeMap<String, Secret>) -> bool {
    !attributes.is_empty()
        && attributes.iter().all(|(key, value)| {
            !key.is_empty()
                && key
                    .chars()
                    .all(|letter| letter.is_ascii_alphanumeric() || "-_./".contains(letter))
                && !value.expose().contains('\0')
        })
}

/// The bouncer reads attributes in the shape of message tags.
fn encode(attributes: &BTreeMap<String, Secret>) -> String {
    attributes
        .iter()
        .map(|(key, value)| MessageTag::new(key.as_str(), value.expose()))
        .collect::<MessageTags>()
        .to_string()
}

pub(super) fn bouncer_line(request: &BouncerRequest) -> RawMessage {
    let params = match request {
        BouncerRequest::List => alloc::vec!["LISTNETWORKS".to_string()],
        BouncerRequest::Add { attributes } => {
            alloc::vec!["ADDNETWORK".to_string(), encode(attributes)]
        }
        BouncerRequest::Change { id, attributes } => {
            alloc::vec!["CHANGENETWORK".to_string(), id.clone(), encode(attributes)]
        }
        BouncerRequest::Delete { id } => alloc::vec!["DELNETWORK".to_string(), id.clone()],
    };
    RawMessage::new("BOUNCER", params)
}

impl Client {
    /// True once this connection belongs to the network the settings name, or to none.
    ///
    /// The bouncer takes this after the login and before `CAP END`.
    pub(super) fn bind_bouncer_network(&mut self) -> bool {
        let Some(id) = self.config.bouncer_network.clone() else {
            return true;
        };
        let refusal = if !self.caps.has(NETWORKS) {
            Refusal::NotOffered {
                capability: NETWORKS.to_string(),
            }
        } else if !is_name(&id) {
            Refusal::Invalid {
                argument: "id".to_string(),
            }
        } else {
            self.send_line(&RawMessage::new("BOUNCER", ["BIND", &id]));
            return true;
        };
        self.refuse("bouncer_network", refusal);
        self.stop();
        false
    }

    /// A refused network leaves us on the bouncer itself, where our channels do not belong.
    pub(super) fn stop_when_unbound(&mut self, command: &str) {
        if command == "BOUNCER"
            && self.config.bouncer_network.is_some()
            && self.phase != ConnectionPhase::Registered
        {
            self.stop();
        }
    }

    pub(super) fn handle_bouncer(&mut self, message: &RawMessage) -> bool {
        let (true, Some(verb), Some(id)) =
            (message.is("BOUNCER"), message.param(0), message.param(1))
        else {
            return false;
        };
        match verb.to_ascii_uppercase().as_str() {
            "NETWORK" => match message.param(2) {
                Some("*") => self.forget_bouncer_network(id),
                attributes => self.merge_bouncer_network(id, attributes.unwrap_or_default()),
            },
            "DELNETWORK" => self.forget_bouncer_network(id),
            // a bouncer that does not announce changes has to be asked what came of ours
            "ADDNETWORK" | "CHANGENETWORK" if !self.caps.has(NOTIFY) => {
                self.ask_for_ourselves(bouncer_line(&BouncerRequest::List));
            }
            "ADDNETWORK" | "CHANGENETWORK" => {}
            _ => return false,
        }
        true
    }

    fn merge_bouncer_network(&mut self, id: &str, update: &str) {
        let known = self.bouncer_networks.contains_key(id);
        if id.len() > MAX_VALUE || (!known && self.bouncer_networks.len() >= MAX_NETWORKS) {
            return;
        }
        let attributes = self.bouncer_networks.entry(id.to_string()).or_default();
        for tag in &MessageTags::parse(update) {
            // each value replaces the one before it, so a value we refuse leaves nothing behind
            attributes.remove(&tag.key);
            if let Some(value) = &tag.value
                && tag.key.len().max(value.len()) <= MAX_VALUE
                && attributes.len() < MAX_ATTRIBUTES
            {
                attributes.insert(tag.key.clone(), value.clone());
            }
        }
        // each event has the whole network, so a host needs only the newest
        self.events.replace(
            Event::BouncerNetworkChanged {
                network: BouncerNetwork {
                    id: id.to_string(),
                    attributes: attributes.clone(),
                },
            },
            |event| matches!(event, Event::BouncerNetworkChanged { network } if network.id == id),
        );
    }

    fn forget_bouncer_network(&mut self, id: &str) {
        if self.bouncer_networks.remove(id).is_some() {
            self.events
                .push_back(Event::BouncerNetworkRemoved { id: id.to_string() });
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::super::Config;
    use super::super::testing::{events, hears, negotiate, negotiated, sent, welcomed};
    use super::*;
    use crate::Command;

    const BOTH: &str = "soju.im/bouncer-networks soju.im/bouncer-networks-notify";

    fn attributes<V: From<&'static str>>(pairs: &[(&str, &'static str)]) -> BTreeMap<String, V> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), V::from(value)))
            .collect()
    }

    fn bound() -> Config {
        let mut config = Config::new("me");
        config.bouncer_network = Some("42".into());
        config
    }

    #[test]
    fn a_connection_joins_its_network_after_the_login_and_before_the_welcome() {
        let mut config = bound();
        config.sasl = Some(crate::SaslCredentials::External);
        let mut client = negotiated(config, true, "sasl=EXTERNAL soju.im/bouncer-networks");
        assert_eq!(sent(&mut client), "AUTHENTICATE EXTERNAL\r\n");
        hears(&mut client, ":s AUTHENTICATE +");
        hears(&mut client, ":s 903 me :Logged in");
        assert_eq!(
            sent(&mut client),
            "AUTHENTICATE +\r\nNICK me\r\nUSER me 0 * me\r\nBOUNCER BIND 42\r\nCAP END\r\n"
        );
    }

    #[test]
    fn a_network_we_cannot_join_stops_the_connection() {
        let mut client = negotiated(bound(), true, "batch");
        assert!(!sent(&mut client).contains("CAP END"));
        let heard = events(&mut client);
        assert!(heard.contains(&Event::CommandRefused {
            command: "bouncer_network".into(),
            reason: Refusal::NotOffered {
                capability: NETWORKS.into()
            }
        }));
        assert!(heard.contains(&Event::LinkDead));

        let mut client = negotiated(bound(), true, BOTH);
        client.send(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        hears(
            &mut client,
            ":s FAIL BOUNCER INVALID_NETID BIND 42 :No such network",
        );
        sent(&mut client);
        hears(&mut client, ":s 001 me :Welcome");
        assert_eq!(sent(&mut client), "");
        assert!(events(&mut client).contains(&Event::LinkDead));
    }

    #[test]
    fn a_bouncer_keeps_our_channels_so_a_reconnect_joins_none() {
        let mut client = welcomed(bound(), BOTH);
        hears(&mut client, ":me!u@h JOIN #obby");
        client.handle_disconnected();
        negotiate(&mut client, true, BOTH);
        sent(&mut client);
        hears(&mut client, ":s 001 me :Welcome");
        assert!(!sent(&mut client).contains("JOIN"));
    }

    #[test]
    fn a_partial_update_keeps_what_we_know_of_a_network() {
        let mut client = welcomed(Config::new("me"), BOTH);
        for line in [
            ":s BOUNCER NETWORK 42 name=My\\snet;state=connecting;error=gone",
            ":s BOUNCER NETWORK 42 state=connected;error=",
            ":s BOUNCER NETWORK 42 *",
            ":s BOUNCER NETWORK 42 *",
        ] {
            hears(&mut client, line);
        }
        let network = |pairs: &[(&str, &'static str)]| Event::BouncerNetworkChanged {
            network: BouncerNetwork {
                id: "42".into(),
                attributes: attributes(pairs),
            },
        };
        assert_eq!(
            events(&mut client),
            [
                network(&[("name", "My net"), ("state", "connected")]),
                Event::BouncerNetworkRemoved { id: "42".into() },
            ]
        );
    }

    #[test]
    fn a_network_is_added_changed_and_removed() {
        let mut client = welcomed(Config::new("me"), BOTH);
        client.send(
            Command::ManageBouncer {
                request: BouncerRequest::Add {
                    attributes: attributes(&[("host", "irc.example.org"), ("name", "a; b")]),
                },
            },
            client.clock(),
        );
        client.send(
            Command::ManageBouncer {
                request: BouncerRequest::Change {
                    id: "42".into(),
                    attributes: attributes(&[("nickname", "")]),
                },
            },
            client.clock(),
        );
        client.send(
            Command::ManageBouncer {
                request: BouncerRequest::Delete { id: "42".into() },
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client).lines().collect::<Vec<_>>(),
            [
                "BOUNCER ADDNETWORK host=irc.example.org;name=a\\:\\sb",
                "BOUNCER CHANGENETWORK 42 nickname=",
                "BOUNCER DELNETWORK 42"
            ]
        );
        client.send(
            Command::ManageBouncer {
                request: BouncerRequest::Add {
                    attributes: attributes(&[("host=x;tls", "1")]),
                },
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "");
        assert_eq!(
            events(&mut client),
            [Event::CommandRefused {
                command: "manage_bouncer".into(),
                reason: Refusal::Invalid {
                    argument: "attributes".into()
                }
            }]
        );
    }

    #[test]
    fn a_bouncer_that_announces_nothing_is_asked_after_a_change() {
        let mut client = welcomed(Config::new("me"), "soju.im/bouncer-networks");
        hears(&mut client, ":s BOUNCER ADDNETWORK 42");
        assert_eq!(sent(&mut client), "BOUNCER LISTNETWORKS\r\n");
    }

    #[test]
    fn a_bouncer_cannot_fill_our_memory() {
        let mut client = welcomed(Config::new("me"), BOTH);
        for id in 0..MAX_NETWORKS + 10 {
            hears(&mut client, &alloc::format!(":s BOUNCER NETWORK {id} a=1"));
        }
        for key in 0..MAX_ATTRIBUTES + 10 {
            hears(
                &mut client,
                &alloc::format!(":s BOUNCER NETWORK 1 k{key}=1"),
            );
        }
        assert_eq!(client.bouncer_networks.len(), MAX_NETWORKS);
        assert_eq!(client.bouncer_networks["1"].len(), MAX_ATTRIBUTES);
        assert_eq!(events(&mut client).len(), MAX_NETWORKS, "one for each");
    }

    #[test]
    fn a_text_too_long_to_be_real_is_left_out() {
        let mut client = welcomed(Config::new("me"), BOTH);
        let long = "x".repeat(MAX_VALUE + 1);
        for network in [
            alloc::format!("{long} a=1"),
            "42 a=1;b=2".into(),
            alloc::format!("42 a={long};{long}=1"),
        ] {
            hears(&mut client, &alloc::format!(":s BOUNCER NETWORK {network}"));
        }
        assert_eq!(client.bouncer_networks.len(), 1);
        assert_eq!(client.bouncer_networks["42"], attributes(&[("b", "2")]));
    }
}
