//! Which Server a Session another Server names lives on, as this Client
//! reaches it (ADR-0095).
//!
//! A tree entry, an `Activity::Subagent` row or a Subagent's Interventions
//! name the Remote a Subagent lives on by the name the Server saying so
//! knows it by, and by that Remote's key fingerprint. The name means nothing
//! to a Client reading another Server's tree; the key says which Server it
//! is: this machine's own, a Remote the Client holds a Pairing with under a
//! name of its own, or one it cannot reach. [`Pairings`] holds what the
//! Client knows of its own Pairings and answers each with a [`Reach`].

use shaman_protocol::{
    Activity, Outlook, Remote, RemoteStatus, SubagentInterventions, SubagentTreeEntry,
};

/// How a Server names the Server a Session lives on: the heading Origin, as
/// this Client reaches the Server saying so, and that Server's own name for
/// the Remote the Session lives on with that Remote's key fingerprint — or
/// neither, for a Session of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Named<'a> {
    pub heading: &'a Outlook,
    pub origin: Option<&'a str>,
    pub origin_fingerprint: Option<&'a str>,
}

impl<'a> Named<'a> {
    /// A Session of `heading`'s own.
    pub const fn own(heading: &'a Outlook) -> Self {
        Self {
            heading,
            origin: None,
            origin_fingerprint: None,
        }
    }

    /// The Session the tree headed on `heading` holds as `entry`.
    pub fn entry(heading: &'a Outlook, entry: &'a SubagentTreeEntry) -> Self {
        Self {
            heading,
            origin: entry.origin.as_deref(),
            origin_fingerprint: entry.origin_fingerprint.as_deref(),
        }
    }

    /// The Subagent whose Interventions `heading` says `interventions` of.
    pub fn interventions(heading: &'a Outlook, interventions: &'a SubagentInterventions) -> Self {
        Self {
            heading,
            origin: interventions.origin.as_deref(),
            origin_fingerprint: interventions.origin_fingerprint.as_deref(),
        }
    }

    /// The Subagent a row of a Transcript held on `heading` spawned, where
    /// `activity` is such a row.
    pub fn spawned_by(heading: &'a Outlook, activity: &'a Activity) -> Option<Self> {
        match activity {
            Activity::Subagent {
                origin,
                origin_fingerprint,
                ..
            } => Some(Self {
                heading,
                origin: origin.as_deref(),
                origin_fingerprint: origin_fingerprint.as_deref(),
            }),
            _ => None,
        }
    }
}

/// Where a Session another Server names lives, as this Client reaches it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reach {
    /// On the Origin this Client knows that Server by, where it may be
    /// opened, and stopped while it works and its Origin answers.
    Paired(Outlook),
    /// On a Server this Client holds no Pairing with, by the name the
    /// Server naming it gives it: it cannot be opened or stopped here.
    NotPaired { origin: String },
}

impl Reach {
    /// The Origin the Session opens on, where this Client reaches it.
    pub const fn origin(&self) -> Option<&Outlook> {
        match self {
            Self::Paired(origin) => Some(origin),
            Self::NotPaired { .. } => None,
        }
    }

    /// This Client's own name for the Remote the Session lives on, where it
    /// holds a Pairing with it.
    pub fn paired_remote(&self) -> Option<&str> {
        match self {
            Self::Paired(Outlook::Remote(ours)) => Some(ours),
            Self::Paired(Outlook::Local) | Self::NotPaired { .. } => None,
        }
    }

    /// What a Client says, subdued, of a Session it cannot open, where it
    /// cannot.
    pub fn not_paired(&self) -> Option<String> {
        match self {
            Self::Paired(_) => None,
            Self::NotPaired { origin } => Some(not_paired_with(origin)),
        }
    }
}

/// What a Client says of a Session on a Server it holds no Pairing with,
/// named as the Server naming it does: words that follow the Session's name
/// mid-row, as "not answering" does, so they begin in lowercase.
pub fn not_paired_with(origin: &str) -> String {
    format!("not paired with {origin}")
}

/// A Remote this Client reaches: the name it knows it by and its key's
/// fingerprint.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PairedRemote {
    name: String,
    fingerprint: String,
}

/// The Servers this Client reaches: this machine's own, by its key where
/// the Client knows it, and each Remote it holds a Pairing with and can
/// speak with, by its key and the name the Client knows it by.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Pairings {
    own_fingerprint: Option<String>,
    remotes: Vec<PairedRemote>,
}

