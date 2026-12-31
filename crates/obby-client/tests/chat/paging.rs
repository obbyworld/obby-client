//! Paging through a chat where several people wrote in the same moment, on every kind of server.
//!
//! `PROPTEST_CASES` says how many runs to try, and `PROPTEST_RNG_SEED` which ones.

use super::{NOW, hear, hear_at, registered, written};
use obby_client::{ChatMessage, Client, Command, Event, HistoryPoint, HistoryRange, Now};
use obby_proto::{RawMessage, format_server_time, parse_server_time};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::collections::BTreeSet;

/// How a server finds the place a client asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Ergo takes an id for the exact time of its message, and keeps messages as they arrived, which
    /// is not always the order of their times.
    Arrival,
    /// `UnrealIRCd` and `ObbyIRCd` keep a channel in order and find the message itself.
    Position,
    /// `ObbyIRCd` takes an id in a private chat for the millisecond of its message.
    Millisecond,
    /// soju knows no ids.
    TimeOnly,
}

const KINDS: [Kind; 4] = [
    Kind::Arrival,
    Kind::Position,
    Kind::Millisecond,
    Kind::TimeOnly,
];

/// The most a server gives at once.
const MOST: usize = 50;

/// The start of the history, in milliseconds.
const START_MS: u64 = 1_767_225_600_000;

struct Server {
    kind: Kind,
    /// The time of each message in microseconds. Its id is its index.
    log: Vec<(usize, u64)>,
}

impl Server {
    fn new(kind: Kind, mut log: Vec<(usize, u64)>) -> Self {
        if kind != Kind::Arrival {
            log.sort_by_key(|(_, time)| time / 1_000);
        }
        Self { kind, log }
    }

    /// Whether a message lies behind this place, on the side of what is newer or older.
    fn is_past(&self, at: usize, place: &str, is_newer: bool) -> bool {
        let (_, time) = self.log[at];
        let is_beyond = |time: u64, edge: u64| if is_newer { edge < time } else { time < edge };
        let Some(id) = place.strip_prefix("msgid=m") else {
            let edge_ms = place.strip_prefix("timestamp=").and_then(parse_server_time);
            return is_beyond(time / 1_000, edge_ms.expect("a time"));
        };
        let id: usize = id.parse().expect("an id we gave");
        let edge = self.log.iter().position(|(held, _)| *held == id);
        let edge = edge.expect("a message we have");
        match self.kind {
            Kind::Arrival => is_beyond(time, self.log[edge].1),
            Kind::Position if is_newer => edge < at,
            Kind::Position => at < edge,
            Kind::Millisecond => is_beyond(time / 1_000, self.log[edge].1 / 1_000),
            Kind::TimeOnly => unreachable!("it refuses an id"),
        }
    }

    fn answer(&self, line: &str) -> Vec<String> {
        let line = RawMessage::parse(line).expect("a line");
        let param = |at: usize| line.param(at).unwrap_or_default();
        let limit: usize = line
            .trailing()
            .and_then(|limit| limit.parse().ok())
            .expect("a limit");
        let all = 0..self.log.len();
        let (found, is_newest): (Vec<usize>, bool) = match param(0) {
            "LATEST" => (all.collect(), true),
            "BEFORE" => (
                all.filter(|at| self.is_past(*at, param(2), false))
                    .collect(),
                true,
            ),
            "AFTER" => (
                all.filter(|at| self.is_past(*at, param(2), true)).collect(),
                false,
            ),
            "BETWEEN" => {
                let is_in = |at: &usize| {
                    self.is_past(*at, param(2), true) && self.is_past(*at, param(3), false)
                };
                (all.filter(is_in).collect(), false)
            }
            other => panic!("nobody asked for {other}"),
        };
        let cut = found.len().saturating_sub(limit.min(MOST));
        let page = if is_newest {
            &found[cut..]
        } else {
            &found[..found.len() - cut]
        };
        let mut lines = vec![":s BATCH +h chathistory #obby".to_string()];
        lines.extend(page.iter().map(|at| {
            let (id, time) = self.log[*at];
            let time = format_server_time(time / 1_000);
            format!("@batch=h;time={time};msgid=m{id} :bob!u@h PRIVMSG #obby :{id}")
        }));
        lines.push(":s BATCH -h".into());
        lines
    }
}

/// Ask for one page, and give the messages and whether that was the end.
fn page(
    client: &mut Client,
    server: &Server,
    now: &mut Now,
    range: HistoryRange,
    limit: u16,
) -> (Vec<ChatMessage>, bool) {
    let target = "#obby".into();
    client.send(
        Command::History {
            id: 1,
            target,
            range,
            limit,
        },
        *now,
    );
    for _ in 0..20 {
        now.monotonic_ms += 20_000;
        client.tick(*now);
        let mut asked = written(client);
        asked.retain(|line| line.starts_with("CHATHISTORY"));
        assert_eq!(asked.len(), 1, "{asked:?}");
        let answer = server.answer(&asked[0]);
        let answer: Vec<&str> = answer.iter().map(String::as_str).collect();
        for event in hear_at(client, *now, &answer) {
            if let Event::HistoryPage {
                messages, is_empty, ..
            } = event
            {
                return (messages, is_empty);
            }
        }
    }
    panic!("the page never came")
}

