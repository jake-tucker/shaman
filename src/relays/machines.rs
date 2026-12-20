//! What is made of a Relay's list of the machines logged in there before a
//! Client hears of it (ADR-0064, Issue #1139, Spec #1130).
//!
//! The Relay may lie, and a Login's hostname is whatever its Server reported,
//! so this is where what a Relay lists is held to what can be passed on, each
//! hostname having been held to what a reader can be shown as it was taken in
//! (`crate::pairing::relay`'s intake): this Server's own full 32-byte
//! fingerprint pin or a second entry of one pin goes; a hostname with nothing
//! left of it goes by the pin's short prefix; and a full 32-byte pin is matched
//! against the Pairings this Server holds to name a Remote, which opens
//! nothing, so the most a lying Relay can do is mislabel a row.

use shaman_relay_protocol::{Fingerprint, ListedLogin};

use crate::protocol::{RelayMachine, RelayMachinesAnswer, Remote, RemoteStatus};

/// A Relay out of reach, for `reason`.
pub(super) fn unreachable(reason: &str) -> RelayMachinesAnswer {
    RelayMachinesAnswer::Unreachable {
        message: reason.to_owned(),
    }
}

/// Projects `unstable-3` listed logins into loopback [`RelayMachine`] entries
/// for a Server whose own full identity pin is `own_fingerprint`.
///
/// Filters out `own_fingerprint`, deduplicates by full 32-byte pin, substitutes
/// `machine <short_hex>` for empty hostnames, and matches non-revoked paired
/// Remotes by exact full 64-hex pin. Supplies no trusted details.
pub(super) fn listed(
    logins: Vec<ListedLogin>,
    own_fingerprint: Fingerprint,
    remotes: &[Remote],
) -> Vec<RelayMachine> {
    let mut seen = std::collections::HashSet::new();
    logins
        .into_iter()
        .filter(|login| login.fingerprint != own_fingerprint && seen.insert(login.fingerprint))
        .map(|login| {
            let fingerprint = login.fingerprint.to_hex();
            RelayMachine {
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
    use super::*;

    fn remote(name: &str, fingerprint: &str, status: RemoteStatus) -> Remote {
        Remote {
            edit_revision: Default::default(),
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: Vec::new(),
            status,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }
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
            ListedLogin {
                fingerprint: own,
                hostname: "myself".to_owned(),
                waiting: true,
            },
            ListedLogin {
                fingerprint: paired,
                hostname: "says-something-else".to_owned(),
                waiting: true,
            },
            ListedLogin {
                fingerprint: paired,
                hostname: "duplicate".to_owned(),
                waiting: false,
            },
            ListedLogin {
                fingerprint: revoked,
                hostname: "revoked-box".to_owned(),
                waiting: false,
            },
            ListedLogin {
                fingerprint: unnamed,
                hostname: String::new(),
                waiting: true,
            },
        ];

        let out = listed(logins, own, &remotes);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].fingerprint, paired.to_hex());
        assert_eq!(out[0].hostname, "says-something-else");
        assert_eq!(out[0].remote.as_deref(), Some("build-box"));
        assert!(out[0].waiting);

        assert_eq!(out[1].fingerprint, revoked.to_hex());
        assert_eq!(out[1].remote, None);

        assert_eq!(out[2].fingerprint, unnamed.to_hex());
        assert_eq!(out[2].hostname, format!("machine {}", unnamed.short_hex()));
        assert_eq!(out[2].remote, None);
    }
}
