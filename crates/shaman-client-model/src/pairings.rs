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

use shaman_protocol::{Outlook, Remote, RemoteStatus};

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
/// named as the Server naming it does.
pub fn not_paired_with(origin: &str) -> String {
    format!("Not paired with {origin}")
}

/// The Servers this Client reaches: this machine's own, by its key where
/// the Client knows it, and each Remote it holds a Pairing with, by its key
/// and the name the Client knows it by.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Pairings {
    own_fingerprint: Option<String>,
    /// Each Remote's name and key fingerprint, a revoked one left out.
    remotes: Vec<(String, String)>,
}

impl Pairings {
    /// The Pairings of a Client whose own Server's key is `own_fingerprint`,
    /// where known, and which holds `remotes`.
    pub fn new(own_fingerprint: Option<String>, remotes: &[Remote]) -> Self {
        Self {
            own_fingerprint,
            remotes: remotes
                .iter()
                .filter(|remote| remote.status != RemoteStatus::Revoked)
                .map(|remote| (remote.name.clone(), remote.fingerprint.clone()))
                .collect(),
        }
    }

    /// Where the Session lives that the Server this Client reaches as
    /// `heading` names on its Remote `origin`, whose key it gives as
    /// `origin_fingerprint` — or on itself, where it names none.
    ///
    /// A key is matched against this machine's own and then each Remote's;
    /// the name is the heading Server's and is trusted only where that
    /// Server is this machine's own, whose names for its Remotes are this
    /// Client's.
    pub fn reach(
        &self,
        heading: &Outlook,
        origin: Option<&str>,
        origin_fingerprint: Option<&str>,
    ) -> Reach {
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
                .find(|(_, key)| key == fingerprint)
                .map(|(name, _)| Outlook::Remote(name.clone())),
            None => (*heading == Outlook::Local)
                .then(|| self.remotes.iter().find(|(name, _)| name == origin))
                .flatten()
                .map(|(name, _)| Outlook::Remote(name.clone())),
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

    fn remote(name: &str, fingerprint: &str, status: RemoteStatus) -> Remote {
        Remote {
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: Vec::new(),
            status,
            icon: None,
        }
    }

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

    #[test]
    fn a_session_of_the_naming_servers_own_lives_where_that_server_does() {
        assert_eq!(
            pairings().reach(&studio(), None, None),
            Reach::Paired(studio())
        );
        assert_eq!(
            pairings().reach(&Outlook::Local, None, None),
            Reach::Paired(Outlook::Local)
        );
    }

    #[test]
    fn a_key_is_matched_against_this_machines_own_and_each_remote_under_the_clients_name() {
        let pairings = pairings();
        // The heading Server calls the Remote `workshop`; this Client holds
        // it as `desk`.
        assert_eq!(
            pairings.reach(&studio(), Some("workshop"), Some("desk-fp")),
            Reach::Paired(Outlook::Remote("desk".to_owned()))
        );
        assert_eq!(
            pairings.reach(&studio(), Some("laptop"), Some("own-fp")),
            Reach::Paired(Outlook::Local)
        );
        // A Remote one side cannot speak with is still paired.
        assert_eq!(
            pairings.reach(&studio(), Some("b"), Some("behind-fp")),
            Reach::Paired(Outlook::Remote("behind".to_owned()))
        );
    }

    #[test]
    fn a_key_this_client_holds_no_pairing_for_is_not_paired_and_says_so() {
        let pairings = pairings();
        for reach in [
            pairings.reach(&studio(), Some("vault"), Some("vault-fp")),
            pairings.reach(&studio(), Some("vault"), Some("old-fp")),
            pairings.reach(&studio(), Some("vault"), None),
            pairings.reach(&Outlook::Local, Some("vault"), None),
        ] {
            assert_eq!(
                reach,
                Reach::NotPaired {
                    origin: "vault".to_owned()
                }
            );
            assert_eq!(reach.origin(), None);
            assert_eq!(reach.not_paired().as_deref(), Some("Not paired with vault"));
        }
    }

    #[test]
    fn a_name_without_a_key_is_trusted_only_from_this_machines_own_server() {
        let pairings = pairings();
        assert_eq!(
            pairings.reach(&Outlook::Local, Some("desk"), None),
            Reach::Paired(Outlook::Remote("desk".to_owned()))
        );
        assert_eq!(
            pairings.reach(&studio(), Some("desk"), None),
            Reach::NotPaired {
                origin: "desk".to_owned()
            }
        );
    }
}
