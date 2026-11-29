//! The Remotes the Client's own Server is paired with, as that Server tells
//! them, and what each listing it pushes changed of the one before: a Remote
//! gained, renamed or removed, by whichever Client or command. A Remote is
//! the same Remote under a new name, since its key's fingerprint goes with
//! it; one whose key leaves the listing was removed.
//!
//! Taking a listing in the model re-keys every state held under a renamed
//! Remote in place — the Outlook, open Session, drafts, submissions, views,
//! selections, Checkout States and Sidebar listing — and answers in
//! [`RemotesChanged`] whether the Outlook itself moved or lost its Remote,
//! with [`removed_from_this_machine`]'s words ready to show on this machine's
//! Landing, so no Client has to re-derive those rules.

use std::collections::{HashMap, HashSet};

use shaman_protocol::{Outlook, Remote, SessionReference};

/// An atomic batch of Remote renames applied in a single pass so coalesced
/// chains (e.g. `b -> a, a -> c`) and swaps (`a <-> b`) never clobber one
/// another.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteRenames {
    by_name: HashMap<String, String>,
}

impl RemoteRenames {
    /// Builds an atomic rename mapping from `renamed`.
    pub fn from_renamed(renamed: &[RemoteRenamed]) -> Self {
        Self {
            by_name: renamed
                .iter()
                .map(|entry| (entry.from.clone(), entry.to.clone()))
                .collect(),
        }
    }

    /// Whether the batch contains no renames.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// The new name `name` moves to, if it is in this batch.
    pub fn renamed_name(&self, name: &str) -> Option<&str> {
        self.by_name.get(name).map(String::as_str)
    }

    /// The new Origin `origin` moves to, if it is in this batch.
    pub fn renamed_origin(&self, origin: &Outlook) -> Option<Outlook> {
        match origin {
            Outlook::Remote(name) => self.by_name.get(name).map(|to| Outlook::Remote(to.clone())),
            Outlook::Local => None,
        }
    }

    /// Moves `origin` in place if it is renamed in this batch, answering
    /// whether it moved.
    pub fn apply_origin(&self, origin: &mut Outlook) -> bool {
        let Some(to) = self.renamed_origin(origin) else {
            return false;
        };
        *origin = to;
        true
    }

    /// Moves `reference.origin` in place if it is renamed in this batch,
    /// answering whether it moved.
    pub fn apply_reference(&self, reference: &mut SessionReference) -> bool {
        self.apply_origin(&mut reference.origin)
    }

    /// Moves a Session draft key's Origin in place if it is renamed in this
    /// batch, answering whether it moved.
    pub fn apply_draft_key(&self, key: &mut crate::draft::DraftKey) -> bool {
        match key {
            crate::draft::DraftKey::Session(reference) => self.apply_reference(reference),
            crate::draft::DraftKey::Landing => false,
        }
    }

    /// Re-keys every `Outlook` key in `map` in a single pass.
    pub fn rekey_origin_map<V>(&self, map: &mut HashMap<Outlook, V>) {
        if self.is_empty() || map.is_empty() {
            return;
        }
        *map = std::mem::take(map)
            .into_iter()
            .map(|(mut origin, value)| {
                self.apply_origin(&mut origin);
                (origin, value)
            })
            .collect();
    }

    /// Re-keys every `Outlook` entry in `set` in a single pass.
    pub fn rekey_origin_set(&self, set: &mut HashSet<Outlook>) {
        if self.is_empty() || set.is_empty() {
            return;
        }
        *set = std::mem::take(set)
            .into_iter()
            .map(|mut origin| {
                self.apply_origin(&mut origin);
                origin
            })
            .collect();
    }

    /// Re-keys every `SessionReference` key in `map` in a single pass.
    pub fn rekey_reference_map<V>(&self, map: &mut HashMap<SessionReference, V>) {
        if self.is_empty() || map.is_empty() {
            return;
        }
        *map = std::mem::take(map)
            .into_iter()
            .map(|(mut reference, value)| {
                self.apply_reference(&mut reference);
                (reference, value)
            })
            .collect();
    }

    /// Re-keys every `SessionReference` entry in `set` in a single pass.
    pub fn rekey_reference_set(&self, set: &mut HashSet<SessionReference>) {
        if self.is_empty() || set.is_empty() {
            return;
        }
        *set = std::mem::take(set)
            .into_iter()
            .map(|mut reference| {
                self.apply_reference(&mut reference);
                reference
            })
            .collect();
    }
}

/// The Remotes the Client's own Server last said it is paired with.
#[derive(Clone, Debug, Default)]
pub struct KnownRemotes {
    /// The last listing heard, `None` until one is.
    listed: Option<Vec<Remote>>,
    /// Earlier names a paired Remote was renamed from, mapped to the name it
    /// currently goes by, so an in-flight answer stamped with the old name
    /// before the rename still lands on the right Remote. Cleared whenever a
    /// name is gained anew or the target Remote is removed.
    renamed_from: HashMap<String, String>,
}

