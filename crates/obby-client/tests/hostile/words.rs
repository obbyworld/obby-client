//! What fills the gaps in the lines of a server and the commands of a host.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use obby_client::WANTED_CAPS;

pub(crate) struct Random {
    state: u64,
    words: BTreeMap<String, Vec<String>>,
}

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            words: serde_json::from_str(include_str!("words.json")).expect("lists of words"),
        }
    }

    pub(crate) fn below(&mut self, count: usize) -> usize {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        usize::try_from(self.state >> 40).expect("24 bits") % count.max(1)
    }

    pub(crate) fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    pub(crate) fn pick<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[self.below(words.len())]
    }

    /// Fill every `<gap>`, with what `known` says and else with some word of its kind.
    pub(crate) fn fill(
        &mut self,
        template: &str,
        known: &impl Fn(&str) -> Option<String>,
    ) -> String {
        let mut filled = String::new();
        let mut rest = template;
        while let Some((before, (gap, after))) = rest
            .split_once('<')
            .and_then(|(before, rest)| Some((before, rest.split_once('>')?)))
        {
            filled.push_str(before);
            filled.push_str(&known(gap).unwrap_or_else(|| self.word(gap)));
            rest = after;
        }
        filled + rest
    }

    fn word(&mut self, kind: &str) -> String {
        match kind {
            "u" if self.one_in(6) => self.listed("n"),
            "u" => self.listed("n") + "!u@h",
            "t" if self.one_in(20) => self.listed("t").repeat(200),
            "caps" => {
                let caps = (0..self.below(8)).map(|_| {
                    let sign = if self.one_in(5) { "-" } else { "" };
                    format!("{sign}{}", self.pick(WANTED_CAPS))
                });
                caps.collect::<Vec<_>>().join(" ")
            }
            "b64" => STANDARD.encode(self.listed("challenge")),
            "offer" => STANDARD.encode(self.listed("offer")),
            _ => self.listed(kind),
        }
    }

    fn listed(&mut self, kind: &str) -> String {
        let at = self.below(self.words[kind].len());
        self.words[kind][at].clone()
    }
}
