//! Two clients that use everything at once, on servers that say anything, held against these rules:
//!
//! - One write is one line, and holds no secret and no private text in the clear.
//! - Nothing the host prints or reads in an event holds a secret.
//! - Every send, page of history and other command with an id ends once.
//! - The host is told every unread count, and knows the same ones the client does.
//! - The client never wants to be woken for a moment that is over.
//!
//! `lines.txt` has what the server says and `commands.txt` what the host asks for, one on a line. A
//! failure prints its seed and what happened last. `SEED`, `SEEDS` and `STEPS` choose what runs.

#[cfg(test)]
mod words;
#[cfg(test)]
mod world;

use world::World;

#[test]
fn no_server_breaks_a_rule() {
    let number = |name: &str, default: u64| {
        std::env::var(name).map_or(default, |text| text.parse().expect("a number"))
    };
    let first = number("SEED", 1);
    let (mut encrypted, mut sent) = (0, 0);
    for seed in first..first + number("SEEDS", 40) {
        let mut world = World::new(seed);
        for _ in 0..number("STEPS", 600) {
            world.step();
        }
        encrypted += world.private_texts();
        sent += world.finish();
    }
    assert!(encrypted > 0, "somebody has to encrypt");
    println!("{sent} messages were sent, {encrypted} of them to encrypted chats");
}
