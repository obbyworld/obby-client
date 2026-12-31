//! A server that takes messages, relays them, and gives them out again as history.

use crate::Lists;
use crate::world::{CHANNELS, Chat, NAMES, SEATS, World, chat_of, person};
use obby_client::proto::{RawMessage, format_server_time, parse_server_time};
use std::collections::BTreeSet;

/// One message the server took. Its number in the log is its id.
pub(crate) struct Said {
    pub(crate) time_ms: u64,
    pub(crate) from: Chat,
    pub(crate) to: Chat,
    pub(crate) text: String,
}

impl Said {
    /// The chat this is in for somebody, or `None` when it is none of their business.
    pub(crate) fn chat_for(&self, who: Chat) -> Option<Chat> {
        if self.to < CHANNELS || self.from == who {
            return Some(self.to);
        }
        (self.to == who).then_some(self.from)
    }
}

/// What the server knows about one connection.
#[derive(Default)]
pub(crate) struct Session {
    is_registered: bool,
    in_channels: BTreeSet<Chat>,
    batch: Option<(RawMessage, Vec<String>)>,
}

impl World {
    fn tell(&mut self, seat: usize, line: impl Into<String>) {
        self.seats[seat].down.push_back(line.into());
    }

    pub(crate) fn serve(&mut self, seat: usize, line: &str) {
        let line = RawMessage::parse(line).expect("the engine writes lines that parse");
        let nick = NAMES[person(seat)];
        let param = |at: usize| line.param(at).unwrap_or_default();
        let label = label_of(&line);
        match (line.command.as_str(), param(0)) {
            ("CAP", "LS") => self.tell(seat, format!(":s CAP * LS :{}", self.capabilities())),
            ("CAP", "REQ") => self.tell(seat, format!(":s CAP * ACK :{}", param(1))),
            ("CAP", "END") => self.welcome(seat),
            _ if !self.seats[seat].session.is_registered => {}
            ("PING", token) => self.tell(seat, format!(":s PONG s :{token}")),
            ("JOIN", names) => {
                for name in names.split(',') {
                    let chat = chat_of(name).expect("a channel we have");
                    self.seats[seat].session.in_channels.insert(chat);
                    let next = self.log.len();
                    self.seats[seat].since.entry(chat).or_insert(next);
                    let time = format_server_time(self.now_ms);
                    self.tell(seat, format!("@time={time} :{nick}!u@h JOIN {name}"));
                    if self.habits.markers {
                        self.tell_marker(seat, chat);
                    }
                }
            }
            ("PRIVMSG", target) => match &mut self.seats[seat].session.batch {
                Some((_, texts)) => texts.push(param(1).to_string()),
                None => self.take_message(seat, target, param(1).to_string(), &label),
            },
            ("BATCH", "+m") => self.seats[seat].session.batch = Some((line.clone(), Vec::new())),
            ("BATCH", _) => {
                let batch = self.seats[seat].session.batch.take();
                let (opening, texts) = batch.expect("a batch that is open");
                let target = opening.param(2).unwrap_or_default();
                self.take_message(seat, target, texts.join("\n"), &label_of(&opening));
            }
            ("MARKREAD", name) => {
                let chat = chat_of(name).expect("a chat we have");
                match param(1).strip_prefix("timestamp=") {
                    Some(time) => self.move_marker(seat, chat, millis(time)),
                    None => self.tell_marker(seat, chat),
                }
            }
            ("CHATHISTORY", "TARGETS") => self.serve_targets(seat, &line),
            ("CHATHISTORY", _) => self.serve_history(seat, &line),
            _ => {}
        }
    }

    fn capabilities(&self) -> String {
        let habits = &self.habits;
        let offered = [
            ("server-time message-tags batch account-tag", true),
            ("echo-message", habits.echo),
            ("labeled-response", habits.labels),
            ("draft/read-marker", habits.markers),
            (
                "draft/multiline=max-bytes=4096,max-lines=15",
                habits.multiline,
            ),
            ("draft/chathistory", habits.history),
        ];
        let held = offered.iter().filter(|(_, is_on)| *is_on);
        held.map(|(name, _)| *name).collect::<Vec<_>>().join(" ")
    }

