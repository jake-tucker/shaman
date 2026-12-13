//! What is made of a Relay's list of the machines logged in there before a
//! Client hears of it (ADR-0064).
//!
//! The Relay may lie, and a Login's hostname is whatever its Server reported,
//! so this is where what a Relay lists is held to what can be passed on, each
//! hostname having been held to what a reader can be shown as it was taken in
//! (`crate::pairing::relay`'s intake): an entry whose key no Server could hold, this Server's
//! own, or a second of one key goes; a hostname with nothing left of it goes by
//! the key's fingerprint; and a key is matched against the Pairings this Server holds to name a Remote, which
//! opens nothing, so the most a lying Relay can do is mislabel a row.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use shaman_relay_protocol::{
    self as relay_protocol, ListedLogin,
    v2::{Fingerprint, ListedLogin as ListedLoginV2},
};

use crate::{
    protocol::{RelayMachine, RelayMachinesAnswer, Remote, RemoteStatus},
    shown_text::short_fingerprint,
};

/// A Relay out of reach, for `reason`.
pub(super) fn unreachable(reason: &str) -> RelayMachinesAnswer {
    RelayMachinesAnswer::Unreachable {
        message: reason.to_owned(),
    }
}

/// What can be passed on of `logins`, as a Relay listed them to the Server
/// whose identity key is `own_key` and which is paired with `remotes`, in the
/// order listed.
pub(super) fn listed(
    logins: Vec<ListedLogin>,
    own_key: &[u8],
    remotes: &[Remote],
) -> Vec<RelayMachine> {
    let mut seen = std::collections::HashSet::new();
    logins
        .into_iter()
        .filter(|login| {
            let key = login.key.0.as_slice();
            key != own_key && relay_protocol::supports_key(key) && seen.insert(key.to_vec())
        })
        .map(|login| {
            let fingerprint = relay_protocol::fingerprint(&login.key.0);
            RelayMachine {
                key: URL_SAFE_NO_PAD.encode(&login.key.0),
                hostname: if login.hostname.is_empty() {
                    format!("machine {}", short_fingerprint(&fingerprint))
                } else {
                    login.hostname
                },
                waiting: login.waiting,
                remote: remotes
                    .iter()
                    .find(|remote| {
                        remote.fingerprint == fingerprint && remote.status != RemoteStatus::Revoked
                    })
                    .map(|remote| remote.name.clone()),
                fingerprint,
            }
        })
        .collect()
}

/// A machine listed by an `unstable-2` Relay for loopback callers: carries only
/// the full 32-byte BLAKE3-256 fingerprint pin (64 lowercase hex digits) and
/// untrusted display/routing hints, never raw public keys or trusted strategy
/// claims (Issue #1139, Spec #1130).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct RelayMachineV2 {
    /// Full 64-character lowercase hex BLAKE3-256 fingerprint pin.
    pub fingerprint: String,
    /// Sanitized hostname hint, or `machine <short_pin>` when empty.
    pub hostname: String,
    /// Whether the machine is currently waiting at the Relay.
    pub waiting: bool,
    /// Paired Remote name matching `fingerprint`, where a non-revoked Remote exists.
    pub remote: Option<String>,
}

/// Staged `unstable-2` loopback machine listing answer carrying full pins only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum RelayMachinesAnswerV2 {
    Listed {
        machines: Vec<RelayMachineV2>,
        cut_short: bool,
    },
    LoginNeeded,
    Unreachable {
        message: String,
    },
}

