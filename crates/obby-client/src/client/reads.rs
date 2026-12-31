//! Small reads, so a host never has to copy the whole model to show one part of it.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::{CaseFolded, Casemapping};

use super::abilities::LABELS;
use super::{
    Abilities, Allowed, BouncerNetwork, Client, ConnectionPhase, ExtendedBans, LoginStep,
    NamedMode, PersistenceStatus,
};
use crate::attention;
use crate::caps::Capability;
use crate::model::{
    Channel, ChatMessage, Conversation, LocalUser, Member, MessageKey, Person, ReadMarker,
    is_server, is_service,
};
use crate::session::MessageEdit;

/// Someone we watch, and whether they are here.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Watched {
    /// Their nick, the way the host spelled it.
    pub nick: String,
    /// True when the server says they are online.
    pub online: bool,
}

/// The connection itself, without the chats: how far it got, who we are, and what the server can do.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct ClientState {
    /// How far registration has got.
    pub phase: ConnectionPhase,
    /// Who we are: nick, account, modes, metadata and away message.
    pub me: LocalUser,
    /// The capabilities we hold.
    pub caps: Vec<Capability>,
    /// What we can do here.
    pub can: Abilities,
    /// Whether the server says itself how a command with an `id` ended. Where it does not, we hear
    /// of a refusal only when it names the command, the channel, the person or the mode, so look at
    /// the channel after an [`Event::SendConfirmed`](crate::Event::SendConfirmed). Each command with an
    /// `id` costs two lines there, so a long row of them takes about twice as long.
    pub confirms_commands: bool,
    /// What the server said about itself, by token name.
    pub isupport: BTreeMap<String, Option<String>>,
    /// The commands the server says we may use.
    #[cfg(feature = "obby")]
    pub commands: Vec<String>,
    /// The bots that serve the whole network, share a channel with us or have a private chat with us,
    /// with the commands they offer. When several offer the same one, the first that is in the chat
    /// runs it, so show that one.
    ///
    /// An operator has every bot here, also one that waits for an approval.
    #[cfg(feature = "obby")]
    pub bots: Vec<crate::extensions::Bot>,
    /// Where the services of this server are, such as the hosts that take files.
    #[cfg(feature = "obby")]
    pub services: crate::Services,
    /// What the login waits for you to answer with
    /// [`Command::AnswerLogin`](crate::Command::AnswerLogin).
    pub login_step: Option<LoginStep>,
    /// Whether the server keeps us online while no client is connected, once it said so.
    pub persistence: Option<PersistenceStatus>,
    /// The networks the bouncer connects to.
    pub bouncer_networks: Vec<BouncerNetwork>,
    /// The channel modes this server has by name.
    pub offered_modes: Vec<NamedMode>,
    /// The kinds of bans this server has beside a mask, as far as we know.
    pub extended_bans: ExtendedBans,
    /// Who we watch.
    pub watched: Vec<Watched>,
    /// The call we are in, or have asked to join.
    ///
    /// Signalling and who is there only. Every track, codec and peer connection is the host's, and
    /// nothing here knows they exist.
    #[cfg(feature = "voice")]
    pub call: Option<crate::room::VoiceRoom>,
}

