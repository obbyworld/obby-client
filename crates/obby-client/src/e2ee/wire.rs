//! The frames, as base64 JSON in a client tag.
//!
//! A handshake frame rides a bodiless `TAGMSG`. A message rides a `PRIVMSG`, so it has an id to
//! reply to, and its body is [`BODY_MARKER`] for clients that cannot read the tag.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::handshake::{Bundle, Response};
use super::ratchet::RatchetMessage;
use super::{base64_array, base64_decode, base64_encode};
use crate::json::{Json, Object};

/// The client tag that carries every frame.
pub(crate) const TAG: &str = "+obby.world/e2ee";

/// The whole body of a message that carries a frame.
pub(crate) const BODY_MARKER: &str = "?obe2ee:";

const VERSION: u32 = 1;

/// The longest tag value we send. A server that carries 2000 bytes leaves room for the tag's name
/// and for the reply and label tags beside it.
pub(super) const MAX_VALUE: usize = 1700;

/// How much of a longer value one fragment holds. It is wrapped in JSON and encoded once more.
pub(super) const MAX_SLICE: usize = MAX_VALUE * 3 / 4 - 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Frame {
    /// An offer to encrypt.
    Init(Bundle),
    /// The answer to an offer.
    Accept(Response),
    /// The refusal of an offer.
    Reject,
    /// The end of a session.
    Close,
    /// The offering side's proof that it can read us. It holds no text.
    Ack(RatchetMessage),
    /// Text.
    Text(RatchetMessage),
    /// Where an encrypted file is and how to open it.
    File(RatchetMessage),
}

/// One piece of a value too long for one tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Fragment {
    pub(super) id: String,
    pub(super) index: usize,
    pub(super) total: usize,
    pub(super) slice: String,
}

/// Which value this one is a fragment of, when it is one.
pub(crate) fn fragment_id(value: &str) -> Option<String> {
    match Value::parse(value) {
        Value::Fragment(fragment) => Some(fragment.id),
        _ => None,
    }
}

/// What a tag value turned out to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Value {
    Frame(Frame),
    Fragment(Fragment),
    /// A frame of a protocol version we do not speak.
    OtherVersion,
    Malformed,
}

impl Value {
    pub(super) fn parse(value: &str) -> Self {
        let Some(json) = decode_json(value) else {
            return Self::Malformed;
        };
        match json.field("v") {
            Some(version) if version.as_u32() == Some(VERSION) => {}
            Some(Json::Num(_)) => return Self::OtherVersion,
            _ => return Self::Malformed,
        }
        let parsed = match json.field("t").and_then(Json::as_str) {
            Some("frag") => fragment(&json).map(Self::Fragment),
            Some(kind) => frame(kind, &json).map(Self::Frame),
            None => None,
        };
        parsed.unwrap_or(Self::Malformed)
    }
}

fn frame(kind: &str, json: &Json) -> Option<Frame> {
    let ciphertext = || message(&decode_json(json.field("ct")?.as_str()?)?);
    match kind {
        "init" => bundle(&decode_json(json.field("bundle")?.as_str()?)?).map(Frame::Init),
        "accept" => response(&decode_json(json.field("response")?.as_str()?)?).map(Frame::Accept),
        "reject" => Some(Frame::Reject),
        "close" => Some(Frame::Close),
        "ack" => ciphertext().map(Frame::Ack),
        "msg" => ciphertext().map(Frame::Text),
        "media" => ciphertext().map(Frame::File),
        _ => None,
    }
}

fn fragment(json: &Json) -> Option<Fragment> {
    let number = |key| usize::try_from(json.field(key)?.as_u32()?).ok();
    let fragment = Fragment {
        id: json.field("id")?.as_str()?.to_string(),
        index: number("i")?,
        total: number("n")?,
        slice: json.field("ct")?.as_str()?.to_string(),
    };
    (fragment.index < fragment.total).then_some(fragment)
}

fn bundle(json: &Json) -> Option<Bundle> {
    Some(Bundle {
        ik: bytes(json, "ik")?,
        sik: bytes(json, "sik")?,
        spk: bytes(json, "spk")?,
        sig: bytes(json, "sig")?,
        opk: bytes(json, "opk")?,
    })
}

fn response(json: &Json) -> Option<Response> {
    Some(Response {
        ik: bytes(json, "ik")?,
        sik: bytes(json, "sik")?,
        ek: bytes(json, "ek")?,
        sig: bytes(json, "sig")?,
        boot: message(json.field("boot")?)?,
    })
}

fn message(json: &Json) -> Option<RatchetMessage> {
    Some(RatchetMessage {
        dh: bytes(json, "dh")?,
        pn: json.field("pn")?.as_u32()?,
        n: json.field("n")?.as_u32()?,
        ct: base64_decode(json.field("ct")?.as_str()?)?,
    })
}

fn bytes<const N: usize>(json: &Json, key: &str) -> Option<[u8; N]> {
    base64_array(json.field(key)?.as_str()?)
}

