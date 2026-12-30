//! Watching whether people are online.
//!
//! MONITOR asks the server to tell us when a nick comes or goes, instead of us polling with ISON.
//! The list has a server-set limit, and asking past it is refused for the whole request rather than
//! partially, so the limit has to be respected on our side.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Casemapping};

/// Who we are watching, and whether each is online.
#[derive(Debug, Clone, Default)]
pub struct WatchList {
    /// Each person with the spellings of their nick that another server could tell apart.
    watching: BTreeMap<CaseFolded, BTreeMap<CaseFolded, String>>,
    /// Who is here, with their nick as the server spells it.
    online: BTreeMap<CaseFolded, String>,
}

impl WatchList {
    /// Watch nobody.
    pub fn new() -> Self {
        Self::default()
    }

    /// Note that we asked to watch these.
    pub(crate) fn watch(&mut self, casemapping: Casemapping, nicks: &[String]) {
        for nick in nicks {
            let spellings = self.watching.entry(casemapping.fold(nick)).or_default();
            spellings.insert(Casemapping::Ascii.fold(nick), nick.clone());
        }
    }

    /// Note that we asked to stop watching these.
    pub(crate) fn unwatch(&mut self, casemapping: Casemapping, nicks: &[String]) {
        for nick in nicks {
            let folded = casemapping.fold(nick);
            self.watching.remove(&folded);
            self.online.remove(&folded);
        }
    }

    /// Follow the casemapping the server just stated.
    pub(crate) fn refold(&mut self, casemapping: Casemapping) {
        for spellings in core::mem::take(&mut self.watching).into_values() {
            for nick in spellings.into_values() {
                self.watch(casemapping, &[nick]);
            }
        }
        for nick in core::mem::take(&mut self.online).into_values() {
            self.mark_online(casemapping.fold(&nick), nick);
        }
    }

    /// Record that someone we watch is online.
    pub(crate) fn mark_online(&mut self, folded: CaseFolded, nick: String) {
        if self.is_watching(&folded) {
            self.online.insert(folded, nick);
        }
    }

    /// Record that someone is offline.
    pub(crate) fn mark_offline(&mut self, folded: &CaseFolded) {
        self.online.remove(folded);
    }

    /// True when we are watching this nick.
    pub fn is_watching(&self, folded: &CaseFolded) -> bool {
        self.watching.contains_key(folded)
    }

    /// True when this nick is online, as far as the server has told us.
    pub fn is_online(&self, folded: &CaseFolded) -> bool {
        self.online.contains_key(folded)
    }

    /// Everyone we are watching, as the host spelled them, and whether they are online.
    pub fn watched(&self) -> impl Iterator<Item = (&str, bool)> {
        self.watching.iter().filter_map(|(folded, spellings)| {
            let (_, nick) = spellings.first_key_value()?;
            Some((nick.as_str(), self.is_online(folded)))
        })
    }

    /// Every nick a new connection has to ask for, before it says how it folds them.
    pub(crate) fn nicks(&self) -> Vec<String> {
        let spellings = self.watching.values().flat_map(BTreeMap::values);
        spellings.cloned().collect()
    }

    /// How many we are watching.
    pub fn len(&self) -> usize {
        self.watching.len()
    }

    /// True when we are watching nobody.
    pub fn is_empty(&self) -> bool {
        self.watching.is_empty()
    }

    /// Nobody is online until the server says so, which is what a dropped link resets us to.
    pub(crate) fn forget_presence(&mut self) {
        self.online.clear();
    }
}

/// Split a list of targets into requests that each stay inside the server's limit.
///
/// A `MONITOR +` naming more than `limit` targets is refused whole, so a caller with a long list has
/// to send several requests rather than one and hope.
pub(crate) fn batched(targets: &[String], limit: usize) -> Vec<String> {
    let per_request = limit.max(1);
    targets
        .chunks(per_request)
        .map(|chunk| chunk.join(","))
        .collect()
}

/// Read the targets out of a comma-separated MONITOR parameter.
pub(crate) fn split_targets(list: &str) -> Vec<String> {
    list.split(',')
        .filter(|target| !target.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(nick: &str) -> CaseFolded {
        Casemapping::Rfc1459.fold(nick)
    }

    fn watching(nick: &str) -> WatchList {
        let mut monitor = WatchList::new();
        monitor.watch(Casemapping::Rfc1459, &[nick.to_string()]);
        monitor
    }

    #[test]
    fn watching_someone_says_nothing_about_whether_they_are_here() {
        let monitor = watching("alice");
        assert!(monitor.is_watching(&fold("alice")));
        assert!(
            !monitor.is_online(&fold("alice")),
            "we have not heard yet, and guessing online would show a false green dot"
        );
    }

    /// Alice, whom we watch and who is here.
    fn alice_online() -> WatchList {
        let mut monitor = watching("alice");
        monitor.mark_online(fold("alice"), "alice".to_string());
        monitor
    }

    #[test]
    fn going_offline_keeps_someone_on_the_list() {
        let mut monitor = alice_online();
        assert!(monitor.is_online(&fold("alice")));

        monitor.mark_offline(&fold("alice"));
        assert!(
            monitor.is_watching(&fold("alice")),
            "going offline is not the same as being dropped"
        );
        assert!(!monitor.is_online(&fold("alice")));
    }

    #[test]
    fn dropping_someone_forgets_both_facts() {
        let mut monitor = alice_online();
        monitor.unwatch(Casemapping::Rfc1459, &["Alice".to_string()]);
        assert!(!monitor.is_watching(&fold("alice")));
        assert!(!monitor.is_online(&fold("alice")));
    }

    #[test]
    fn folding_means_one_person_however_they_are_spelled() {
        let mut monitor = watching("[alice]");
        monitor.mark_online(fold("[Alice]"), "[Alice]".to_string());
        assert!(
            monitor.is_online(&fold("{ALICE}")),
            "rfc1459 folds braces onto brackets, so this is the same person"
        );
        assert_eq!(monitor.len(), 1);
    }

    #[test]
    fn a_dropped_link_forgets_who_was_here_but_not_who_we_watch() {
        let mut monitor = alice_online();
        monitor.forget_presence();
        assert!(monitor.is_watching(&fold("alice")));
        assert!(
            !monitor.is_online(&fold("alice")),
            "presence from the old link says nothing about the new one"
        );
    }

    #[test]
    fn a_long_list_is_split_to_stay_inside_the_servers_limit() {
        let targets: Vec<String> = (0..7).map(|i| alloc::format!("nick{i}")).collect();
        let requests = batched(&targets, 3);
        assert_eq!(
            requests,
            [
                "nick0,nick1,nick2".to_string(),
                "nick3,nick4,nick5".to_string(),
                "nick6".to_string()
            ],
            "one oversized request is refused whole, so it has to be several"
        );
    }

    #[test]
    fn a_limit_of_zero_still_makes_progress() {
        let targets = alloc::vec!["alice".to_string()];
        assert_eq!(batched(&targets, 0), ["alice".to_string()]);
    }

    #[test]
    fn reading_a_target_list_ignores_empty_entries() {
        assert_eq!(
            split_targets("alice,,bob,"),
            ["alice".to_string(), "bob".to_string()]
        );
        assert_eq!(split_targets(""), [] as [String; 0]);
    }
}