/// One channel or private conversation, without its members and messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct TargetSummary {
    /// The channel name or the nick, as the server spells it.
    pub name: String,
    /// True for a channel, false for a private conversation.
    pub is_channel: bool,
    /// The kind of call people hold here, or nothing where there are no calls.
    #[cfg(feature = "voice")]
    pub call_kind: Option<crate::voice::VoiceRoomKind>,
    /// The topic, when one is set.
    pub topic: Option<String>,
    /// Who set the topic.
    pub topic_by: Option<String>,
    /// When, in milliseconds since the Unix epoch.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub topic_at_ms: Option<u64>,
    /// Channel modes currently set, by letter, with their arguments.
    pub modes: BTreeMap<char, Option<String>>,
    /// Channel modes currently set, by name, with their arguments.
    pub named_modes: BTreeMap<String, Option<String>>,
    /// Whether we may write here, as far as we know: in a channel with the mode `moderated` only
    /// somebody with a rank may. A server can still refuse a message, for example because of a ban.
    pub may_write: bool,
    /// Whether we may set the topic. A no, like the ones below, in a private chat. Where our rank does
    /// not settle it, it stays unknown until [`Command::RequestModes`](crate::Command::RequestModes)
    /// brought the modes.
    pub may_set_topic: Allowed,
    /// Whether we may change the modes, which ban somebody and hold the other lists of masks too.
    pub may_change_modes: Allowed,
    /// Whether we may invite somebody.
    pub may_invite: Allowed,
    /// Whether we may delete what others said.
    pub may_delete_others: Allowed,
    /// Metadata the server holds about the channel. What it holds about a person is in `person`.
    pub channel_metadata: BTreeMap<String, String>,
    /// Who a private chat is with, with their metadata, as far as we know them.
    pub person: Option<Person>,
    /// Whether the person of a private chat is here, or nothing when we cannot know. Watch their
    /// nick to know it, on a server that offers `MONITOR`.
    pub online: Option<bool>,
    /// How many people are in the channel.
    pub member_count: usize,
    /// Messages from others after the read marker, among the ones we hold. It stops at
    /// [`Config::retention`](crate::Config::retention).
    pub unread: u32,
    /// Unread messages that mention us.
    pub mentions: u32,
    /// How far we have read.
    pub read_marker: ReadMarker,
    /// Who is composing a message here right now.
    pub typing: Vec<String>,
    /// Where the newest message we hold sits.
    pub newest: Option<MessageKey>,
    /// How far a private chat has got towards being encrypted. A channel is never encrypted.
    ///
    /// A text leaves as it is with [`EncryptionState::None`](crate::EncryptionState::None) and
    /// [`EncryptionState::OfferReceived`](crate::EncryptionState::OfferReceived), and to somebody who is
    /// not in the list. In every other state it leaves encrypted or not at all, and after an
    /// [`Event::KeysRejected`](crate::Event::KeysRejected) that goes for everybody.
    #[cfg(feature = "e2ee")]
    pub encryption: crate::e2ee::EncryptionState,
    /// The number of the key they use, for the user to compare with them.
    #[cfg(feature = "e2ee")]
    pub safety_number: Option<String>,
    /// The nick they changed this one for, when we saw them do it in an encrypted chat. It is nothing
    /// again once anything is encrypted here. A list of chats can leave out a name that has one and
    /// has no `newest` message, because the person is in the list under the new nick.
    #[cfg(feature = "e2ee")]
    pub renamed_to: Option<String>,
}

impl Client {
    /// The connection itself: phase, nick, capabilities, server settings, bots and calls.
    pub fn state(&self) -> ClientState {
        ClientState {
            phase: self.phase,
            me: self.model.me.clone(),
            caps: self.caps.enabled().collect(),
            can: self.abilities(),
            confirms_commands: self.caps.has(LABELS),
            isupport: self
                .isupport
                .tokens()
                .map(|(name, value)| (name.to_string(), value.map(ToString::to_string)))
                .collect(),
            #[cfg(feature = "obby")]
            commands: self.commands.iter().map(ToString::to_string).collect(),
            #[cfg(feature = "obby")]
            bots: self.bots_here().cloned().collect(),
            #[cfg(feature = "obby")]
            services: self.services.clone(),
            login_step: self.login.waits_for(),
            persistence: self.persistence,
            bouncer_networks: self
                .bouncer_networks
                .iter()
                .map(|(id, attributes)| BouncerNetwork {
                    id: id.clone(),
                    attributes: attributes.clone(),
                })
                .collect(),
            offered_modes: self.named_modes.offered.clone(),
            extended_bans: ExtendedBans::of(&self.isupport),
            watched: self
                .monitor
                .watched()
                .map(|(nick, online)| Watched {
                    nick: nick.to_string(),
                    online,
                })
                .collect(),
            #[cfg(feature = "voice")]
            call: self.calls.room().cloned(),
        }
    }