fn point(message: &ChatMessage) -> HistoryPoint {
    HistoryPoint {
        msgid: message.msgid.clone(),
        time_ms: message.key.time_ms,
    }
}

/// Page from one end to the other as a host does, and give what it found.
fn read_all(server: &Server, limit: u16, way: &str) -> BTreeSet<usize> {
    let mut client = registered("server-time message-tags batch draft/chathistory");
    hear(&mut client, &[":me!u@h JOIN #obby"]);
    let mut tokens = format!(":s 005 me CHATHISTORY={MOST}");
    if server.kind == Kind::TimeOnly {
        tokens.push_str(" MSGREFTYPES=timestamp");
    }
    hear(&mut client, &[&format!("{tokens} :are supported")]);
    written(&mut client);

    let named = |id: usize| {
        let (_, time) = server.log.iter().find(|(held, _)| *held == id).expect("it");
        HistoryPoint {
            msgid: Some(format!("m{id}")),
            time_ms: time / 1_000,
        }
    };
    let ids = server.log.iter().map(|(id, time)| (time, id));
    let (first, last) = (ids.clone().min().expect("one"), ids.max().expect("one"));
    // a gap is between two moments, and names no message
    let place = |at: HistoryPoint| HistoryPoint {
        msgid: at.msgid.filter(|_| way != "MOMENTS"),
        ..at
    };
    let (mut from, to) = (place(named(*first.1)), place(named(*last.1)));
    let mut found = BTreeSet::new();
    let mut range = HistoryRange::Latest;
    if way != "BEFORE" {
        found.extend([*first.1, *last.1]);
    }
    let mut now = NOW;
    for _ in 0..=server.log.len() {
        match way {
            "AFTER" => range = HistoryRange::After { at: from.clone() },
            "BETWEEN" | "MOMENTS" => {
                range = HistoryRange::Between {
                    from: from.clone(),
                    to: to.clone(),
                }
            }
            _ => {}
        }
        let (messages, is_end) = page(&mut client, server, &mut now, range.clone(), limit);
        let known = match &range {
            HistoryRange::Before { at } => at.msgid.clone(),
            _ => from.msgid.clone().filter(|_| way != "BEFORE"),
        };
        assert!(known.is_none() || messages.iter().all(|message| message.msgid != known));
        found.extend(messages.iter().map(|message| {
            let id = message.msgid.as_ref().expect("an id");
            id[1..].parse::<usize>().expect("an id we gave")
        }));
        if is_end || (["BETWEEN", "MOMENTS"].contains(&way) && from.time_ms >= to.time_ms) {
            return found;
        }
        if way == "BEFORE" {
            let oldest = messages.iter().min_by_key(|message| message.key.time_ms);
            range = HistoryRange::Before {
                at: point(oldest.expect("one")),
            };
        } else {
            let newest = messages.iter().max_by_key(|message| message.key.time_ms);
            from = place(point(newest.expect("one")));
        }
    }
    panic!("the history never ends")
}

/// Bursts of messages, each some microseconds after the other, which arrive a little out of order.
fn log() -> impl Strategy<Value = Vec<(usize, u64)>> {
    let gap = prop::sample::select(vec![0, 1, 90, 700, 2_000, 60_000_000]);
    let message = (gap, prop::sample::select(vec![0, 0, 80, 1_500, 9_000]));
    prop::collection::vec(message, 1..=40).prop_map(|gaps| {
        let mut time = START_MS * 1_000;
        let mut log = Vec::new();
        for (id, (gap, late)) in gaps.into_iter().enumerate() {
            time += gap;
            log.push((time + late, (id, time)));
        }
        log.sort_unstable();
        log.into_iter().map(|(_, message)| message).collect()
    })
}

fn config() -> ProptestConfig {
    let chosen = ProptestConfig::default();
    ProptestConfig {
        rng_seed: match chosen.rng_seed {
            RngSeed::Random => RngSeed::Fixed(0),
            seed @ RngSeed::Fixed(_) => seed,
        },
        failure_persistence: None,
        ..chosen
    }
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn paging_through_a_chat_finds_every_message(
        log in log(),
        limit in prop::sample::select(vec![1, 2, 3, 7, 50]),
        kind in prop::sample::select(KINDS.to_vec()),
        way in prop::sample::select(vec!["BEFORE", "AFTER", "BETWEEN", "MOMENTS"]),
    ) {
        let all: BTreeSet<usize> = log.iter().map(|(id, _)| *id).collect();
        let found = read_all(&Server::new(kind, log), limit, way);
        let lost: Vec<_> = all.difference(&found).collect();
        prop_assert!(lost.is_empty(), "{lost:?} never came");
    }
}

#[test]
fn more_messages_in_one_moment_than_a_page_holds_do_not_end_the_history() {
    let mut log: Vec<_> = (0..200).map(|id| (id, START_MS * 1_000 + 500)).collect();
    log[0].1 -= 60_000_000;
    log[199].1 += 60_000_000;
    for way in ["BEFORE", "AFTER"] {
        let found = read_all(&Server::new(Kind::Position, log.clone()), 50, way);
        assert_eq!(found.len(), 200, "{way}");
        for kind in KINDS {
            let found = read_all(&Server::new(kind, log.clone()), 50, way);
            assert!(found.contains(&0) && found.contains(&199), "{kind:?} {way}");
        }
    }
}