    fn welcome(&mut self, seat: usize) {
        let nick = NAMES[person(seat)];
        self.seats[seat].session.is_registered = true;
        if self.habits.markers {
            self.tell(seat, format!(":s 900 {nick} {nick}!u@h {nick} :Hello"));
        }
        let limit = self.habits.limit;
        self.tell(seat, format!(":s 001 {nick} :Welcome"));
        self.tell(
            seat,
            format!(":s 005 {nick} TARGMAX=JOIN:2 CHATHISTORY={limit} :are ok"),
        );
        let next = self.log.len();
        for chat in CHANNELS..NAMES.len() {
            self.seats[seat].since.entry(chat).or_insert(next);
        }
    }

    fn tell_marker(&mut self, seat: usize, chat: Chat) {
        self.tell(seat, self.marker_line(seat, chat));
    }

    pub(crate) fn marker_line(&self, seat: usize, chat: Chat) -> String {
        let marker = self.markers.get(&(seat, chat)).map_or_else(
            || "*".to_string(),
            |at_ms| format!("timestamp={}", format_server_time(*at_ms)),
        );
        format!(":s MARKREAD {} {marker}", NAMES[chat])
    }

    pub(crate) fn move_marker(&mut self, seat: usize, chat: Chat, at_ms: u64) {
        let held = self.markers.entry((seat, chat)).or_default();
        *held = at_ms.max(*held);
        let read_ms = self.seats[seat].read_ms.entry(chat).or_default();
        *read_ms = at_ms.max(*read_ms);
        if self.seats[seat].session.is_registered {
            self.tell_marker(seat, chat);
        }
    }

    fn take_message(&mut self, seat: usize, target: &str, text: String, label: &str) {
        let to = chat_of(target).expect("a chat we have");
        if self.muted.contains(&to) {
            let nick = NAMES[person(seat)];
            let tags = tags([label]);
            return self.tell(seat, format!("{tags}:s 404 {nick} {target} :No"));
        }
        self.relay(person(seat), to, text, Some((seat, label)));
    }

    /// Take a message and pass it on. `through` is the seat it came from, with its label.
    pub(crate) fn relay(
        &mut self,
        from: Chat,
        to: Chat,
        text: String,
        through: Option<(usize, &str)>,
    ) {
        let time_ms = self.now_ms;
        self.log.push(Said {
            time_ms,
            from,
            to,
            text,
        });
        let number = self.log.len() - 1;
        for seat in 0..SEATS {
            let Session {
                is_registered,
                in_channels,
                ..
            } = &self.seats[seat].session;
            let is_there = match self.log[number].chat_for(person(seat)) {
                Some(chat) if chat < CHANNELS => in_channels.contains(&chat),
                chat => chat.is_some() && *is_registered,
            };
            let label = through.filter(|(sender, _)| *sender == seat);
            let label = label.map(|(_, label)| label);
            match label {
                _ if !is_there => {}
                Some("") if !self.habits.echo => {}
                Some(label) if !self.habits.echo => self.tell(seat, format!("@{label} :s ACK")),
                label => {
                    let lines = self.lines_of(number, label.unwrap_or_default());
                    self.seats[seat].down.extend(lines);
                }
            }
        }
    }

    /// One message as a client gets it, with one more tag.
    fn lines_of(&self, number: usize, tag: &str) -> Vec<String> {
        let Said {
            time_ms,
            from,
            to,
            text,
        } = &self.log[number];
        let time = format!("time={}", format_server_time(*time_ms));
        let msgid = format!("msgid=id{number}");
        let tags = tags([tag, &time, if self.habits.msgid { &msgid } else { "" }]);
        let (from, to) = (NAMES[*from], NAMES[*to]);
        if !text.contains('\n') {
            return vec![format!("{tags}:{from}!u@h PRIVMSG {to} :{text}")];
        }
        let outer = if tag.starts_with("batch=") {
            format!("@{tag} ")
        } else {
            String::new()
        };
        let mut lines = vec![format!("{tags}:{from}!u@h BATCH +x draft/multiline {to}")];
        let texts = text.split('\n');
        lines.extend(texts.map(|text| format!("@batch=x :{from}!u@h PRIVMSG {to} :{text}")));
        lines.push(format!("{outer}:s BATCH -x"));
        lines
    }

    /// The numbers of what somebody may see of a chat, oldest first.
    fn history(&self, seat: usize, chat: Chat) -> Vec<usize> {
        let first = self.seats[seat].since.get(&chat).copied();
        (first.unwrap_or(self.log.len())..self.log.len())
            .filter(|number| self.log[*number].chat_for(person(seat)) == Some(chat))
            .collect()
    }

    /// How much of what a client asks for we serve at once.
    fn limit(&self, line: &RawMessage) -> usize {
        let asked = line.trailing().and_then(|limit| limit.parse().ok());
        self.habits.limit.min(asked.expect("a limit is a number"))
    }

