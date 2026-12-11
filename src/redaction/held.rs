//! The secrets this Server holds, looked for by their very value in whatever
//! it repeats of somebody else's: a token a host echoes is known for one
//! however it is spelled, where [`super`] knows only those that look like one.
//!
//! What is cleaned is cleaned in many places, a quotation as it is written out
//! among them, and none of them knows whose words it has or what they were
//! asked with. So every [`Secret`] is known to all of them for as long as
//! anything holds it, and no longer: the last to let go of it wipes it, with
//! all that was made of it to look for it by.

use std::{
    borrow::Cow,
    fmt,
    ops::{Deref, Range},
    sync::{Arc, PoisonError, RwLock, Weak},
};

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use zeroize::Zeroizing;

/// The shortest secret that is looked for: a shorter one would be found all
/// over ordinary words.
pub(super) const SHORTEST: usize = 8;
/// The shortest that is looked for with blanks within it, or spelled another
/// way: what a shorter one comes to could stand in ordinary words.
const SHORTEST_RESPELLED: usize = 16;

/// The shortest that is found run into letters or digits around it: a shorter
/// one might be some of a longer word.
const SHORTEST_WITHIN: usize = 20;

/// Every secret held, whoever holds it.
static HELD: RwLock<Vec<Weak<Needles>>> = RwLock::new(Vec::new());

/// A secret this Server holds: looked for in all it repeats until the last of
/// its clones is dropped, and then wiped. Its `Debug` says nothing of it.
#[derive(Clone)]
pub(crate) struct Secret(Arc<Needles>);

/// What a secret is looked for by.
struct Needles {
    value: Zeroizing<String>,
    /// It, with no blank in it.
    whole: Zeroizing<String>,
    /// It in base64, by how many bytes past a group of three it begins: what
    /// is spelled alike whatever stands before and after it, such as the user
    /// it is the password of.
    encoded: Vec<Zeroizing<String>>,
}

impl Needles {
    fn of(value: Zeroizing<String>) -> Self {
        let whole = Zeroizing::new(value.split_whitespace().collect::<String>());
        let respelled = whole.len() >= SHORTEST_RESPELLED;
        let encoded = (0..3)
            .filter(|_| respelled)
            .map(|at| {
                let groups = (value.len() - at) / 3 * 3;
                let groups = &value.as_bytes()[at..at + groups];
                Zeroizing::new(STANDARD_NO_PAD.encode(groups))
            })
            .collect();
        Self {
            value,
            whole,
            encoded,
        }
    }
}

impl Secret {
    pub(crate) fn new(value: impl Into<Zeroizing<String>>) -> Self {
        let value = value.into();
        let mut held = HELD.write().unwrap_or_else(PoisonError::into_inner);
        let mut same = None;
        held.retain(|needles| {
            let needles = needles.upgrade();
            if same.is_none() {
                same = needles.clone().filter(|held| held.value == value);
            }
            needles.is_some()
        });
        Self(same.unwrap_or_else(|| {
            let needles = Arc::new(Needles::of(value));
            held.push(Arc::downgrade(&needles));
            needles
        }))
    }
}

impl Deref for Secret {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0.value
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        // One value is ever held once.
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(…)")
    }
}

/// `text` with `mark` where any secret held stands in it: as it is, percent
/// encoded, in base64 of either alphabet, alone or after a user's name, and
/// with blanks and line breaks within any of those.
pub(super) fn masked<'a>(text: &'a str, mark: &str) -> Cow<'a, str> {
    if text.len() < SHORTEST {
        return text.into();
    }
    let held = HELD
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|needles| needles.value.len() >= SHORTEST)
        .collect::<Vec<_>>();
    if held.is_empty() {
        return text.into();
    }
    let mut found = Vec::<Range<usize>>::new();
    for needles in &held {
        let value = needles.value.as_str();
        found.extend(
            text.match_indices(value)
                .map(|(at, value)| at..at + value.len())
                .filter(|range| value.len() >= SHORTEST_WITHIN || stands_alone(text, range)),
        );
    }
    if held.iter().any(|needles| !needles.encoded.is_empty()) {
        for decoding in [false, true] {
            if !decoding || text.contains('%') {
                respelled(text, decoding, &held, &mut found);
            }
        }
    }
    if found.is_empty() {
        return text.into();
    }
    found.sort_by_key(|range| range.start);
    let mut masked = String::with_capacity(text.len());
    let mut at = 0;
    for range in found {
        if range.start >= at {
            masked.push_str(&text[at..range.start]);
            masked.push_str(mark);
        }
        at = at.max(range.end);
    }
    masked.push_str(&text[at..]);
    masked.into()
}

/// Whether nothing of a word runs into `range` of `text`, what a percent sign
/// encodes before it aside.
fn stands_alone(text: &str, range: &Range<usize>) -> bool {
    let (before, after) = (&text[..range.start], &text[range.end..]);
    let encoded = before
        .len()
        .checked_sub(3)
        .and_then(|at| before.get(at..))
        .and_then(|end| end.strip_prefix('%'))
        .is_some_and(|digits| encoded_byte(digits).is_some());
    let word = |character: char| character.is_alphanumeric();
    (encoded || !before.ends_with(word)) && !after.starts_with(word)
}

