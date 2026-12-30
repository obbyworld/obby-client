//! The networks a bouncer connects to for us, through `soju.im/bouncer-networks`.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use obby_proto::{Message, Tag, Tags};

use super::request::{Refusal, Request};
use super::{Client, Event, Phase};
use crate::command::Command;

const NETWORKS: &[&str] = &["soju.im/bouncer-networks"];
const NOTIFY: &str = "soju.im/bouncer-networks-notify";

/// How many networks, and how many attributes of each, we keep for one bouncer.
const MAX_NETWORKS: usize = 500;
const MAX_ATTRIBUTES: usize = 50;

/// What the bouncer says about its networks, such as `name`, `host`, `nickname` and `state`.
type Attributes = BTreeMap<String, String>;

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
#[non_exhaustive]
pub enum BouncerRequest {
    /// Ask for all of them.
    List,
    /// Add one.
    Add {
        /// At least its `host`.
        attributes: BTreeMap<String, String>,
    },
    /// Change one.
    Change {
        /// Which one.
        id: String,
        /// The attributes to set. An empty value removes one.
        attributes: BTreeMap<String, String>,
    },
    /// Remove one, with everything the bouncer keeps for it.
    Delete {
        /// Which one.
        id: String,
    },
}

/// The bouncer reads attributes in the shape of message tags.
fn encode(attributes: Attributes) -> Option<String> {
    let sound = |key: &String| {
        !key.is_empty()
            && key
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || "-_./".contains(letter))
    };
    attributes.keys().all(sound).then(|| {
        attributes
            .into_iter()
            .map(|(key, value)| Tag::new(key, value))
            .collect::<Tags>()
            .to_string()
    })
}

impl Client {
    /// Look at or change the networks of a bouncer.
    ///
    /// Each one arrives as an [`Event::BouncerNetworkChanged`], after connecting too when the bouncer
    /// tells us about changes.
    pub fn manage_bouncer(&mut self, request: BouncerRequest) {
        self.command(Command::ManageBouncer { request });
    }

    pub(super) fn send_bouncer_request(&mut self, request: BouncerRequest) {
        let (verb, id, attributes) = match request {
            BouncerRequest::List => ("LISTNETWORKS", None, None),
            BouncerRequest::Add { attributes } => ("ADDNETWORK", None, Some(attributes)),
            BouncerRequest::Change { id, attributes } => {
                ("CHANGENETWORK", Some(id), Some(attributes))
            }
            BouncerRequest::Delete { id } => ("DELNETWORK", Some(id), None),
        };
        let mut request = Request::new(NETWORKS, "BOUNCER", [verb]);
        request.params.extend(id);
        if let Some(attributes) = attributes {
            let Some(encoded) = encode(attributes) else {
                self.refuse_request("BOUNCER", Refusal::Invalid);
                return;
            };
            // the attributes may hold the password of the network
            request = request.secret();
            request.params.push(encoded);
        }
        self.request(request);
    }

    /// True once this connection belongs to the network the settings name, or to none.
    ///
    /// The bouncer takes this after the login and before `CAP END`.
    pub(super) fn bind_bouncer_network(&mut self) -> bool {
        let Some(id) = self.config.bouncer_network.clone() else {
            return true;
        };
        let bound = self.request(Request::new(NETWORKS, "BOUNCER", ["BIND", &id]));
        if !bound {
            self.stop();
        }
        bound
    }

    /// A refused network leaves us on the bouncer itself, where our channels do not belong.
    pub(super) fn stop_when_unbound(&mut self, command: &str) {
        if command == "BOUNCER"
            && self.config.bouncer_network.is_some()
            && self.phase != Phase::Registered
        {
            self.stop();
        }
    }

    pub(super) fn handle_bouncer(&mut self, message: &Message) -> bool {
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
                self.send_bouncer_request(BouncerRequest::List);
            }
            "ADDNETWORK" | "CHANGENETWORK" => {}
            _ => return false,
        }
        true
    }

    fn merge_bouncer_network(&mut self, id: &str, update: &str) {
        if !self.bouncer_networks.contains_key(id) && self.bouncer_networks.len() >= MAX_NETWORKS {
            return;
        }
        let attributes = self.bouncer_networks.entry(id.to_string()).or_default();
        for tag in &Tags::parse(update) {
            match &tag.value {
                None => {
                    attributes.remove(&tag.key);
                }
                Some(value)
                    if attributes.len() < MAX_ATTRIBUTES || attributes.contains_key(&tag.key) =>
                {
                    attributes.insert(tag.key.clone(), value.clone());
                }
                Some(_) => {}
            }
        }
        self.events.push_back(Event::BouncerNetworkChanged {
            network: BouncerNetwork {
                id: id.to_string(),
                attributes: attributes.clone(),
            },
        });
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

    const BOTH: &str = "soju.im/bouncer-networks soju.im/bouncer-networks-notify";

    fn attributes(pairs: &[(&str, &str)]) -> Attributes {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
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
        config.sasl = Some(crate::Credentials::External);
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
        assert!(heard.contains(&Event::RequestRefused {
            command: "BOUNCER".into(),
            reason: Refusal::NotOffered
        }));
        assert!(heard.contains(&Event::LinkDead));

        let mut client = negotiated(bound(), true, BOTH);
        client.join("#held", None);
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
        let network = |pairs: &[(&str, &str)]| Event::BouncerNetworkChanged {
            network: BouncerNetwork {
                id: "42".into(),
                attributes: attributes(pairs),
            },
        };
        assert_eq!(
            events(&mut client),
            [
                network(&[
                    ("name", "My net"),
                    ("state", "connecting"),
                    ("error", "gone")
                ]),
                network(&[("name", "My net"), ("state", "connected")]),
                Event::BouncerNetworkRemoved { id: "42".into() },
            ]
        );
    }

    #[test]
    fn a_network_is_added_changed_and_removed() {
        let mut client = welcomed(Config::new("me"), BOTH);
        client.manage_bouncer(BouncerRequest::Add {
            attributes: attributes(&[("host", "irc.example.org"), ("name", "a; b")]),
        });
        client.manage_bouncer(BouncerRequest::Change {
            id: "42".into(),
            attributes: attributes(&[("nickname", "")]),
        });
        client.manage_bouncer(BouncerRequest::Delete { id: "42".into() });
        assert_eq!(
            sent(&mut client).lines().collect::<Vec<_>>(),
            [
                "BOUNCER ADDNETWORK host=irc.example.org;name=a\\:\\sb",
                "BOUNCER CHANGENETWORK 42 nickname=",
                "BOUNCER DELNETWORK 42"
            ]
        );
        client.manage_bouncer(BouncerRequest::Add {
            attributes: attributes(&[("host=x;tls", "1")]),
        });
        assert_eq!(sent(&mut client), "");
        assert!(matches!(
            events(&mut client).as_slice(),
            [Event::RequestRefused {
                reason: Refusal::Invalid,
                ..
            }]
        ));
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
    }
}