    /// What a push says of one of the last messages for somebody.
    pub(crate) fn pushed(&self, seat: usize, back: usize) -> Option<String> {
        let who = person(seat);
        let is_for_them = |number: &usize| {
            let said = &self.log[*number];
            let chat = said.chat_for(who);
            let since = chat.and_then(|chat| self.seats[seat].since.get(&chat));
            said.from != who && !said.text.contains('\n') && since.is_some_and(|at| at <= number)
        };
        let mut numbers = (0..self.log.len()).rev().filter(is_for_them);
        self.lines_of(numbers.nth(back)?, "").pop()
    }

    fn serve_targets(&mut self, seat: usize, line: &RawMessage) {
        match self.habits.lists {
            Lists::Given => {}
            Lists::Unanswered => return,
            Lists::Refused => {
                let tags = tags([&label_of(line)]);
                let no = "FAIL CHATHISTORY INVALID_PARAMS TARGETS :No";
                return self.tell(seat, format!("{tags}:s {no}"));
            }
        }
        let (after_ms, before_ms) = (place(line, 1), place(line, 2));
        let mut found: Vec<(u64, Chat)> = (0..NAMES.len())
            .filter_map(|chat| Some((self.log[*self.history(seat, chat).last()?].time_ms, chat)))
            .filter(|(time_ms, _)| after_ms < *time_ms && *time_ms < before_ms)
            .collect();
        found.sort_unstable();
        // nobody could ask for the rest of a list that is cut within one moment
        let cut = found.get(self.limit(line) - 1).map(|(time_ms, _)| *time_ms);
        let all = found.len();
        found.retain(|(time_ms, _)| cut.is_none_or(|cut| *time_ms <= cut));
        let is_all = found.len() == all;
        let end = self.end_tag(is_all);
        let tags = tags([&label_of(line), end]);
        self.tell(seat, format!("{tags}:s BATCH +t draft/chathistory-targets"));
        for (time_ms, chat) in found {
            let time = format_server_time(time_ms);
            let name = NAMES[chat];
            self.tell(
                seat,
                format!("@batch=t :s CHATHISTORY TARGETS {name} {time}"),
            );
        }
        self.tell(seat, ":s BATCH -t");
    }

    fn end_tag(&self, is_all: bool) -> &'static str {
        if self.habits.marks_end && is_all {
            "draft/chathistory-end"
        } else {
            ""
        }
    }

    fn serve_history(&mut self, seat: usize, line: &RawMessage) {
        let name = line.param(1).unwrap_or_default();
        let chat = chat_of(name).expect("a chat we have");
        let mut page = self.history(seat, chat);
        page.retain(|number| place(line, 2) < self.log[*number].time_ms);
        let limit = self.limit(line);
        let is_all;
        if line.param(0) == Some("LATEST") {
            is_all = page.len() <= limit;
            page.drain(..page.len().saturating_sub(limit));
        } else {
            page.retain(|number| self.log[*number].time_ms < place(line, 3));
            is_all = page.len() <= limit;
            page.truncate(limit);
        }
        let label = label_of(line);
        if page.is_empty() && self.habits.acks_nothing && !label.is_empty() {
            return self.tell(seat, format!("@{label} :s ACK"));
        }
        let tags = tags([&label, self.end_tag(is_all)]);
        self.tell(seat, format!("{tags}:s BATCH +h chathistory {name}"));
        for number in page {
            let lines = self.lines_of(number, "batch=h");
            self.seats[seat].down.extend(lines);
        }
        self.tell(seat, ":s BATCH -h");
    }
}

fn millis(time: &str) -> u64 {
    parse_server_time(time).expect("the engine writes a time we can read")
}

/// The moment this parameter names. The engine asks by an id only when the app does.
fn place(line: &RawMessage, at: usize) -> u64 {
    let given = line.param(at).unwrap_or_default();
    given.strip_prefix("timestamp=").map_or(0, millis)
}

/// The label of a line as a tag, or nothing.
fn label_of(line: &RawMessage) -> String {
    line.tag("label")
        .map_or_else(String::new, |label| format!("label={label}"))
}

/// The tags that are not empty, in front of a line.
fn tags<const N: usize>(tags: [&str; N]) -> String {
    let held: Vec<&str> = tags.into_iter().filter(|tag| !tag.is_empty()).collect();
    if held.is_empty() {
        return String::new();
    }
    format!("@{} ", held.join(";"))
}
