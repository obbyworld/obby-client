//! What the reader wants to hear of, and whom they ignore.

use alloc::string::String;
use alloc::vec::Vec;

use obby_proto::{Casemapping, strip_formatting};

use crate::model::ChatMessage;

/// The words of the reader, and the masks of those they ignore.
#[derive(Debug, Clone, Default)]
pub(crate) struct Attention {
    pub(crate) highlights: Vec<String>,
    pub(crate) ignored: Vec<String>,
}

impl Attention {
    pub(crate) fn is_highlight(&self, casemapping: Casemapping, text: &str) -> bool {
        let mut words = self.highlights.iter();
        words.any(|word| mentions(text, word, casemapping))
    }

    /// Whom the reader ignores, by the way this server folds names.
    pub(crate) fn ignored(&self, casemapping: Casemapping) -> Masks {
        Masks::new(self.ignored.iter().map(String::as_str), casemapping)
    }
}

/// True for a character of a nick: letters and digits, plus the punctuation RFC 1459 allows.
fn is_nick_char(c: char) -> bool {
    c.is_alphanumeric() || "[]\\`_^{|}-".contains(c)
}

/// True for a character of a script that writes its words without spaces: Thai and Lao, Burmese,
/// Khmer, the scripts of Japanese, and Chinese.
fn is_unspaced(c: char) -> bool {
    matches!(c,
        '\u{e00}'..='\u{eff}'
        | '\u{1000}'..='\u{109f}'
        | '\u{1780}'..='\u{17ff}'
        | '\u{3005}'..='\u{3007}'
        | '\u{3040}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}')
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7a3}')
}

/// True when a word that ends in the first character goes on with the second.
fn goes_on(end: char, next: char) -> bool {
    // Korean puts a space between words, and its particles right behind any of them
    is_nick_char(next) && !is_unspaced(end) && !is_unspaced(next) && !is_hangul(next)
}

/// True when a word that starts with the second character belongs to the first one.
fn comes_from(previous: char, start: char) -> bool {
    let is_foreign = is_hangul(previous) && !is_hangul(start);
    is_nick_char(previous) && !is_unspaced(start) && !is_unspaced(previous) && !is_foreign
}

/// True when this text has the word standing alone, whatever the case.
///
/// The server's fold comes first. One that folds the bracket alphabet treats `[nick]` and `{NICK}`
/// as one person, and a lowercase alone misses that. A word in a script without spaces stands alone
/// anywhere, and the bars of a `||spoiler||` end a word.
pub(crate) fn mentions(text: &str, word: &str, casemapping: Casemapping) -> bool {
    let fold = |text: &str| -> String {
        let folded = text.chars().map(|c| casemapping.fold_char(c));
        folded.flat_map(char::to_lowercase).collect()
    };
    let word = fold(word.trim());
    let (Some(start), Some(end)) = (word.chars().next(), word.chars().next_back()) else {
        return false;
    };
    // the digits of a colour stand right in front of what it colours
    let text = fold(&strip_formatting(text));
    let bars = fold("||");
    text.char_indices().any(|(at, _)| {
        let (before, found) = text.split_at(at);
        let Some(after) = found.strip_prefix(&word) else {
            return false;
        };
        let previous = before.chars().next_back();
        let next = after.chars().next();
        let is_free = before.ends_with(&bars) || !previous.is_some_and(|c| comes_from(c, start));
        is_free && (after.starts_with(&bars) || !next.is_some_and(|c| goes_on(end, c)))
    })
}

/// True when a mask such as `*!*@spam.example` is about this person. A nick alone is everybody who
/// uses it.
///
/// A username or a host we do not know matches only a mask that takes any.
pub(crate) fn matches_mask(
    mask: &str,
    nick: &str,
    username: Option<&str>,
    host: Option<&str>,
    casemapping: Casemapping,
) -> bool {
    Masks::new([mask], casemapping).matches(nick, username, host)
}

/// Masks of people, folded once however many people we hold against them.
pub(crate) struct Masks {
    casemapping: Casemapping,
    /// The nick, the username and the host of each.
    masks: Vec<[String; 3]>,
}

impl Masks {
    fn new<'a>(masks: impl IntoIterator<Item = &'a str>, casemapping: Casemapping) -> Self {
        let parts = |mask: &'a str| {
            let mask = mask.trim();
            let (nick, address) = match mask.split_once('!') {
                Some(parts) => parts,
                None if mask.contains('@') => ("*", mask),
                None => (mask, "*"),
            };
            let (user, host) = address.split_once('@').unwrap_or((address, "*"));
            [nick, user, host].map(|part| casemapping.fold(part).into_string())
        };
        Self {
            casemapping,
            masks: masks.into_iter().map(parts).collect(),
        }
    }

    pub(crate) fn matches(&self, nick: &str, username: Option<&str>, host: Option<&str>) -> bool {
        if self.masks.is_empty() {
            return false;
        }
        let person = [Some(nick), username, host]
            .map(|part| part.map(|part| self.casemapping.fold(part).into_string()));
        let is_it = |(mask, part): (&String, &Option<String>)| match part {
            Some(part) => matches_glob(mask, part),
            None => !mask.is_empty() && mask.chars().all(|c| c == '*'),
        };
        let mut masks = self.masks.iter();
        masks.any(|mask| mask.iter().zip(&person).all(is_it))
    }

    /// Say on a message whether the reader ignores who wrote it. Nobody ignores themselves.
    pub(crate) fn mark(&self, message: &mut ChatMessage) {
        let (username, host) = (message.username.as_deref(), message.host.as_deref());
        message.ignored = !message.own && self.matches(&message.sender, username, host);
    }
}