/// Adds to `found` where in `text` any of `held` stands with blanks within it
/// or in base64: in what `text` encodes by percent signs, where `decoding`.
fn respelled(text: &str, decoding: bool, held: &[Arc<Needles>], found: &mut Vec<Range<usize>>) {
    let whole = characters(text, decoding)
        .map(|(character, _)| character)
        .collect::<String>();
    // Both alphabets of base64 as the one.
    let encoded = whole.replace('-', "+").replace('_', "/");
    // Where each character of `whole` begins there, and what it is of `text`:
    // made out only once something is found.
    let mut places = Vec::<(usize, Range<usize>)>::new();
    let mut place = |range: Range<usize>| {
        if places.is_empty() {
            let mut at = 0;
            places.extend(characters(text, decoding).map(|(character, range)| {
                let begins = at;
                at += character.len_utf8();
                (begins, range)
            }));
        }
        let first = places.partition_point(|(begins, _)| *begins < range.start);
        let past = places.partition_point(|(begins, _)| *begins < range.end);
        places[first].1.start..places[past - 1].1.end
    };
    for needles in held.iter().filter(|needles| !needles.encoded.is_empty()) {
        for (at, value) in whole.match_indices(needles.whole.as_str()) {
            found.push(place(at..at + value.len()));
        }
        for needle in &needles.encoded {
            for (at, value) in encoded.match_indices(needle.as_str()) {
                let mut range = place(at..at + value.len());
                // The rest of what it is encoded in holds its ends.
                let of_base64 = |byte: &u8| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'-' | b'_' | b'=')
                };
                let bytes = text.as_bytes();
                let before = bytes[..range.start]
                    .iter()
                    .rev()
                    .take_while(|byte| of_base64(byte));
                range.start -= before.count();
                let after = bytes[range.end..].iter().take_while(|byte| of_base64(byte));
                range.end += after.count();
                found.push(range);
            }
        }
    }
}

/// Each character of `text` but its blanks, and where it stands: what each
/// percent sign and the two digits after it encode as one, where `decoding`.
fn characters(text: &str, decoding: bool) -> impl Iterator<Item = (char, Range<usize>)> {
    let mut rest = text.char_indices();
    std::iter::from_fn(move || {
        loop {
            let (at, mut character) = rest.next()?;
            let mut end = at + character.len_utf8();
            if decoding
                && character == '%'
                && let Some(byte) = encoded_byte(&text[end..])
            {
                character = char::from(byte);
                end += 2;
                rest.next();
                rest.next();
            }
            if !character.is_whitespace() {
                return Some((character, at..end));
            }
        }
    })
}

/// The byte `text`, which follows a percent sign, says in its first two
/// digits.
pub(super) fn encoded_byte(text: &str) -> Option<u8> {
    let digits = text.get(..2)?;
    let hexadecimal = digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    hexadecimal.then(|| u8::from_str_radix(digits, 16).ok())?
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE};

    use super::*;

    /// As an Enterprise Server's are, and GitHub's once were: nothing about it
    /// says what it is.
    const TOKEN: &str = "0f9a3c7e51b8d2460f9a3c7e51b8d246deadbeef";

    fn masks(text: &str) -> String {
        masked(text, "***").into_owned()
    }

    #[test]
    fn a_secret_held_is_found_however_it_is_spelled() {
        let _held = Secret::new(TOKEN.to_owned());
        let (start, end) = TOKEN.split_at(17);
        let everything_encoded = TOKEN.bytes().map(|byte| format!("%{byte:02X}"));
        for (said, left) in [
            (format!("Bad token {TOKEN}."), "Bad token ***."),
            (
                format!("x-access-token%3A{TOKEN}%40"),
                "x-access-token%3A***%40",
            ),
            (everything_encoded.collect(), "***"),
            (format!("id_{TOKEN}_x"), "id_***_x"),
            (format!("in {start} \n\t{end} two"), "in *** two"),
            (format!("{start}%0A{end}"), "***"),
            (format!("{TOKEN} and {TOKEN}"), "*** and ***"),
        ] {
            assert_eq!(masks(&said), left, "{said}");
        }
        for user in ["", "x-access-token:", "me:", "ab:", "octocat:"] {
            for engine in [&STANDARD, &URL_SAFE] {
                let encoded = engine.encode(format!("{user}{TOKEN}"));
                assert_eq!(masks(&format!("Basic {encoded}, no")), "Basic ***, no");
                let (start, end) = encoded.split_at(30);
                let broken = masks(&format!("<{start}\n{end}>"));
                assert!(!broken.contains(&encoded[30..40]), "{broken}");
                assert!(!broken.contains(&encoded[20..30]), "{broken}");
            }
        }
        assert_eq!(masks(&TOKEN[..20]), &TOKEN[..20], "half of one is none");
    }

    #[test]
    fn one_is_looked_for_until_the_last_to_hold_it_lets_go() {
        let value = "let-go-of-me-0123456789";
        let first = Secret::new(value.to_owned());
        let second = Secret::new(value.to_owned());
        assert!(Arc::ptr_eq(&first.0, &second.0));
        drop(first);
        assert_eq!(masks(value), "***");
        assert!(!format!("{second:?}").contains("let-go"));
        drop(second);
        assert_eq!(masks(value), value);
    }

    #[test]
    fn a_short_one_is_found_as_it_is_and_never_made_out_of_words() {
        let _held = [
            Secret::new("data base".to_owned()),
            Secret::new("ab".to_owned()),
        ];
        assert_eq!(masks("the data base is able"), "the *** is able");
        assert_eq!(masks("the database, at a base"), "the database, at a base");
        let _held = Secret::new("hunter2hunter2".to_owned());
        assert_eq!(masks("as hunter2hunter2s do"), "as hunter2hunter2s do");
        assert_eq!(
            masks("me%3Ahunter2hunter2%40x, x_hunter2hunter2."),
            "me%3A***%40x, x_***."
        );
    }

    #[test]
    fn what_it_stands_among_is_left_as_it_was() {
        let _held = Secret::new(TOKEN.to_owned());
        assert_eq!(
            masks(&format!("日本 100% of 5%日 👩‍💻 {TOKEN} café")),
            "日本 100% of 5%日 👩‍💻 *** café"
        );
    }
}
