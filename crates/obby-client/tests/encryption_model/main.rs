//! Three clients, random users and a hostile server, held against these rules after every step:
//!
//! - A: no private text leaves in the clear.
//! - B: a text goes only into a chat that shows as encrypted, only the key whose number was shown
//!   reads it, and "verified" shows only under a number the user compared.
//! - C: no private text vanishes. It is read, comes back, or shows as one we cannot read, unless the
//!   network lost it where nobody can tell.
//! - D: nothing prints or stores a private text.
//!
//! A failure names its seed and its step. `SEED`, `SEEDS` and `STEPS` choose what runs.
#![cfg(feature = "e2ee")]

#[cfg(test)]
mod world;

use world::World;

#[test]
fn no_network_breaks_a_rule() {
    let number = |name: &str, default: u64| {
        std::env::var(name).map_or(default, |text| text.parse().expect("a number"))
    };
    let first = number("SEED", 1);
    let mut read = 0;
    for seed in first..first + number("SEEDS", 60) {
        let mut world = World::new(seed);
        for _ in 0..number("STEPS", 150) {
            world.step();
        }
        read += world.finish();
    }
    assert!(read > 0, "somebody has to read something");
    println!("{read} private texts were read");
}