/// `*` is any text, and `?` any one character.
fn matches_glob(mask: &str, text: &str) -> bool {
    let (mut mask, mut text) = (mask.chars(), text.chars());
    // what follows the last star, and the text it has to match next
    let mut star = None;
    loop {
        let wanted = mask.next();
        if wanted == Some('*') {
            star = Some((mask.clone(), text.clone()));
            continue;
        }
        let found = text.next();
        if wanted.is_none() && found.is_none() {
            return true;
        }
        if wanted.is_some() && found.is_some() && (wanted == Some('?') || wanted == found) {
            continue;
        }
        // the star takes one more character
        let Some((after, rest)) = &mut star else {
            return false;
        };
        if rest.next().is_none() {
            return false;
        }
        (mask, text) = (after.clone(), rest.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: Casemapping = Casemapping::Rfc1459;

    #[test]
    fn a_mention_needs_a_whole_word_not_a_part_of_one() {
        for text in [
            "hey me, look",
            "me: look",
            "me",
            "ME!",
            "\u{3}04me\u{3}",
            "spameda me",
        ] {
            assert!(mentions(text, "me", MAP), "{text}");
        }
        for text in ["spameda", "me-too", "me2", ""] {
            assert!(!mentions(text, "me", MAP), "{text}");
        }
        assert!(!mentions("anything", "", MAP));
        assert!(!mentions("two  spaces", "  ", MAP));
        assert!(mentions("I like C++, too", " c++ ", MAP));
        assert!(mentions("the red panda sleeps", "Red Panda", MAP));
        assert!(mentions("ein ÄPFEL-Baum? äpfel!", "Äpfel", MAP));
        assert!(mentions("xa a a", "a a", MAP), "one that overlaps");
    }

    #[test]
    fn a_word_ends_the_way_its_script_ends_words() {
        for (text, word) in [
            ("привет всем", "Привет"),
            ("ÜBER alles", "über"),
            ("Cake?", "cake"),
            ("私の猫です", "猫"),
            ("我喜欢咖啡", "咖啡"),
            ("ฉันชอบกาแฟมาก", "กาแฟ"),
            ("커피를 마셔요", "커피"),
            ("rustが好き", "rust"),
            ("bob님 안녕", "bob"),
            ("||bob|| did it", "bob"),
            ("so ||it was bob||", "bob"),
            ("\u{2}bo\u{2}b", "bob"),
            ("\u{3}01,01bob\u{3}", "bob"),
        ] {
            assert!(mentions(text, word, MAP), "{text} {word}");
        }
        for (text, word) in [
            ("start", "art"),
            ("приветствие", "привет"),
            ("냉커피 주세요", "커피"),
            ("x커피", "커피"),
            ("bob| left", "bob"),
        ] {
            assert!(!mentions(text, word, MAP), "{text} {word}");
        }
    }

    #[test]
    fn a_mention_folds_the_way_the_server_does() {
        assert!(mentions("hey {NICK} there", "[nick]", MAP));
        let text = "hey {NICK} there";
        assert!(!mentions(text, "[nick]", Casemapping::Ascii));
        assert!(mentions(text, "{nick}", Casemapping::Ascii));
    }

    #[test]
    fn a_mask_has_to_match_the_whole_address() {
        let hits = |mask: &str, nick: &str| {
            matches_mask(mask, nick, Some("~u"), Some("home.example"), MAP)
        };
        for (mask, nick) in [
            ("eve", "Eve"),
            (" eve ", "eve"),
            ("eve!*@*", "eve"),
            ("troll*!*@*", "troll42"),
            ("ev?", "eva"),
            ("*!~u@*", "bob"),
            ("*!*@home.example", "bob"),
            ("*!*@*.example", "bob"),
            ("~u@HOME.example", "bob"),
            ("*!?u@h*e.*e", "bob"),
            ("bob[away]", "BOB{away}"),
            ("a\\*", "a|b"),
        ] {
            assert!(hits(mask, nick), "{mask} {nick}");
        }
        for (mask, nick) in [
            ("eve", "evelyn"),
            ("eve", "steve"),
            ("ev?", "ev"),
            ("eve!u@*", "eve"),
            ("*!*@home", "bob"),
            ("*!*@homeXexample", "bob"),
            ("", "bob"),
            ("!", "bob"),
        ] {
            assert!(!hits(mask, nick), "{mask} {nick}");
        }
    }

    #[test]
    fn a_word_as_long_as_the_text_takes_no_longer_to_find_than_any_other() {
        let text = "a".repeat(64_000);
        assert!(!mentions(&text, &"a".repeat(4_000), MAP));
        assert!(mentions(&text, &text, MAP));
    }

    #[test]
    fn a_mask_full_of_stars_takes_no_longer_than_its_length_says() {
        let nick = "a".repeat(20_000);
        let mask = alloc::format!("{}b", "*a".repeat(200));
        assert!(!matches_mask(&mask, &nick, None, None, MAP));
    }

    #[test]
    fn an_address_we_do_not_know_matches_only_a_mask_that_takes_any() {
        let hits = |mask: &str| matches_mask(mask, "bob", None, None, MAP);
        assert!(hits("bob") && hits("bob!*@*") && hits("*!**@*"));
        for mask in [
            "bob!u@*",
            "bob!*@home",
            "*!*@*.example",
            "bob!?*@*",
            "bob!@",
        ] {
            assert!(!hits(mask), "{mask}");
        }
    }
}
