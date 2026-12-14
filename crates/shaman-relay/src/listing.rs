//! What a Relay answers a Server asking which other Logins stand under its
//! Account (ADR-0064): every one of them, whether or not its Server Serves,
//! within what one message of the protocol holds.
//!
//! It holds at most [`MAX_MESSAGE_LEN`] bytes however high an operator raises
//! the cap on Logins, and a hostname is at most
//! [`MAX_LISTED_HOSTNAME_CHARS`] characters, whatever was kept of it as its
//! Server logged in. Those are measured as they are encoded rather than
//! counted, since what a character comes to on the wire depends on the
//! character. Where not all of them fit, those that wait to be reached are
//! kept first, being the ones that can be reached now, each kind the latest
//! formed first, so a Relay asked twice of unchanged Logins cuts one answer
//! short in one place.

use shaman_relay_protocol::{
    MAX_LISTED_HOSTNAME_CHARS, MAX_MESSAGE_LEN,
    v2::{self, Fingerprint},
};

/// How many Logins one asking reads from the Relay's records, well past what
/// one message holds so those that wait are not lost among those that do not,
/// and bound so a cap raised without end costs each asking no more than this.
pub(crate) const LOGINS_READ_AT_ONCE: usize = 4096;

/// `hostname` within `at_most` characters, without its control characters and
/// outer whitespace. That is all the Relay does to what a Server reported: it
/// shows no reader anything, and a Server holds what it is told to what can be
/// shown as it takes it in.
pub(crate) fn without_controls(hostname: &str, at_most: usize) -> String {
    hostname
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(at_most)
        .collect()
}

/// The `unstable-2` answer listing `logins`, by each Login's full 32-byte
/// fingerprint pin and the hostname it reported, each said to wait as `waits`
/// has it: cut short where they do not all fit within [`MAX_MESSAGE_LEN`], or
/// where `more` says they were cut short already. Supplies no trusted details.
pub(crate) fn answer_v2(
    logins: Vec<(Fingerprint, String)>,
    more: bool,
    waits: impl Fn(&Fingerprint) -> bool,
) -> v2::RelayMessage {
    let mut logins: Vec<v2::ListedLogin> = logins
        .into_iter()
        .map(|(fingerprint, hostname)| v2::ListedLogin {
            waiting: waits(&fingerprint),
            fingerprint,
            hostname: without_controls(&hostname, MAX_LISTED_HOSTNAME_CHARS),
        })
        .collect();
    logins.sort_by_key(|login| !login.waiting);
    let whole = !more && fitting_v2(&logins, false) == logins.len();
    if !whole {
        let mut kept = fitting_v2(&logins, true);
        if !more && kept == logins.len() {
            kept -= 1;
        }
        logins.truncate(kept);
    }
    v2::RelayMessage::Logins {
        logins,
        cut_short: !whole,
    }
}

fn fitting_v2(logins: &[v2::ListedLogin], cut_short: bool) -> usize {
    let mut length = encoded_length(&v2::RelayMessage::Logins {
        logins: Vec::new(),
        cut_short,
    });
    logins
        .iter()
        .enumerate()
        .take_while(|(index, login)| {
            let comma = usize::from(*index > 0);
            length += encoded_length(*login) + comma;
            length <= MAX_MESSAGE_LEN
        })
        .count()
}

fn encoded_length(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value)
        .expect("a Relay message always encodes")
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostname_is_listed_without_controls_within_its_bound() {
        let reply = answer_v2(
            vec![(
                Fingerprint::from_bytes([1u8; 32]),
                format!("  \u{1b}[31m{}\u{7}  ", "x".repeat(300)),
            )],
            false,
            |_| false,
        );
        let v2::RelayMessage::Logins { logins, .. } = reply else {
            panic!("expected Logins");
        };
        assert_eq!(
            logins[0].hostname.chars().count(),
            MAX_LISTED_HOSTNAME_CHARS,
            "{:?}",
            logins[0].hostname
        );
        assert!(!logins[0].hostname.contains(char::is_control));
    }

    #[test]
    fn v2_default_cap_of_64_logins_fits_whole_even_with_worst_case_hostnames() {
        for character in ['a', '"', '\\', 'é', '語', '🦀', '\u{202e}'] {
            let logins: Vec<(Fingerprint, String)> = (0..crate::LOGINS_PER_ACCOUNT.get())
                .map(|number| {
                    let mut bytes = [0u8; 32];
                    bytes[..4].copy_from_slice(&number.to_be_bytes());
                    (
                        Fingerprint::from_bytes(bytes),
                        character.to_string().repeat(255),
                    )
                })
                .collect();
            let reply = answer_v2(logins, false, |_| true);
            let wire = serde_json::to_vec(&reply).unwrap();
            assert!(
                wire.len() <= MAX_MESSAGE_LEN,
                "{character:?}: {} bytes",
                wire.len()
            );
            let v2::RelayMessage::Logins { logins, cut_short } = reply else {
                panic!("expected Logins");
            };
            assert!(!cut_short, "{character:?}");
            assert_eq!(logins.len(), crate::LOGINS_PER_ACCOUNT.get() as usize);
        }
    }

    #[test]
    fn v2_listing_cuts_short_within_64_kib_and_keeps_waiting_first() {
        let logins: Vec<(Fingerprint, String)> = (0..1000u32)
            .map(|number| {
                let mut bytes = [0u8; 32];
                bytes[..4].copy_from_slice(&number.to_be_bytes());
                (Fingerprint::from_bytes(bytes), format!("box-{number}"))
            })
            .collect();
        let reply = answer_v2(logins, false, |fp| fp.as_bytes()[3] % 2 == 1);
        let wire = serde_json::to_vec(&reply).unwrap();
        assert!(wire.len() <= MAX_MESSAGE_LEN);
        let v2::RelayMessage::Logins { logins, cut_short } = reply else {
            panic!("expected Logins");
        };
        assert!(cut_short);
        assert!(!logins.is_empty());
        let waiting = logins.iter().take_while(|l| l.waiting).count();
        assert!(logins[waiting..].iter().all(|l| !l.waiting));
    }
}