/// What one listing of the Remotes changed of the one before it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemotesChanged {
    /// Each Remote paired since, by its name.
    pub gained: Vec<String>,
    /// Each Remote renamed since.
    pub renamed: Vec<RemoteRenamed>,
    /// Each Remote removed since, by the name it was known by.
    pub removed: Vec<String>,
    /// Where the Remote the Outlook was turned toward was removed, its name
    /// and the words to show on this machine's Landing.
    pub outlook_removed: Option<OutlookRemoved>,
    /// Where the Remote the Outlook was turned toward was renamed, how it
    /// moved and the Session open there, if any, to re-subscribe under the
    /// new name.
    pub outlook_renamed: Option<OutlookRenamed>,
}

impl RemotesChanged {
    /// Whether the listing changed no Remote's name, and none was gained or
    /// removed: an Icon chosen or a status moved, say.
    pub fn is_empty(&self) -> bool {
        self.gained.is_empty() && self.renamed.is_empty() && self.removed.is_empty()
    }
}

/// The Remote the Outlook was turned toward having been removed from this
/// machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutlookRemoved {
    pub name: String,
    pub message: String,
}

/// The Remote the Outlook was turned toward having been renamed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutlookRenamed {
    pub from: Outlook,
    pub to: Outlook,
    /// The Session open on the renamed Remote, already re-keyed to `to`.
    pub open_session: Option<SessionReference>,
    /// Whether `open_session` was already hydrated (so its live stream should
    /// re-subscribe with retry rather than one-shot attach).
    pub hydrated: bool,
}

/// A Remote that goes by a new name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRenamed {
    pub from: String,
    pub to: String,
}

impl KnownRemotes {
    /// The Remotes as the Server last listed them, none until it has.
    pub fn listed(&self) -> &[Remote] {
        self.listed.as_deref().unwrap_or_default()
    }

    /// Whether the Server has listed its Remotes yet.
    pub fn heard(&self) -> bool {
        self.listed.is_some()
    }

    /// The Remote the Server knows by `name`, where it knows one.
    pub fn named(&self, name: &str) -> Option<&Remote> {
        self.listed().iter().find(|remote| remote.name == name)
    }

    /// The current name of `origin` if it names a Remote that was renamed
    /// since an in-flight ask was stamped with it, or `origin` unchanged.
    pub fn resolve_origin(&self, origin: &Outlook) -> Outlook {
        match origin {
            Outlook::Remote(name) => self.renamed_from.get(name).map_or_else(
                || origin.clone(),
                |current| Outlook::Remote(current.clone()),
            ),
            Outlook::Local => Outlook::Local,
        }
    }

    /// `reference` with its Origin resolved through [`Self::resolve_origin`].
    pub fn resolve_reference(&self, reference: &SessionReference) -> SessionReference {
        SessionReference::new(self.resolve_origin(&reference.origin), reference.session_id)
    }

    /// Takes the Server's listing of its Remotes, answering what it changed
    /// of the last. The first a Client hears gains every Remote it lists.
    pub fn hear(&mut self, remotes: Vec<Remote>) -> RemotesChanged {
        let before: HashMap<&str, &str> = self
            .listed()
            .iter()
            .map(|remote| (remote.fingerprint.as_str(), remote.name.as_str()))
            .collect();
        let mut changed = RemotesChanged::default();
        for remote in &remotes {
            match before.get(remote.fingerprint.as_str()) {
                None => changed.gained.push(remote.name.clone()),
                Some(was) if *was != remote.name => changed.renamed.push(RemoteRenamed {
                    from: (*was).to_owned(),
                    to: remote.name.clone(),
                }),
                Some(_) => {}
            }
        }
        changed.removed = self
            .listed()
            .iter()
            .filter(|known| {
                !remotes
                    .iter()
                    .any(|remote| remote.fingerprint == known.fingerprint)
            })
            .map(|known| known.name.clone())
            .collect();
        for removed in &changed.removed {
            self.renamed_from
                .retain(|alias, target| alias != removed && target != removed);
        }
        // Apply renames atomically via the target mapping, and never let an
        // alias shadow a name that currently belongs to a paired Remote (e.g.
        // on a swap `a <-> b` or chain `b -> a, a -> c`).
        if !changed.renamed.is_empty() {
            let step: HashMap<&str, &str> = changed
                .renamed
                .iter()
                .map(|renamed| (renamed.from.as_str(), renamed.to.as_str()))
                .collect();
            for target in self.renamed_from.values_mut() {
                if let Some(next) = step.get(target.as_str()) {
                    *target = (*next).to_owned();
                }
            }
            for renamed in &changed.renamed {
                self.renamed_from
                    .insert(renamed.from.clone(), renamed.to.clone());
            }
        }
        let current_names: HashSet<&str> =
            remotes.iter().map(|remote| remote.name.as_str()).collect();
        self.renamed_from
            .retain(|alias, target| alias != target && !current_names.contains(alias.as_str()));
        self.listed = Some(remotes);
        changed
    }
}