    /// Every channel and private conversation, without members and messages.
    ///
    /// Somebody who offers to encrypt, or whose chat the user encrypts, is here before the first
    /// message. After a change of nick so is their old name, as
    /// [`EncryptionState::Stopped`](crate::EncryptionState::Stopped): somebody else can take it, so
    /// no text leaves for it until the user ends encryption there. Of the names the user never wrote
    /// to we keep the last ten of each person, and [`Event::EncryptionChanged`](crate::Event::EncryptionChanged)
    /// says when one goes. [`TargetSummary::renamed_to`] tells them apart from a contact.
    pub fn targets(&self) -> Vec<TargetSummary> {
        let channels = self
            .model
            .channels()
            .map(|(_, channel)| self.channel_summary(channel));
        let mut people: BTreeMap<CaseFolded, TargetSummary> = self
            .model
            .conversations()
            .map(|(key, query)| (key.clone(), conversation_summary(query)))
            .collect();
        #[cfg(feature = "e2ee")]
        for nick in self.chats.shown() {
            let new = || TargetSummary {
                name: nick.to_string(),
                ..TargetSummary::default()
            };
            people.entry(self.isupport.fold(nick)).or_insert_with(new);
        }
        #[cfg(feature = "e2ee")]
        let state_of = self.chats.states(self.isupport.casemapping());
        let hears_presence =
            self.phase == ConnectionPhase::Registered && self.isupport.has("MONITOR");
        for (key, summary) in &mut people {
            summary.may_write = true;
            summary.person = self.model.person(key).cloned();
            if hears_presence && self.monitor.is_watching(key) {
                summary.online = Some(self.monitor.is_online(key));
            }
            #[cfg(feature = "e2ee")]
            {
                (
                    summary.encryption,
                    summary.safety_number,
                    summary.renamed_to,
                ) = state_of(&summary.name);
            }
        }
        channels.chain(people.into_values()).collect()
    }

    fn channel_summary(&self, channel: &Channel) -> TargetSummary {
        let us = self.standing_in(channel);
        let may_delete_others = if self.abilities().delete {
            us.may_delete_others()
        } else {
            Allowed::No
        };
        TargetSummary {
            name: channel.name.clone(),
            is_channel: true,
            #[cfg(feature = "voice")]
            call_kind: crate::voice::VoiceRoomKind::of(&channel.name),
            topic: channel.topic.clone(),
            topic_by: channel.topic_by.clone(),
            topic_at_ms: channel.topic_at_ms,
            modes: channel.modes.clone(),
            named_modes: channel.named_modes.clone(),
            may_write: us.may_write(channel),
            may_set_topic: us.may_set_topic(channel),
            may_change_modes: us.may_change_modes(),
            may_invite: us.may_invite(channel),
            may_delete_others,
            channel_metadata: channel.metadata.clone(),
            person: None,
            online: None,
            member_count: channel.members.len(),
            unread: channel.unread,
            mentions: channel.mentions,
            read_marker: channel.read_marker,
            typing: names(&channel.typing),
            newest: channel.log.last().map(|message| message.key),
            #[cfg(feature = "e2ee")]
            encryption: crate::e2ee::EncryptionState::None,
            #[cfg(feature = "e2ee")]
            safety_number: None,
            #[cfg(feature = "e2ee")]
            renamed_to: None,
        }
    }

    /// Everyone in a channel we are in.
    pub fn members(&self, channel: &str) -> Vec<Member> {
        self.model.members(&self.isupport.fold(channel)).collect()
    }

    /// Up to `limit` messages older than `before`, oldest first, or the newest without one.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now};
    /// let mut client = Client::new(Config::new("me"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.handle_bytes(b":me!u@h JOIN #obby\r\n", now);
    /// client.handle_bytes(b":bob!u@h PRIVMSG #obby :one\r\n", now);
    /// client.handle_bytes(b":bob!u@h PRIVMSG #obby :two\r\n", now);
    ///
    /// let newest = client.messages("#obby", None, 1);
    /// assert_eq!(newest[0].text, "two");
    /// let older = client.messages("#obby", Some(newest[0].key), 50);
    /// assert_eq!(older[0].text, "one");
    /// ```
    pub fn messages(
        &self,
        target: &str,
        before: Option<MessageKey>,
        limit: usize,
    ) -> Vec<&ChatMessage> {
        self.model
            .log(&self.isupport.fold(target))
            .map(|log| log.page(before, limit))
            .unwrap_or_default()
    }

    /// Someone we know about.
    pub fn person(&self, nick: &str) -> Option<&Person> {
        self.model.person(&self.isupport.fold(nick))
    }