impl Pairings {
    /// The Pairings of a Client whose own Server's key is `own_fingerprint`,
    /// where known, and which holds `remotes`: a Remote whose Pairing was
    /// revoked, or that one side is too old to speak with, is reached by
    /// none of them.
    pub fn new(own_fingerprint: Option<String>, remotes: &[Remote]) -> Self {
        Self {
            own_fingerprint,
            remotes: remotes
                .iter()
                .filter(|remote| {
                    !matches!(
                        remote.status,
                        RemoteStatus::Revoked | RemoteStatus::Behind | RemoteStatus::Ahead
                    )
                })
                .map(|remote| PairedRemote {
                    name: remote.name.clone(),
                    fingerprint: remote.fingerprint.clone(),
                })
                .collect(),
        }
    }

    /// Where the Session `named` names lives, as this Client reaches it.
    ///
    /// A key is matched against this machine's own and then each Remote's;
    /// the name is the heading Origin's and is trusted only where that is
    /// this machine's own Server, whose names for its Remotes are this
    /// Client's.
    pub fn reach(&self, named: Named<'_>) -> Reach {
        let Named {
            heading,
            origin,
            origin_fingerprint,
        } = named;
        let Some(origin) = origin else {
            return Reach::Paired(heading.clone());
        };
        let reached = match origin_fingerprint {
            Some(fingerprint) if self.own_fingerprint.as_deref() == Some(fingerprint) => {
                Some(Outlook::Local)
            }
            Some(fingerprint) => self
                .remotes
                .iter()
                .find(|remote| remote.fingerprint == fingerprint)
                .map(|remote| Outlook::Remote(remote.name.clone())),
            None => (*heading == Outlook::Local)
                .then(|| self.remotes.iter().find(|remote| remote.name == origin))
                .flatten()
                .map(|remote| Outlook::Remote(remote.name.clone())),
        };
        reached.map_or_else(
            || Reach::NotPaired {
                origin: origin.to_owned(),
            },
            Reach::Paired,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::remote;

    fn pairings() -> Pairings {
        Pairings::new(
            Some("own-fp".to_owned()),
            &[
                remote("desk", "desk-fp", RemoteStatus::Available),
                remote("old", "old-fp", RemoteStatus::Revoked),
                remote("behind", "behind-fp", RemoteStatus::Behind),
            ],
        )
    }

    fn studio() -> Outlook {
        Outlook::Remote("studio".to_owned())
    }

    fn named<'a>(
        heading: &'a Outlook,
        origin: Option<&'a str>,
        origin_fingerprint: Option<&'a str>,
    ) -> Named<'a> {
        Named {
            heading,
            origin,
            origin_fingerprint,
        }
    }

    #[test]
    fn a_session_of_the_naming_servers_own_lives_where_that_server_does() {
        assert_eq!(
            pairings().reach(Named::own(&studio())),
            Reach::Paired(studio())
        );
        assert_eq!(
            pairings().reach(Named::own(&Outlook::Local)),
            Reach::Paired(Outlook::Local)
        );
    }

    #[test]
    fn a_key_is_matched_against_this_machines_own_and_each_remote_under_the_clients_name() {
        let pairings = pairings();
        // The heading Origin calls the Remote `workshop`; this Client holds
        // it as `desk`.
        assert_eq!(
            pairings.reach(named(&studio(), Some("workshop"), Some("desk-fp"))),
            Reach::Paired(Outlook::Remote("desk".to_owned()))
        );
        assert_eq!(
            pairings.reach(named(&studio(), Some("laptop"), Some("own-fp"))),
            Reach::Paired(Outlook::Local)
        );
        // A Remote one side is too old to speak with is reached by none.
        assert_eq!(
            pairings.reach(named(&studio(), Some("b"), Some("behind-fp"))),
            Reach::NotPaired {
                origin: "b".to_owned()
            }
        );
    }

    #[test]
    fn a_key_this_client_holds_no_pairing_for_is_not_paired_and_says_so() {
        let pairings = pairings();
        for reach in [
            pairings.reach(named(&studio(), Some("vault"), Some("vault-fp"))),
            pairings.reach(named(&studio(), Some("vault"), Some("old-fp"))),
            pairings.reach(named(&studio(), Some("vault"), None)),
            pairings.reach(named(&Outlook::Local, Some("vault"), None)),
        ] {
            assert_eq!(
                reach,
                Reach::NotPaired {
                    origin: "vault".to_owned()
                }
            );
            assert_eq!(reach.origin(), None);
            assert_eq!(reach.not_paired().as_deref(), Some("not paired with vault"));
        }
    }

    #[test]
    fn a_name_without_a_key_is_trusted_only_from_this_machines_own_server() {
        let pairings = pairings();
        assert_eq!(
            pairings.reach(named(&Outlook::Local, Some("desk"), None)),
            Reach::Paired(Outlook::Remote("desk".to_owned()))
        );
        assert_eq!(
            pairings.reach(named(&studio(), Some("desk"), None)),
            Reach::NotPaired {
                origin: "desk".to_owned()
            }
        );
    }
}