/// What a Client says on this machine's Landing where the Remote `name`, the
/// Outlook turned toward it, was removed from this machine — whichever Client
/// or command removed it.
pub fn removed_from_this_machine(name: &str) -> String {
    format!("{name} was removed from this machine")
}

#[cfg(test)]
mod tests {
    use shaman_protocol::RemoteStatus;

    use super::*;

    fn remote(name: &str, fingerprint: &str) -> Remote {
        Remote {
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
        }
    }

    #[test]
    fn the_first_listing_gains_every_remote_it_lists() {
        let mut known = KnownRemotes::default();
        assert!(!known.heard());

        let changed = known.hear(vec![remote("studio", "aa"), remote("laptop", "bb")]);

        assert_eq!(changed.gained, ["studio", "laptop"]);
        assert!(changed.renamed.is_empty() && changed.removed.is_empty());
        assert!(known.heard());
        assert_eq!(known.named("laptop"), Some(&remote("laptop", "bb")));
    }

    #[test]
    fn a_remote_is_gained_renamed_and_removed_by_its_key() {
        let mut known = KnownRemotes::default();
        known.hear(vec![remote("studio", "aa")]);

        let gained = known.hear(vec![remote("studio", "aa"), remote("laptop", "bb")]);
        assert_eq!(
            gained,
            RemotesChanged {
                gained: vec!["laptop".to_owned()],
                ..RemotesChanged::default()
            }
        );

        let renamed = known.hear(vec![remote("studio", "aa"), remote("desk", "bb")]);
        assert_eq!(
            renamed,
            RemotesChanged {
                renamed: vec![RemoteRenamed {
                    from: "laptop".to_owned(),
                    to: "desk".to_owned(),
                }],
                ..RemotesChanged::default()
            },
            "the key goes with the Remote, so a new name is no new Remote"
        );

        let removed = known.hear(vec![remote("desk", "bb")]);
        assert_eq!(
            removed,
            RemotesChanged {
                removed: vec!["studio".to_owned()],
                ..RemotesChanged::default()
            }
        );
        assert_eq!(known.listed(), [remote("desk", "bb")]);
    }

    #[test]
    fn a_name_paired_again_to_another_key_is_one_removed_and_one_gained() {
        let mut known = KnownRemotes::default();
        known.hear(vec![remote("studio", "aa")]);

        let changed = known.hear(vec![remote("studio", "cc")]);

        assert_eq!(changed.removed, ["studio"]);
        assert_eq!(changed.gained, ["studio"]);
        assert!(changed.renamed.is_empty());
    }

    #[test]
    fn a_listing_that_moves_no_name_changes_nothing() {
        let mut known = KnownRemotes::default();
        known.hear(vec![remote("studio", "aa")]);
        let mut iconed = remote("studio", "aa");
        iconed.icon = Some("rocket".to_owned());

        assert!(known.hear(vec![iconed.clone()]).is_empty());
        assert_eq!(known.listed(), [iconed]);
    }

    #[test]
    fn a_removal_is_said_with_the_name_the_reader_knows() {
        assert_eq!(
            removed_from_this_machine("studio"),
            "studio was removed from this machine"
        );
    }

    #[test]
    fn renamed_origins_resolve_across_chains_and_clear_on_reuse_or_removal() {
        let mut known = KnownRemotes::default();
        known.hear(vec![remote("studio", "aa")]);
        known.hear(vec![remote("desk", "aa")]);
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("studio".to_owned())),
            Outlook::Remote("desk".to_owned())
        );

        // A second rename chains the earlier alias onto the latest name.
        known.hear(vec![remote("study", "aa")]);
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("studio".to_owned())),
            Outlook::Remote("study".to_owned())
        );
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("desk".to_owned())),
            Outlook::Remote("study".to_owned())
        );

        // Pairing a new Remote under the old name clears that alias.
        known.hear(vec![remote("study", "aa"), remote("studio", "bb")]);
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("studio".to_owned())),
            Outlook::Remote("studio".to_owned())
        );
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("desk".to_owned())),
            Outlook::Remote("study".to_owned())
        );

        // Removing the target clears aliases that pointed to it.
        known.hear(vec![remote("studio", "bb")]);
        assert_eq!(
            known.resolve_origin(&Outlook::Remote("desk".to_owned())),
            Outlook::Remote("desk".to_owned())
        );
    }
}
