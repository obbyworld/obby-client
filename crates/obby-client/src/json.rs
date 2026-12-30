//! A minimal JSON value, just enough for the shapes the Obby extensions put on the wire.
//!
//! Voice signalling, encryption and the channel-bots announcements all carry JSON, and
//! this crate has no JSON library in its dependency graph to lean on: everything here has to build
//! for `wasm32-unknown-unknown` and for `no_std`. [`Json`] reads, and [`Object`] writes.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The parser calls itself for each level, so we have to bound what a stranger's tag can nest.
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// A number as it was written, so a fraction and one of any length stay whole.
    Num(String),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(text: &str) -> Option<Json> {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        parser.skip_ws();
        let value = parser.parse_value()?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            Some(value)
        } else {
            None
        }
    }

    pub(crate) fn field<'a>(&'a self, key: &str) -> Option<&'a Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(k, _)| k.as_str() == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// The whole part of a number.
    #[cfg(any(feature = "voice", feature = "e2ee"))]
    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) => n.split(['.', 'e', 'E']).next()?.parse().ok(),
            _ => None,
        }
    }

    #[cfg(any(feature = "voice", feature = "e2ee"))]
    pub(crate) fn as_u32(&self) -> Option<u32> {
        u32::try_from(self.as_u64()?).ok()
    }

    /// Text, a number or a yes or no, as text.
    #[cfg(feature = "obby")]
    pub(crate) fn as_text(&self) -> Option<String> {
        match self {
            Json::Str(text) | Json::Num(text) => Some(text.clone()),
            Json::Bool(is_set) => Some(is_set.to_string()),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }
}

#[cfg(any(feature = "obby", feature = "e2ee"))]
mod write {
    use alloc::string::{String, ToString};
    use core::fmt::Write as _;

    /// One JSON object being written, a field at a time.
    pub(crate) struct Object(String);

    impl Object {
        pub(crate) fn new() -> Self {
            Self("{".into())
        }

        fn key(&mut self, key: &str) {
            if self.0.len() > 1 {
                self.0.push(',');
            }
            write_json_string(key, &mut self.0);
            self.0.push(':');
        }

        pub(crate) fn text(mut self, key: &str, value: &str) -> Self {
            self.key(key);
            write_json_string(value, &mut self.0);
            self
        }

        #[cfg(any(feature = "voice", feature = "e2ee"))]
        pub(crate) fn number(self, key: &str, value: impl Into<u64>) -> Self {
            self.plain(key, &value.into())
        }

        /// A number or a yes or no.
        pub(crate) fn plain(mut self, key: &str, value: &impl ToString) -> Self {
            self.key(key);
            self.0.push_str(&value.to_string());
            self
        }

        pub(crate) fn object(mut self, key: &str, value: Object) -> Self {
            self.key(key);
            self.0.push_str(&value.close());
            self
        }

        pub(crate) fn close(mut self) -> String {
            self.0.push('}');
            self.0
        }
    }

    pub(crate) fn write_json_string(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (u32::from(c)) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", u32::from(c));
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
}

#[cfg(any(feature = "obby", feature = "e2ee"))]
pub(crate) use write::Object;
#[cfg(feature = "voice")]
pub(crate) use write::write_json_string;

pub(crate) fn field_string(value: &Json, key: &str) -> Option<String> {
    value.field(key)?.as_str().map(str::to_string)
}

/// A cursor over the bytes of a `&str`, parsing exactly the JSON grammar this crate needs.
///
/// Scanning byte-by-byte for the ASCII structural characters (`"`, `\`, braces, brackets, comma,
/// colon, digits, whitespace) is UTF-8-safe: every continuation and multi-byte leading byte in a
/// valid `&str` is outside the ASCII range those bytes occupy, so it can never be mistaken for
/// one, and any run of bytes between two such markers is copied through as a valid UTF-8 slice.
struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek();
        if byte.is_some() {
            self.pos += 1;
        }
        byte
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_string().map(Json::Str),
            b'{' => self.nested(Self::parse_object),
            b'[' => self.nested(Self::parse_array),
            b't' => self.parse_literal("true", Json::Bool(true)),
            b'f' => self.parse_literal("false", Json::Bool(false)),
            b'n' => self.parse_literal("null", Json::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Option<Json>) -> Option<Json> {
        if self.depth == MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let value = parse(self);
        self.depth -= 1;
        value
    }

    fn parse_literal(&mut self, text: &str, value: Json) -> Option<Json> {
        let end = self.pos + text.len();
        if self.bytes.get(self.pos..end)? == text.as_bytes() {
            self.pos = end;
            Some(value)
        } else {
            None
        }
    }

    fn parse_number(&mut self) -> Option<Json> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        self.skip_digits();
        if self.pos == digits {
            return None;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.skip_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.skip_digits();
        }
        let text = core::str::from_utf8(self.bytes.get(start..self.pos)?).ok()?;
        Some(Json::Num(text.to_string()))
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn parse_array(&mut self) -> Option<Json> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bump()? {
                b',' => self.skip_ws(),
                b']' => return Some(Json::Array(items)),
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self) -> Option<Json> {
        self.expect(b'{')?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.bump()? {
                b',' => {}
                b'}' => return Some(Json::Object(fields)),
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        let mut start = self.pos;
        loop {
            let byte = self.peek()?;
            match byte {
                b'"' => {
                    out.push_str(core::str::from_utf8(self.bytes.get(start..self.pos)?).ok()?);
                    self.pos += 1;
                    return Some(out);
                }
                b'\\' => {
                    out.push_str(core::str::from_utf8(self.bytes.get(start..self.pos)?).ok()?);
                    self.pos += 1;
                    self.parse_escape(&mut out)?;
                    start = self.pos;
                }
                _ => self.pos += 1,
            }
        }
    }

    fn parse_escape(&mut self, out: &mut String) -> Option<()> {
        match self.bump()? {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{8}'),
            b'f' => out.push('\u{c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => out.push(self.parse_unicode_escape()?),
            _ => return None,
        }
        Some(())
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        let unit = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&unit) {
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let low = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return None;
            }
            let scalar = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
            char::from_u32(scalar)
        } else {
            char::from_u32(unit)
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let text = core::str::from_utf8(slice).ok()?;
        let value = u32::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nesting_is_bounded() {
        let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        assert!(Json::parse(&nested(MAX_DEPTH)).is_some());
        assert_eq!(Json::parse(&nested(MAX_DEPTH + 1)), None);
        assert_eq!(Json::parse(&"[".repeat(1_000_000)), None);
        assert_eq!(Json::parse(&r#"{"a":"#.repeat(1_000_000)), None);
    }

    #[test]
    fn siblings_do_not_count_as_nesting() {
        let wide = alloc::format!("[{}[]]", "[],".repeat(MAX_DEPTH * 2));
        assert!(Json::parse(&wide).is_some());
    }
}
