//! What has to hold, whatever happened.
//!
//! - A message the host does not have, with a later one that it has, lies in a gap.
//! - Nothing is there twice, in another chat, or as said by somebody else.
//! - A send ends once, and as sent only when the server has all of it.
//! - The unread counts are what somebody would count who looks at the messages.

use crate::Lists;
use crate::host::StoredChat;
use crate::world::{CHANNELS, NAMES, World, chat_of, person};
use obby_client::{ChatMessage, ReadMarker, SendFailure};
use std::collections::{BTreeMap, BTreeSet};

impl World {
    /// What has to hold after every write of the host.
    pub(crate) fn check(&self, seat: usize) {
        let me = NAMES[person(seat)];
        let said = self.log.iter().enumerate();
        let numbers: BTreeMap<&str, usize> = said.map(|(at, said)| (&*said.text, at)).collect();
        let mut seen = BTreeSet::new();
        for (name, chat) in &self.seats[seat].store.chats {
            let mut newest = None;
            for held in &chat.messages {
                let text = &held.text;
                let number = *numbers.get(&**text).expect("somebody said it");
                let said = &self.log[number];
                assert!(seen.insert(number), "{me} has {text:?} twice");
                let place = said.chat_for(person(seat)).map(|chat| NAMES[chat]);
                assert_eq!(place, Some(&**name), "where {me} has {text:?}");
                assert_eq!(held.sender, NAMES[said.from], "who said {text:?} to {me}");
                assert_eq!(held.own, said.from == person(seat), "whose is {text:?}");
                // a push can overtake what is on its way to us
                newest = newest.max((!held.pushed).then_some(number));
            }
            let missing = self.missing(seat, name, false);
            if let Some(number) = missing.iter().find(|number| Some(**number) < newest) {
                panic!(
                    "{me} misses {:?} and only knows of {:?}",
                    self.log[*number].text, chat.gaps
                );
            }
        }
        for target in self.seats[seat].client.targets() {
            let chat = self.seats[seat].store.chats.get(&target.name);
            assert_eq!(
                chat.map(|chat| chat.counts).unwrap_or_default(),
                (target.unread, target.mentions),
                "what {me} was told is unread in {}",
                target.name
            );
        }
    }

    /// The messages of a chat that the host does not have and no gap names.
    fn missing(&self, seat: usize, name: &str, is_settled: bool) -> Vec<usize> {
        let chat = chat_of(name).expect("a chat we have");
        let who = person(seat);
        let seat = &self.seats[seat];
        let nothing = StoredChat::default();
        let stored = seat.store.chats.get(name).unwrap_or(&nothing);
        let held: BTreeSet<&str> = stored.messages.iter().map(|held| &*held.text).collect();
        // the host shows its own message as waiting, or as one that may not have arrived
        let sends = seat.sends.values().filter(|sent| sent.end != Some(Ok(())));
        let waiting: BTreeSet<&str> = sends
            .flat_map(|sent| &sent.lines)
            .map(String::as_str)
            .collect();
        let since = seat.since.get(&chat).copied().unwrap_or(self.log.len());
        let all = (since..self.log.len()).filter(|at| self.log[*at].chat_for(who) == Some(chat));
        // an app asks by itself for what is older than its oldest message, but nobody tells it that
        // somebody wrote more than the one message it shows
        let is_whole = chat >= CHANNELS
            && self.habits.history
            && self.habits.lists == Lists::Given
            && self.habits.limit >= self.log.len();
        let is_older = |at: &usize| !held.is_empty() && !held.contains(&*self.log[*at].text);
        all.skip_while(|at| !(is_settled && is_whole) && is_older(at))
            .filter(|at| {
                let said = &self.log[*at];
                !held.contains(&*said.text)
                    && !stored.is_in_a_gap(said.time_ms)
                    && !said.text.split('\n').any(|line| waiting.contains(line))
            })
            .collect()
    }