fn decode_json(encoded: &str) -> Option<Json> {
    Json::parse(&String::from_utf8(base64_decode(encoded)?).ok()?)
}

impl Frame {
    /// The tag value, in the key order the web client writes.
    pub(super) fn to_value(&self) -> String {
        let object = match self {
            Frame::Init(bundle) => envelope("init").text("bundle", &encode(bundle_json(bundle))),
            Frame::Accept(response) => {
                envelope("accept").text("response", &encode(response_json(response)))
            }
            Frame::Reject => envelope("reject"),
            Frame::Close => envelope("close"),
            Frame::Ack(message) => ciphertext("ack", message),
            Frame::Text(message) => ciphertext("msg", message),
            Frame::File(message) => ciphertext("media", message),
        };
        encode(object)
    }

    /// True for the frames that ride a `PRIVMSG`.
    pub(super) fn is_message(&self) -> bool {
        matches!(self, Frame::Text(_) | Frame::File(_))
    }
}

/// Cut a tag value into as many as it takes for each to fit.
pub(super) fn split(value: String, id: &str) -> Vec<String> {
    if value.len() <= MAX_VALUE {
        return alloc::vec![value];
    }
    let slices: Vec<&str> = value
        .as_bytes()
        .chunks(MAX_SLICE)
        .filter_map(|slice| core::str::from_utf8(slice).ok())
        .collect();
    let total = slices.len() as u64;
    (0_u64..)
        .zip(slices)
        .map(|(index, slice)| {
            encode(
                envelope("frag")
                    .text("id", id)
                    .number("i", index)
                    .number("n", total)
                    .text("ct", slice),
            )
        })
        .collect()
}

fn envelope(kind: &str) -> Object {
    Object::new().text("t", kind).number("v", VERSION)
}

fn ciphertext(kind: &str, message: &RatchetMessage) -> Object {
    envelope(kind).text("ct", &encode(message_json(message)))
}

fn bundle_json(bundle: &Bundle) -> Object {
    Object::new()
        .text("ik", &base64_encode(bundle.ik))
        .text("sik", &base64_encode(bundle.sik))
        .text("spk", &base64_encode(bundle.spk))
        .text("sig", &base64_encode(bundle.sig))
        .text("opk", &base64_encode(bundle.opk))
}

fn response_json(response: &Response) -> Object {
    Object::new()
        .text("ik", &base64_encode(response.ik))
        .text("sik", &base64_encode(response.sik))
        .text("ek", &base64_encode(response.ek))
        .text("sig", &base64_encode(response.sig))
        .object("boot", message_json(&response.boot))
}

fn message_json(message: &RatchetMessage) -> Object {
    Object::new()
        .text("dh", &base64_encode(message.dh))
        .number("pn", message.pn)
        .number("n", message.n)
        .text("ct", &base64_encode(&message.ct))
}

fn encode(object: Object) -> String {
    base64_encode(object.close())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(json: &str) -> Value {
        Value::parse(&base64_encode(json))
    }

    #[test]
    fn a_value_we_cannot_read_is_malformed_and_never_a_panic() {
        for json in [
            "",
            "[]",
            "null",
            "{}",
            r#"{"t":"msg"}"#,
            r#"{"t":"msg","v":1}"#,
            r#"{"t":"msg","v":1,"ct":7}"#,
            r#"{"t":"msg","v":1,"ct":"e30="}"#,
            r#"{"t":"init","v":1,"bundle":"!"}"#,
            r#"{"t":"nope","v":1}"#,
            r#"{"t":"close","v":"1"}"#,
            r#"{"t":"frag","v":1,"id":"a","i":2,"n":2,"ct":""}"#,
            r#"{"t":"frag","v":1,"id":"a","i":-1,"n":2,"ct":""}"#,
            r#"{"t":"frag","v":1,"id":"a","i":0,"n":0,"ct":""}"#,
        ] {
            assert_eq!(value(json), Value::Malformed, "{json}");
        }
        assert_eq!(Value::parse("%%%"), Value::Malformed);
        assert_eq!(Value::parse("/w=="), Value::Malformed);
    }

    #[test]
    fn a_frame_of_another_version_is_told_apart_from_garbage() {
        assert_eq!(value(r#"{"t":"init","v":2}"#), Value::OtherVersion);
        assert_eq!(value(r#"{"t":"new","v":0}"#), Value::OtherVersion);
    }

    #[test]
    fn a_value_that_lost_its_padding_still_reads() {
        let close = Frame::Close.to_value();
        assert!(close.ends_with('='));
        assert_eq!(
            Value::parse(close.trim_end_matches('=')),
            Value::Frame(Frame::Close)
        );
    }

    #[test]
    fn every_fragment_fits_the_tag() {
        let pieces = split("x".repeat(MAX_SLICE * 63), &"f".repeat(36));
        assert_eq!(pieces.len(), 63);
        assert!(pieces.iter().all(|piece| piece.len() <= MAX_VALUE));
        assert_eq!(split("x".repeat(MAX_VALUE), "f").len(), 1);
    }
}
