//! Replays what the web client's own code produced, byte for byte, with the random bytes it drew.
//!
//! Opening its messages proves we read it. Producing the very same frames proves it reads us.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::Value as Vector;

use super::file::{decrypt_file, descriptor, parse_descriptor, seal};
use super::handshake::{Offer, answer};
use super::keys::Identity;
use super::ratchet::Ratchet;
use super::wire::{Frame, Value, split};
use super::{RandomSource, base64_decode};

struct Recorded(VecDeque<Vec<u8>>);

impl Recorded {
    fn of(vector: &Vector) -> Self {
        let draws = vector["random"].as_array().expect("lists its draws");
        Self(draws.iter().map(bytes).collect())
    }
}

impl RandomSource for Recorded {
    fn fill_bytes(&mut self, out: &mut [u8]) {
        out.copy_from_slice(
            &self
                .0
                .pop_front()
                .expect("drew no more than the web client"),
        );
    }
}

fn vectors() -> Vector {
    serde_json::from_str(include_str!("../../tests/vectors/e2ee.json")).expect("is JSON")
}

fn text(vector: &Vector) -> &str {
    vector.as_str().expect("is text")
}

fn bytes(vector: &Vector) -> Vec<u8> {
    base64_decode(text(vector)).expect("is base64")
}

fn frame(vector: &Vector) -> Frame {
    match Value::parse(text(vector)) {
        Value::Frame(frame) => frame,
        other => panic!("expected a frame, got {other:?}"),
    }
}

/// Run the recorded handshake as both sides, checking every frame on the way.
fn handshake(vectors: &Vector) -> (Ratchet, Ratchet) {
    let identity = |who: &str| Identity::generate(&mut Recorded::of(&vectors["identities"][who]));
    let (alice, bob) = (identity("alice"), identity("bob"));

    let (offer, bundle) = Offer::create(&alice, &mut Recorded::of(&vectors["offer"]));
    let init = Frame::Init(bundle.clone());
    assert_eq!(init.to_value(), text(&vectors["offer"]["value"]));
    assert_eq!(frame(&vectors["offer"]["value"]), init);

    let (response, bob_side) =
        answer(&bob, &bundle, &mut Recorded::of(&vectors["accept"])).expect("a signed offer");
    let accept = Frame::Accept(response.clone());
    assert_eq!(accept.to_value(), text(&vectors["accept"]["value"]));
    assert_eq!(frame(&vectors["accept"]["value"]), accept);

    let alice_side = offer
        .complete(&alice, &response, &mut Recorded::of(&vectors["complete"]))
        .expect("a signed answer");
    (alice_side, bob_side)
}

#[test]
fn the_handshake_produces_the_web_clients_own_frames() {
    handshake(&vectors());
}

#[test]
fn the_safety_number_is_the_one_the_web_client_shows() {
    let vectors = vectors();
    for who in ["alice", "bob"] {
        let vector = &vectors["identities"][who];
        let identity = Identity::generate(&mut Recorded::of(vector));
        assert_eq!(
            identity.fingerprint().safety_number(),
            text(&vector["safety_number"])
        );
    }
}

#[test]
fn a_whole_conversation_matches_in_both_directions() {
    let vectors = vectors();
    let (mut alice, mut bob) = handshake(&vectors);
    let mut sent: Vec<(Frame, String)> = Vec::new();
    for step in vectors["steps"].as_array().expect("lists its steps") {
        let side = match text(&step["by"]) {
            "alice" => &mut alice,
            _ => &mut bob,
        };
        if let Some(plaintext) = step["send"].as_str() {
            let message = side.encrypt(plaintext.as_bytes()).expect("has a session");
            let recorded = frame(&step["value"]);
            let ours = match recorded {
                Frame::Ack(_) => Frame::Ack(message),
                Frame::File(_) => Frame::File(message),
                _ => Frame::Text(message),
            };
            assert_eq!(ours.to_value(), text(&step["value"]));
            sent.push((recorded, plaintext.to_string()));
        } else {
            let index = step["receive"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok());
            let (frame, plaintext) = &sent[index.expect("names a send")];
            let (Frame::Ack(message) | Frame::Text(message) | Frame::File(message)) = frame else {
                panic!("a step sends a message");
            };
            let opened = side.decrypt(message, &mut Recorded::of(step));
            assert_eq!(opened, Ok(plaintext.as_bytes().to_vec()));
        }
    }
}

#[test]
fn a_long_value_is_cut_where_the_web_client_cuts_it() {
    let vector = &vectors()["fragments"];
    let pieces = split(text(&vector["value"]).to_string(), text(&vector["id"]));
    let recorded: Vec<&str> = vector["values"]
        .as_array()
        .expect("lists its pieces")
        .iter()
        .map(text)
        .collect();
    assert_eq!(pieces, recorded);
}

#[test]
fn a_file_is_sealed_and_described_as_the_web_client_does() {
    let vector = &vectors()["file"];
    let plaintext = bytes(&vector["plaintext"]);
    let sealed = seal(&plaintext, &mut Recorded::of(vector)).expect("small enough");
    assert_eq!(sealed.upload, bytes(&vector["upload"]));

    let (file, caption) = parse_descriptor(text(&vector["descriptor"])).expect("reads");
    assert_eq!((&file.key, &file.nonce), (&sealed.key, &sealed.nonce));
    assert_eq!(caption, "look");
    assert_eq!(
        descriptor(&file, Some(&caption)),
        text(&vector["descriptor"])
    );
    assert_eq!(
        decrypt_file(&bytes(&vector["upload"]), file.key.expose(), &file.nonce),
        Ok(plaintext)
    );
}

#[test]
fn the_frames_without_a_payload_match() {
    let controls = &vectors()["controls"];
    assert_eq!(Frame::Reject.to_value(), text(&controls["reject"]));
    assert_eq!(Frame::Close.to_value(), text(&controls["close"]));
}
