//! Two clients on a small server with history, over links that drop at any line, checked after every
//! step against what the server knows. The rules are in `rules.rs`.
//!
//! `PROPTEST_CASES` says how many runs to try, and `PROPTEST_RNG_SEED` which ones.

#![cfg(test)]

mod host;
mod rules;
mod server;
mod world;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use world::{CHANNELS, NAMES, SEATS, Step, World};

/// What the server can do, and how it behaves where servers differ.
#[derive(Debug, Clone, Copy)]
#[expect(clippy::struct_excessive_bools, reason = "each is one habit")]
struct Habits {
    echo: bool,
    labels: bool,
    msgid: bool,
    markers: bool,
    multiline: bool,
    history: bool,
    lists: Lists,
    /// The most it serves at once.
    limit: usize,
    /// It marks a page that holds all there was.
    marks_end: bool,
    /// It answers a labelled request it has nothing for with an `ACK`.
    acks_nothing: bool,
    /// How far the host's clock is ahead of the server's.
    skew_ms: i64,
    /// How many messages the engine keeps in each chat.
    retention: usize,
    /// Everybody said and read something before the first step.
    is_primed: bool,
}

/// What the server does when somebody asks which chats have something new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lists {
    Given,
    Refused,
    Unanswered,
}

fn habits() -> impl Strategy<Value = Habits> {
    (
        any::<[bool; 7]>(),
        prop::bool::weighted(0.75),
        prop::bool::weighted(0.7),
        prop_oneof![
            4 => Just(Lists::Given),
            1 => Just(Lists::Refused),
            1 => Just(Lists::Unanswered),
        ],
        prop::sample::select(vec![2, 3, 100]),
        prop::sample::select(vec![0, 0, -600_000, 600_000]),
        prop::sample::select(vec![4, 500]),
    )
        .prop_map(
            |(flags, history, is_primed, lists, limit, skew_ms, retention)| {
                let [
                    echo,
                    labels,
                    msgid,
                    markers,
                    multiline,
                    marks_end,
                    acks_nothing,
                ] = flags;
                Habits {
                    echo,
                    labels,
                    // without an echo and an id nothing tells our own message in history from a new one
                    msgid: msgid || (history && !echo),
                    markers,
                    multiline,
                    history,
                    lists,
                    limit,
                    marks_end,
                    acks_nothing,
                    skew_ms,
                    // and we know it only while we hold it
                    retention: if history && !echo { 500 } else { retention },
                    is_primed,
                }
            },
        )
}

fn step() -> impl Strategy<Value = Step> {
    let (seat, chat, channel) = (0..SEATS, 0..NAMES.len(), 0..CHANNELS);
    let talker = CHANNELS + SEATS..NAMES.len();
    let wait = prop::sample::select(vec![0, 1, 1_000]);
    let ms = prop::sample::select(vec![10, 1_000, 5_000, 31_000]);
    let limit = prop::sample::select(vec![1, 3, 50]);
    let at = || (seat.clone(), chat.clone());
    prop_oneof![
        9 => (talker.clone(), 0..CHANNELS + SEATS, wait)
            .prop_map(|(from, to, wait)| Step::Say { from, to, wait }),
        1 => at().prop_map(|(seat, to)| Step::SayElsewhere { seat, to }),
        4 => (at(), 1..3_usize).prop_map(|((seat, to), lines)| Step::Send { seat, to, lines }),
        4 => (seat.clone(), 1..7_usize).prop_map(|(seat, lines)| Step::Up { seat, lines }),
        5 => (seat.clone(), 1..9_usize).prop_map(|(seat, lines)| Step::Down { seat, lines }),
        2 => ms.prop_map(|ms| Step::Tick { ms }),
        2 => seat.clone().prop_map(|seat| Step::Drop { seat }),
        3 => seat.clone().prop_map(|seat| Step::Connect { seat }),
        2 => seat.clone().prop_map(|seat| Step::Restart { seat }),
        3 => (seat.clone(), 0..6_usize).prop_map(|(seat, back)| Step::Push { seat, back }),
        1 => (seat.clone(), talker.clone(), 0..20_usize)
            .prop_map(|(seat, from, lines)| Step::PushOnReturn { seat, from, lines }),
        1 => at().prop_map(|(seat, chat)| Step::Read { seat, chat }),
        1 => at().prop_map(|(seat, chat)| Step::ReadElsewhere { seat, chat }),
        1 => at().prop_map(|(seat, chat)| Step::PushMarker { seat, chat }),
        1 => (at(), limit).prop_map(|((seat, chat), limit)| Step::Ask { seat, chat, limit }),
        2 => seat.clone().prop_map(|seat| Step::Fill { seat }),
        1 => channel.prop_map(|channel| Step::Mute { channel }),
        2 => Just(Step::Settle),
    ]
}

fn config() -> ProptestConfig {
    let chosen = ProptestConfig::default();
    ProptestConfig {
        cases: match std::env::var_os("PROPTEST_CASES") {
            None => 64,
            Some(_) => chosen.cases,
        },
        rng_seed: match chosen.rng_seed {
            RngSeed::Random => RngSeed::Fixed(0),
            seed @ RngSeed::Fixed(_) => seed,
        },
        failure_persistence: None,
        max_shrink_iters: 10_000,
        ..chosen
    }
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn whatever_happens_the_host_knows_what_the_server_knows(
        habits in habits(),
        steps in vec(step(), 0..=120),
    ) {
        let mut world = World::new(habits);
        for step in steps {
            world.take(step);
        }
        world.settle();
    }
}