    /// What has to hold as well once every line arrived.
    pub(crate) fn check_settled(&self, seat: usize) {
        for (chat, name) in NAMES.iter().enumerate() {
            let missing = self.missing(seat, name, true);
            // an app loads a channel it has nothing of when somebody opens it
            let stored = self.seats[seat].store.chats.get(*name);
            let is_empty = stored.is_none_or(|chat| chat.messages.is_empty());
            let is_found = chat < CHANNELS || self.habits.lists == Lists::Given;
            if self.habits.history && is_found && !(is_empty && chat < CHANNELS) {
                let missing: Vec<&str> = missing.iter().map(|at| &*self.log[*at].text).collect();
                assert_eq!(missing, [""; 0], "what never came to seat {seat}");
            }
        }
        self.check_sends(seat);
        self.check_counts(seat);
    }

    fn check_sends(&self, seat: usize) {
        let taken: BTreeSet<&str> = self
            .log
            .iter()
            .flat_map(|said| said.text.split('\n'))
            .collect();
        for sent in self.seats[seat].sends.values() {
            let lines = &sent.lines;
            let is_taken = |line: &String| taken.contains(&**line);
            match sent.end.as_ref().expect("every send ends") {
                Ok(()) => assert!(lines.iter().all(is_taken), "{lines:?} never arrived"),
                Err(SendFailure::Disconnected) => {
                    assert!(!lines.iter().any(is_taken), "{lines:?} did arrive");
                }
                Err(SendFailure::Refused { .. }) => {
                    assert!(!lines.iter().all(is_taken), "{lines:?} did arrive");
                }
                Err(_) => {}
            }
        }
    }

    fn check_counts(&self, index: usize) {
        let seat = &self.seats[index];
        for target in seat.client.targets() {
            let chat = chat_of(&target.name).expect("a chat we have");
            let read_ms = seat.read_ms.get(&chat).copied().unwrap_or_default();
            let stored = seat.store.chats.get(&target.name);
            let mut held: Vec<&ChatMessage> =
                stored.map_or_else(Vec::new, |chat| chat.messages.iter().collect());
            held.sort_by_key(|held| held.key);
            let live = held.iter().find(|held| !held.historical && !held.pushed);
            let first_ms = live.map_or(u64::MAX, |held| held.key.time_ms);
            let is_old = |held: &&ChatMessage| held.historical && held.key.time_ms <= first_ms;
            let is_all_ours = !target.is_channel && target.read_marker == ReadMarker::NeverRead;
            // nobody can tell whether that was said before we came
            let is_unsure = read_ms == 0 && !is_all_ours && held.iter().any(is_old);
            let times = |held: &[&ChatMessage]| -> Vec<u64> {
                held.iter().map(|held| held.key.time_ms).collect()
            };
            let kept = seat.client.messages(&target.name, None, usize::MAX);
            assert!(times(&held).ends_with(&times(&kept)), "{kept:?}");
            if held.len() > self.habits.retention {
                // the engine decides which messages of one moment are among the newest
                held = kept;
            } else if let Some(oldest) = kept.first() {
                // the engine counts nothing of a page from before what it holds, and a message that
                // came in two pages has another key in each
                let from = held.iter().position(|held| held.text == oldest.text);
                held.drain(..from.expect("the host holds what the engine holds"));
            }
            let is_unread = |held: &&&ChatMessage| !held.own && held.key.time_ms > read_ms;
            let unread: Vec<_> = held.iter().filter(is_unread).collect();
            let me = NAMES[person(index)];
            let mentions = unread.iter().filter(|held| held.text.contains(me)).count();
            if is_unsure {
                let live = unread.iter().filter(|held| !held.historical).count();
                let counted = target.unread as usize;
                assert!((live..=unread.len()).contains(&counted), "{counted} unread");
                continue;
            }
            assert_eq!(
                (target.unread as usize, target.mentions as usize),
                (unread.len(), mentions),
                "unread for {me} in {} with {:?}, read to {read_ms}",
                target.name,
                target.read_marker,
            );
        }
    }
}
