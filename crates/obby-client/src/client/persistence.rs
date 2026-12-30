//! Whether the server keeps us online while no client is connected, through `draft/persistence`.

use obby_proto::Message;

use super::request::Request;
use super::{Client, Event};
use crate::command::Command;

const PERSISTENCE: &[&str] = &["draft/persistence"];

/// What the account asks of the server for the time nobody is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Persistence {
    /// Keep us online.
    On,
    /// Take us offline with the last connection.
    Off,
    /// Do what this server does for everyone.
    ServerDefault,
}

impl Persistence {
    const ALL: [Self; 3] = [Self::On, Self::Off, Self::ServerDefault];

    fn wire(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::Off => "OFF",
            Self::ServerDefault => "DEFAULT",
        }
    }
}

impl Client {
    /// Choose whether the server keeps us online while no client is connected.
    ///
    /// The answer is an [`Event::PersistenceChanged`], which also comes after each login.
    pub fn set_persistence(&mut self, setting: Persistence) {
        self.command(Command::SetPersistence { setting });
    }

    pub(super) fn send_persistence(&mut self, setting: Persistence) {
        self.request(Request::new(
            PERSISTENCE,
            "PERSISTENCE",
            ["SET", setting.wire()],
        ));
    }

    /// `PERSISTENCE STATUS <setting> <what it comes down to>`.
    pub(super) fn handle_persistence(&mut self, message: &Message) -> bool {
        let is = |index: usize, word: &str| {
            message
                .param(index)
                .is_some_and(|param| param.eq_ignore_ascii_case(word))
        };
        let setting = Persistence::ALL
            .into_iter()
            .find(|setting| is(1, setting.wire()));
        let (true, true, Some(setting)) = (message.is("PERSISTENCE"), is(0, "STATUS"), setting)
        else {
            return false;
        };
        self.events.push_back(Event::PersistenceChanged {
            setting,
            active: is(2, "ON"),
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::Config;
    use super::super::testing::{events, hears, sent, welcomed};
    use super::*;

    #[test]
    fn the_server_says_what_a_persistence_setting_comes_down_to() {
        let mut client = welcomed(Config::new("me"), "draft/persistence");
        client.set_persistence(Persistence::ServerDefault);
        assert_eq!(sent(&mut client), "PERSISTENCE SET DEFAULT\r\n");

        hears(&mut client, ":s PERSISTENCE STATUS DEFAULT ON");
        assert_eq!(
            events(&mut client),
            [Event::PersistenceChanged {
                setting: Persistence::ServerDefault,
                active: true
            }]
        );
    }
}