    /// Whether a host may store what the user writes to this target, for example on a disk.
    ///
    /// It may not when the text is encrypted or withheld, when it goes to a service such as
    /// `NickServ`, because it can hold a password, and when no message can go to this target. Of a
    /// list like `bob,#obby` every target has to allow it.
    ///
    /// Before [`Client::load_keys`], and with keys we cannot use, only channels allow it, because
    /// any other chat can be an encrypted one. Ask for each message, since the answer changes.
    ///
    /// ```
    /// # use obby_client::{Client, Config, SavedKeys};
    /// let mut client = Client::new(Config::new("me"));
    /// client.load_keys(SavedKeys::default());
    /// assert!(client.may_keep("#obby") && client.may_keep("bob"));
    /// assert!(!client.may_keep("NickServ@services.example.org"));
    /// ```
    pub fn may_keep(&self, target: &str) -> bool {
        names_in(target).all(|target| {
            !target.contains(|c: char| c.is_whitespace() || c.is_control())
                && self.person_in(target).is_none_or(|nick| {
                    #[cfg(feature = "e2ee")]
                    if !self.chats.is_plain(nick, self.isupport.casemapping()) {
                        return false;
                    }
                    let is_nick =
                        !nick.is_empty() && !nick.starts_with([':', '$', '#', '&', '+', '~']);
                    is_nick && !is_server(nick) && !is_service(nick)
                })
        })
    }

    /// Who a target names, or `None` for a channel. A server also takes `nick!user@host`.
    pub(super) fn person_in<'a>(&self, target: &'a str) -> Option<&'a str> {
        let nick_in = |target: &'a str| target.split(['!', '@', '%']).next();
        #[cfg(feature = "e2ee")]
        {
            let casemapping = self.isupport.casemapping();
            // a server can give somebody a nick that starts with a prefix, and then the whole target
            // names them
            let names = [Some(target), nick_in(target.trim_start_matches(['@', '%']))];
            let known = names.into_iter().flatten().find(|nick| {
                casemapping.eq(nick, self.nick()) || self.chats.is_guarded(nick, casemapping)
            });
            if known.is_some() {
                return known;
            }
        }
        let bare = target.trim_start_matches(|c| self.isupport.is_statusmsg(c));
        if self.isupport.is_channel(bare) {
            return None;
        }
        nick_in(bare)
    }

    /// Whether a text has this word standing alone, whatever the case. This is how we find our nick
    /// and the words of [`Command::SetHighlights`](crate::Command::SetHighlights), for a host that
    /// marks the messages it stored again.
    ///
    /// ```
    /// # use obby_client::{Client, proto::Casemapping};
    /// let mentions = |text| Client::mentions(text, "rust", Casemapping::Rfc1459);
    /// assert!(mentions("Rust, again") && !mentions("trust me"));
    /// ```
    pub fn mentions(text: &str, word: &str, casemapping: Casemapping) -> bool {
        attention::mentions(text, word, casemapping)
    }

    /// Whether a mask of [`Command::SetIgnored`](crate::Command::SetIgnored) is about this person,
    /// for a host that marks the messages it stored again. Without a username or a host, only a mask
    /// that takes any matches.
    ///
    /// ```
    /// # use obby_client::{Client, proto::Casemapping};
    /// let is_ignored = |host| {
    ///     let mask = "*!*@spam.example";
    ///     Client::matches_mask(mask, "bob", None, host, Casemapping::Rfc1459)
    /// };
    /// assert!(is_ignored(Some("spam.example")) && !is_ignored(None));
    /// ```
    pub fn matches_mask(
        mask: &str,
        nick: &str,
        username: Option<&str>,
        host: Option<&str>,
        casemapping: Casemapping,
    ) -> bool {
        attention::matches_mask(mask, nick, username, host, casemapping)
    }

    /// A message a host stored, with an edit applied the way we apply it to the ones we hold.
    ///
    /// `casemapping` is the server's, because it decides which reactions are by the same person.
    #[must_use]
    pub fn edited(
        mut message: ChatMessage,
        edit: &MessageEdit,
        casemapping: Casemapping,
    ) -> ChatMessage {
        message.apply(edit, casemapping);
        message
    }
}

/// Every name in a list of targets, and the list itself, because a server can give somebody a nick
/// with a comma.
pub(super) fn names_in(targets: &str) -> impl Iterator<Item = &str> {
    targets.split(',').chain([targets])
}

