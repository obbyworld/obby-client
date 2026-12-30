//! Whether the server keeps us online while no client is connected, through `draft/persistence`.

use obby_proto::RawMessage;

use super::{Client, Event};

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

/// Whether the server keeps us online while no client is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct PersistenceStatus {
    /// What the account asks for.
    pub setting: Persistence,
    /// True when the server does keep us online.
    pub active: bool,
}

impl Persistence {
    const ALL: [Self; 3] = [Self::On, Self::Off, Self::ServerDefault];

    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::Off => "OFF",
            Self::ServerDefault => "DEFAULT",
        }
    }
}

impl Client {
    /// `PERSISTENCE STATUS <setting> <what it comes down to>`.
    pub(super) fn handle_persistence(&mut self, message: &RawMessage) -> bool {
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
        let status = PersistenceStatus {
            setting,
            active: is(2, "ON"),
        };
        self.persistence = Some(status);
        self.events.push_back(Event::PersistenceChanged { status });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::Config;
    use super::super::testing::{events, hears, sent, welcomed};
    use super::*;
    use crate::Command;

    #[test]
    fn the_server_says_what_a_persistence_setting_comes_down_to() {
        let mut client = welcomed(Config::new("me"), "draft/persistence");
        client.send(
            Command::SetPersistence {
                setting: Persistence::ServerDefault,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "PERSISTENCE SET DEFAULT\r\n");

        hears(&mut client, ":s PERSISTENCE STATUS DEFAULT ON");
        assert_eq!(
            events(&mut client),
            [Event::PersistenceChanged {
                status: PersistenceStatus {
                    setting: Persistence::ServerDefault,
                    active: true
                }
            }]
        );
    }
}