/// Projects `unstable-2` listed logins into loopback [`RelayMachineV2`] entries
/// for a Server whose own full identity pin is `own_fingerprint`.
///
/// Filters out `own_fingerprint`, deduplicates by full 32-byte pin, substitutes
/// `machine <short_hex>` for empty hostnames, and matches non-revoked paired
/// Remotes by exact full 64-hex pin. Supplies no trusted details.
#[allow(dead_code)]
pub(crate) fn listed_v2(
    logins: Vec<ListedLoginV2>,
    own_fingerprint: Fingerprint,
    remotes: &[Remote],
) -> Vec<RelayMachineV2> {
    let mut seen = std::collections::HashSet::new();
    logins
        .into_iter()
        .filter(|login| login.fingerprint != own_fingerprint && seen.insert(login.fingerprint))
        .map(|login| {
            let fingerprint = login.fingerprint.to_hex();
            RelayMachineV2 {
                hostname: if login.hostname.is_empty() {
                    format!("machine {}", login.fingerprint.short_hex())
                } else {
                    login.hostname
                },
                waiting: login.waiting,
                remote: remotes
                    .iter()
                    .find(|remote| {
                        remote.fingerprint == fingerprint && remote.status != RemoteStatus::Revoked
                    })
                    .map(|remote| remote.name.clone()),
                fingerprint,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use shaman_relay_protocol::Bytes;

    use super::*;

    /// An ECDSA P-256 SubjectPublicKeyInfo, made afresh.
    fn key() -> Vec<u8> {
        rcgen::PublicKeyData::subject_public_key_info(
            &rcgen::KeyPair::generate().expect("make a key"),
        )
    }

    fn login(key: &[u8], hostname: &str) -> ListedLogin {
        ListedLogin {
            key: Bytes(key.to_vec()),
            hostname: hostname.to_owned(),
            waiting: true,
        }
    }

    fn remote(name: &str, fingerprint: &str, status: RemoteStatus) -> Remote {
        Remote {
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: Vec::new(),
            status,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
        }
    }

    #[test]
    fn a_hostname_with_nothing_left_of_it_is_named_by_its_fingerprint() {
        let key = key();
        let listed = listed(vec![login(&key, "")], b"own", &[]);
        let fingerprint = relay_protocol::fingerprint(&key);
        assert_eq!(listed[0].hostname, format!("machine {}", &fingerprint[..8]));
        assert_eq!(listed[0].fingerprint, fingerprint);
    }

    #[test]
    fn an_entry_no_server_could_hold_this_servers_own_or_a_second_of_a_key_goes() {
        let (own, first, second) = (key(), key(), key());
        let listed = listed(
            vec![
                login(&own, "myself"),
                login(&first, "first"),
                login(b"not a key", "malformed"),
                login(&[], "empty"),
                login(&first, "first again"),
                login(&second, "second"),
            ],
            &own,
            &[],
        );
        assert_eq!(
            listed
                .iter()
                .map(|machine| machine.hostname.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(listed[0].key, URL_SAFE_NO_PAD.encode(&first));
    }

    #[test]
    fn a_key_matching_a_pairing_names_the_remote_and_a_pairing_ended_names_nothing() {
        let (paired, ended, stranger) = (key(), key(), key());
        let remotes = [
            remote(
                "build-box",
                &relay_protocol::fingerprint(&paired),
                RemoteStatus::Available,
            ),
            remote(
                "gone",
                &relay_protocol::fingerprint(&ended),
                RemoteStatus::Revoked,
            ),
        ];
        let listed = listed(
            vec![
                login(&paired, "says-it-is-something-else"),
                login(&ended, "ended"),
                login(&stranger, "stranger"),
            ],
            b"own",
            &remotes,
        );
        assert_eq!(listed[0].remote.as_deref(), Some("build-box"));
        assert_eq!(listed[1].remote, None);
        assert_eq!(listed[2].remote, None);
    }

    #[test]
    fn v2_listed_carries_full_pins_deduplicates_filters_self_and_matches_remotes() {
        let own = Fingerprint::from_bytes([0x01; 32]);
        let paired = Fingerprint::from_bytes([0x02; 32]);
        let revoked = Fingerprint::from_bytes([0x03; 32]);
        let unnamed = Fingerprint::from_bytes([0x04; 32]);

        let remotes = [
            remote("build-box", &paired.to_hex(), RemoteStatus::Available),
            remote("gone", &revoked.to_hex(), RemoteStatus::Revoked),
        ];
        let logins = vec![
            ListedLoginV2 {
                fingerprint: own,
                hostname: "myself".to_owned(),
                waiting: true,
            },
            ListedLoginV2 {
                fingerprint: paired,
                hostname: "untrusted-label".to_owned(),
                waiting: true,
            },
            ListedLoginV2 {
                fingerprint: paired,
                hostname: "duplicate".to_owned(),
                waiting: false,
            },
            ListedLoginV2 {
                fingerprint: revoked,
                hostname: "revoked-box".to_owned(),
                waiting: false,
            },
            ListedLoginV2 {
                fingerprint: unnamed,
                hostname: String::new(),
                waiting: true,
            },
        ];

        let machines = listed_v2(logins, own, &remotes);
        assert_eq!(machines.len(), 3);
        assert_eq!(machines[0].fingerprint, paired.to_hex());
        assert_eq!(machines[0].remote.as_deref(), Some("build-box"));
        assert_eq!(machines[1].fingerprint, revoked.to_hex());
        assert_eq!(machines[1].remote, None);
        assert_eq!(machines[2].fingerprint, unnamed.to_hex());
        assert_eq!(
            machines[2].hostname,
            format!("machine {}", unnamed.short_hex())
        );

        // Verify JSON carries full 64-hex pin and supplies no raw key or trusted strategy fields.
        let json = serde_json::to_string(&machines[0]).unwrap();
        assert!(json.contains(&paired.to_hex()));
        assert!(!json.contains("\"key\""));
        assert!(!json.contains("strategy"));
        assert!(!json.contains("algorithm"));
    }
}