fn conversation_summary(query: &Conversation) -> TargetSummary {
    TargetSummary {
        name: query.nick.clone(),
        unread: query.unread,
        mentions: query.mentions,
        read_marker: query.read_marker,
        typing: names(&query.typing),
        newest: query.log.last().map(|message| message.key),
        ..TargetSummary::default()
    }
}

fn names(typing: &alloc::collections::BTreeSet<CaseFolded>) -> Vec<String> {
    typing.iter().map(|who| who.as_str().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::super::{Config, Event};
    use super::*;
    use crate::session::ModelChange;

    fn connected() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.handle_bytes(
            b":s 001 me :Welcome\r\n:s 005 me NETWORK=Test CASEMAPPING=ascii :are supported\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b":me!u@h JOIN #obby\r\n:s 353 me = #obby :@alice bob\r\n",
            client.clock(),
        );
        client
    }

    #[test]
    fn state_holds_the_connection_without_the_chats() {
        let client = connected();
        let state = client.state();
        assert_eq!(state.phase, ConnectionPhase::Registered);
        assert_eq!(state.me.nick, "me");
        assert_eq!(
            state.isupport.get("NETWORK"),
            Some(&Some("Test".to_string()))
        );
    }

    #[test]
    fn a_host_that_comes_late_reads_what_the_events_said() {
        let mut client = connected();
        client.handle_bytes(
            b":s PERSISTENCE STATUS DEFAULT ON\r\n\
              :s BOUNCER NETWORK 42 name=libera;state=connected\r\n\
              :s 964 me 4:obsidianirc/nocolor 4:moderated=m\r\n",
            client.clock(),
        );
        let state = client.state();
        assert!(state.persistence.is_some_and(|status| status.active));
        assert_eq!(state.bouncer_networks[0].attributes["name"], "libera");
        let modes: Vec<&str> = state
            .offered_modes
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(modes, ["obsidianirc/nocolor", "moderated"]);

        client.handle_disconnected();
        let state = client.state();
        assert_eq!(state.persistence, None);
        assert_eq!(
            (state.bouncer_networks, state.offered_modes),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn targets_lists_channels_and_people_without_their_messages() {
        let mut client = connected();
        client.handle_bytes(b":bob!u@h PRIVMSG me :psst\r\n", client.clock());
        let targets = client.targets();
        let names: Vec<(&str, bool)> = targets
            .iter()
            .map(|target| (target.name.as_str(), target.is_channel))
            .collect();
        assert_eq!(names, [("#obby", true), ("bob", false)]);
        assert_eq!(targets.first().map(|t| t.member_count), Some(3));
        assert_eq!(targets.last().map(|t| t.unread), Some(1));
    }

    #[test]
    fn a_private_chat_in_the_list_says_who_it_is_with_and_whether_they_are_here() {
        let mut client = connected();
        client.handle_bytes(b":s 005 me MONITOR=100 :are supported\r\n", client.clock());
        client.handle_bytes(b":bob!b@host PRIVMSG me :psst\r\n", client.clock());
        let bob = |client: &Client| client.targets().remove(1);
        let known = bob(&client).person;
        assert!(known.is_some() && known.as_ref() == client.person("bob"));
        assert_eq!(bob(&client).online, None, "nobody watches them");

        client.send(
            crate::command::Command::WatchNicks {
                nicks: alloc::vec!["BOB".to_string()],
            },
            client.clock(),
        );
        client.handle_bytes(b":s 730 me :bob!b@host\r\n", client.clock());
        assert_eq!(bob(&client).online, Some(true));
        client.handle_bytes(b":s 731 me :bob\r\n", client.clock());
        assert_eq!(bob(&client).online, Some(false));
        client.handle_disconnected();
        assert_eq!(bob(&client).online, None);

        let channel = client.targets().remove(0);
        assert_eq!((channel.person, channel.online), (None, None));
    }

    #[test]
    fn the_list_has_the_metadata_of_each_chat_in_one_place() {
        let mut client = connected();
        client.handle_bytes(b":bob!b@host PRIVMSG me :psst\r\n", client.clock());
        for line in [
            "METADATA #obby avatar * :room",
            "METADATA bob avatar * :face",
        ] {
            super::super::testing::hears(&mut client, &alloc::format!(":s {line}"));
        }
        let [channel, bob] = client.targets().try_into().expect("two chats");
        assert_eq!(channel.channel_metadata["avatar"], "room");
        assert!(bob.channel_metadata.is_empty());
        assert_eq!(bob.person.expect("bob").metadata["avatar"], "face");
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_channel_says_which_kind_of_call_it_holds() {
        use crate::voice::VoiceRoomKind;

        let mut client = connected();
        client.handle_bytes(
            b":s 005 me CHANTYPES=#^$ :are supported\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b":me!u@h JOIN ^lobby\r\n:me!u@h JOIN $stage\r\n",
            client.clock(),
        );
        let kinds: BTreeMap<String, Option<VoiceRoomKind>> = client
            .targets()
            .into_iter()
            .map(|target| (target.name, target.call_kind))
            .collect();
        assert_eq!(kinds["#obby"], None);
        assert_eq!(kinds["^lobby"], Some(VoiceRoomKind::Publish));
        assert_eq!(kinds["$stage"], Some(VoiceRoomKind::Stream));
    }

    #[test]
    fn members_carry_who_they_are_and_what_they_hold() {
        let client = connected();
        let members = client.members("#OBBY");
        let listed: Vec<(&str, &str)> = members
            .iter()
            .map(|member| (member.person.nick.as_str(), member.prefixes.as_str()))
            .collect();
        assert_eq!(listed, [("alice", "@"), ("bob", ""), ("me", "")]);
        assert_eq!(client.members("#elsewhere"), [] as [Member; 0]);
    }

    #[test]
    fn messages_page_backwards_without_overlap() {
        let mut client = connected();
        for i in 0..5 {
            client.handle_bytes(
                alloc::format!(":bob!u@h PRIVMSG #obby :{i}\r\n").as_bytes(),
                client.clock(),
            );
        }
        let texts = |page: &[&ChatMessage]| {
            page.iter()
                .map(|message| message.text.clone())
                .collect::<Vec<_>>()
        };
        let newest = client.messages("#obby", None, 2);
        assert_eq!(texts(&newest), ["3", "4"]);
        let before = newest.first().map(|message| message.key);
        assert_eq!(texts(&client.messages("#obby", before, 2)), ["1", "2"]);
        assert_eq!(client.messages("nobody", None, 2), [] as [&ChatMessage; 0]);
    }

    #[test]
    fn a_stored_message_takes_an_edit_the_way_the_held_one_does() {
        let mut client = connected();
        client.handle_connected(true, client.clock());
        let mut feed = |line: &str| {
            client.handle_bytes(alloc::format!("{line}\r\n").as_bytes(), client.clock());
            core::iter::from_fn(|| client.poll_event()).last()
        };
        feed(":s 001 me :Welcome");
        feed(":s 005 me CASEMAPPING=rfc1459 :are supported by this server");
        let Some(Event::ModelChanged {
            change:
                ModelChange::MessageAdded {
                    message: mut stored,
                    ..
                },
        }) = feed("@msgid=m1 :me!u@h PRIVMSG #obby :hi")
        else {
            panic!("the message was not added");
        };
        for line in [
            "@+draft/reply=m1;+draft/react=👍 :[a]!u@h TAGMSG #obby",
            "@+draft/reply=m1;+draft/react=👍 :alice!u@h TAGMSG #obby",
            "@+draft/reply=m1;+draft/unreact=👍 :{A}!u@h TAGMSG #obby",
            ":alice!u@h REDACT #obby m1 :oops",
        ] {
            let Some(Event::ModelChanged {
                change: ModelChange::MessageEdited { edit, .. },
            }) = feed(line)
            else {
                panic!("no edit came from {line}");
            };
            *stored = Client::edited(*stored, &edit, Casemapping::Rfc1459);
        }
        assert_eq!(stored.reactions["👍"], ["alice"]);
        assert_eq!(client.messages("#obby", None, 1), [&*stored]);
    }

    #[test]
    fn person_folds_the_nick() {
        let client = connected();
        assert_eq!(
            client.person("ALICE").map(|person| person.nick.as_str()),
            Some("alice")
        );
        assert!(client.person("stranger").is_none());
    }
}
