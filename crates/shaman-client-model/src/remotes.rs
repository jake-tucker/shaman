//! The Remotes the Client's own Server is paired with, as that Server tells
//! them, and what each listing it pushes changed of the one before: a Remote
//! gained, renamed or removed, by whichever Client or command. A Remote is
//! the same Remote under a new name, since its key's fingerprint goes with
//! it; one whose key leaves the listing was removed.
//!
//! Taking a listing in the model re-keys every state held under a renamed
//! Remote in place — the Landing, open Session, drafts, submissions, views,
//! selections, Checkout States and Sidebar listing — and answers in
//! [`RemotesChanged`] which Remotes ended and which open Session goes by a new
//! name, so no Client has to re-derive those rules.

use std::collections::{HashMap, HashSet};

use shaman_protocol::{Origin, Remote, RemoteStatus, SessionReference};

use crate::pairings::Pairings;

/// What every surface naming a machine calls the Client's own.
pub const THIS_MACHINE: &str = "This machine";

/// What a surface naming the machine a Server runs on calls it: the Client's
/// own as such, and a Remote by its name.
pub fn machine_label(origin: &Origin) -> &str {
    origin.remote_name().unwrap_or(THIS_MACHINE)
}

/// Whether this machine can speak with a Remote of `status`, within reach or
/// not: its Pairing stands, and neither side is too old for the other.
pub(crate) const fn speaks_with(status: RemoteStatus) -> bool {
    RemoteLeftReason::from_terminal_status(status).is_none()
}

/// Why the Landing can't be moved to the Remote `name`, its status being
/// `status`, where it can't: its Pairing ended, or one side is too old for the
/// other. One merely out of reach can be chosen, and the Landing says so there.
pub fn why_not_begin_on(name: &str, status: RemoteStatus) -> Option<String> {
    RemoteLeftReason::from_terminal_status(status).map(|reason| reason.notice_text(name))
}

/// What comes of choosing the Remote `name`, last known to be of `status`, as
/// the machine new Sessions begin on.
pub fn choose_to_begin_on(name: &str, status: RemoteStatus) -> RemoteChosen {
    match status {
        // Updating either side heals it, which nothing here hears of: no
        // Client follows a Remote it can't speak with.
        RemoteStatus::Behind | RemoteStatus::Ahead => RemoteChosen::AskAgain,
        _ => why_not_begin_on(name, status).map_or(RemoteChosen::Begin, RemoteChosen::Refused),
    }
}

/// A Remote chosen as the machine new Sessions begin on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteChosen {
    /// The Landing moves there at once.
    Begin,
    /// One side was last known to be too old for the other: it is asked again
    /// there and then, and the Landing moves there unless its answer gives a
    /// reason not to ([`why_not_begin_on`]). A reader who has closed the list
    /// it was chosen from, or chosen again there, is moved nowhere by it.
    AskAgain,
    /// It can't, for the reason given.
    Refused(String),
}

/// The machines a reader chooses among, wherever a surface has them choose
/// one: this one, then each of the Remotes `spoken_with`, in the order the
/// Server lists them. None at all where that leaves nothing to choose between.
pub(crate) fn machines(spoken_with: impl Iterator<Item = Origin>) -> Vec<Origin> {
    let mut remotes = spoken_with.peekable();
    if remotes.peek().is_none() {
        return Vec::new();
    }
    std::iter::once(Origin::Local).chain(remotes).collect()
}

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
    pub fn renamed_origin(&self, origin: &Origin) -> Option<Origin> {
        match origin {
            Origin::Remote(name) => self.by_name.get(name).map(|to| Origin::Remote(to.clone())),
            Origin::Local => None,
        }
    }

    /// Moves `origin` in place if it is renamed in this batch, answering
    /// whether it moved.
    pub fn apply_origin(&self, origin: &mut Origin) -> bool {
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
        use crate::draft::DraftKey;
        match key {
            DraftKey::Session(reference) | DraftKey::Commands(Some(reference)) => {
                self.apply_reference(reference)
            }
            DraftKey::Landing | DraftKey::Commands(None) => false,
        }
    }

    /// Re-keys every `Origin` key in `map` in a single pass.
    pub fn rekey_origin_map<V>(&self, map: &mut HashMap<Origin, V>) {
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

    /// Re-keys every `Origin` entry in `set` in a single pass.
    pub fn rekey_origin_set(&self, set: &mut HashSet<Origin>) {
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
    /// The fingerprint of the Client's own Server's key, once a Client has
    /// told it, by which another Server's naming of this machine is known.
    own_fingerprint: Option<String>,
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
    /// Each already-known Remote whose Pairing status newly became terminal
    /// (`Revoked`, `Behind`, or `Ahead`) in this listing, keyed by the name it
    /// was known by before any rename in the same listing.
    pub status_failed: Vec<(String, RemoteStatus)>,
    /// The Session open on a renamed Remote, to subscribe to under the new
    /// name.
    pub open_renamed: Option<OpenSessionRenamed>,
}

impl RemotesChanged {
    /// Each Remote whose Pairing this listing ended — removed, revoked, or
    /// left so one side is too old to speak with it — by the name it was
    /// known by, and why.
    pub fn ended(&self) -> Vec<(String, RemoteLeftReason)> {
        self.removed
            .iter()
            .map(|name| (name.clone(), RemoteLeftReason::RemovedFromThisMachine))
            .chain(self.status_failed.iter().filter_map(|(name, status)| {
                RemoteLeftReason::from_terminal_status(*status).map(|reason| (name.clone(), reason))
            }))
            .collect()
    }

    /// Whether the listing changed no Remote's name, and none was gained or
    /// removed: an Icon chosen or a status moved, say.
    pub fn is_empty(&self) -> bool {
        self.gained.is_empty() && self.renamed.is_empty() && self.removed.is_empty()
    }
}

/// Why nothing stands on a Remote any more.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteLeftReason {
    /// Removed from this machine's Server (by whichever Client or command).
    RemovedFromThisMachine,
    /// The Remote itself revoked this machine's Pairing.
    RemovedByRemote,
    /// The Remote runs an older Shaman than this machine speaks with
    /// (`RemoteStatus::Behind`); its Pairing still stands on the Server.
    RemoteOlder,
    /// This machine runs an older Shaman than the Remote speaks with
    /// (`RemoteStatus::Ahead`); its Pairing still stands on the Server.
    LocalOlder,
}

impl RemoteLeftReason {
    /// Maps a terminal [`RemoteStatus`] to the reason for leaving it,
    /// or `None` for non-terminal statuses (`Available`, `Unavailable`).
    pub const fn from_terminal_status(status: RemoteStatus) -> Option<Self> {
        match status {
            RemoteStatus::Revoked => Some(Self::RemovedByRemote),
            RemoteStatus::Behind => Some(Self::RemoteOlder),
            RemoteStatus::Ahead => Some(Self::LocalOlder),
            RemoteStatus::Available | RemoteStatus::Unavailable => None,
        }
    }

    /// Whether the Pairing is over, rather than one side too old for it.
    pub const fn ends_the_pairing(self) -> bool {
        matches!(self, Self::RemovedFromThisMachine | Self::RemovedByRemote)
    }

    /// The one sentence a reader is told it in, as the desktop app's notice
    /// strip and a refused choice of machine say it, naming which end removed
    /// the Pairing or which side to update (never saying "version" or "floor",
    /// ADR-0078).
    pub fn notice_text(self, name: &str) -> String {
        match self {
            Self::RemovedFromThisMachine => format!("{name} was removed from this machine."),
            Self::RemovedByRemote => format!(
                "{name} removed this machine. Pair again with a fresh invite using `/pair`."
            ),
            Self::RemoteOlder => {
                format!("{name} runs an older Shaman. Update it there to reach it.")
            }
            Self::LocalOlder => format!("Update Shaman on this machine to reach {name}."),
        }
    }
}

/// The Landing stood on a Remote whose Pairing ended, or that can no longer
/// be spoken with, and stands on this machine now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LandingSentHome {
    /// The Remote it stood on.
    pub origin: Origin,
    pub reason: RemoteLeftReason,
}

/// The Session the main view has open lives on a Remote that goes by a new
/// name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenSessionRenamed {
    /// That Session, already named by the Remote's new name.
    pub session: SessionReference,
    /// Whether it was already hydrated (so its live stream should re-subscribe
    /// with retry rather than one-shot attach).
    pub hydrated: bool,
}

/// A Remote that goes by a new name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRenamed {
    pub from: String,
    pub to: String,
}

impl KnownRemotes {
    /// The Servers this Client reaches, by their keys: its own Server's,
    /// where known, and every Remote listed but a revoked one.
    pub fn pairings(&self) -> Pairings {
        Pairings::new(self.own_fingerprint.clone(), self.listed())
    }

    /// The fingerprint of the Client's own Server's key, once told.
    pub fn own_fingerprint(&self) -> Option<&str> {
        self.own_fingerprint.as_deref()
    }

    pub(crate) fn forget_own_fingerprint(&mut self) {
        self.own_fingerprint = None;
    }

    /// Takes the fingerprint of the Client's own Server's key.
    pub(crate) fn know_own_fingerprint(&mut self, fingerprint: String) {
        self.own_fingerprint = Some(fingerprint);
    }

    /// The Remotes as the Server last listed them, none until it has.
    pub fn listed(&self) -> &[Remote] {
        self.listed.as_deref().unwrap_or_default()
    }

    /// The machines a reader chooses among: this one, then each paired Remote
    /// this machine can speak with, within reach or not. None at all where
    /// that leaves nothing to choose between.
    pub fn machines(&self) -> Vec<Origin> {
        machines(
            self.listed()
                .iter()
                .filter(|remote| speaks_with(remote.status))
                .map(|remote| Origin::Remote(remote.name.clone())),
        )
    }

    /// Whether there is another machine than this one to choose.
    pub fn offers_machines(&self) -> bool {
        self.listed()
            .iter()
            .any(|remote| speaks_with(remote.status))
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
    pub fn resolve_origin(&self, origin: &Origin) -> Origin {
        match origin {
            Origin::Remote(name) => self
                .renamed_from
                .get(name)
                .map_or_else(|| origin.clone(), |current| Origin::Remote(current.clone())),
            Origin::Local => Origin::Local,
        }
    }

    /// `reference` with its Origin resolved through [`Self::resolve_origin`].
    pub fn resolve_reference(&self, reference: &SessionReference) -> SessionReference {
        SessionReference::new(self.resolve_origin(&reference.origin), reference.session_id)
    }

    /// Updates the remembered status of `name` in place where it is known and
    /// differs, answering whether it changed. Used when a catalog or Session
    /// stream reports a terminal failure ahead of the Server's pushed
    /// `ManagedEvent::Remotes`.
    pub(crate) fn record_status(&mut self, name: &str, status: RemoteStatus) -> bool {
        let Some(remotes) = self.listed.as_mut() else {
            return false;
        };
        let Some(remote) = remotes.iter_mut().find(|remote| remote.name == name) else {
            return false;
        };
        if remote.status == status {
            return false;
        }
        remote.status = status;
        true
    }

    /// Takes the Server's listing of its Remotes, answering what it changed
    /// of the last. The first a Client hears gains every Remote it lists.
    pub fn hear(&mut self, remotes: Vec<Remote>) -> RemotesChanged {
        let before: HashMap<&str, (&str, RemoteStatus)> = self
            .listed()
            .iter()
            .map(|remote| {
                (
                    remote.fingerprint.as_str(),
                    (remote.name.as_str(), remote.status),
                )
            })
            .collect();
        let mut changed = RemotesChanged::default();
        for remote in &remotes {
            match before.get(remote.fingerprint.as_str()) {
                None => changed.gained.push(remote.name.clone()),
                Some((was, before_status)) => {
                    if *before_status != remote.status
                        && RemoteLeftReason::from_terminal_status(remote.status).is_some()
                    {
                        changed
                            .status_failed
                            .push(((*was).to_owned(), remote.status));
                    }
                    if *was != remote.name {
                        changed.renamed.push(RemoteRenamed {
                            from: (*was).to_owned(),
                            to: remote.name.clone(),
                        });
                    }
                }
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

/// What a Client says where the Remote `name`, which the Landing stood on or
/// the open Session lived on, was removed from this machine, whichever Client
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
            edit_revision: Default::default(),
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }
    }

    #[test]
    fn remote_editor_follows_the_pin_and_retires_a_removed_record() {
        use crate::remote_edit::{CHANGED, Editor};
        let mut editor = Editor::default();
        editor.open(&remote("studio", "a"));
        let listed = [remote("studio", "b"), remote("desk", "a")];
        editor.observe(&listed);
        assert!(editor.for_row(&listed[0], &listed).is_none());
        assert!(editor.for_row(&listed[1], &listed).is_some());
        assert_eq!(editor.error(), Some(CHANGED));
        assert!(!editor.submit(&listed));
        editor.observe(&listed[..1]);
        assert!(editor.draft().is_none());
        assert_eq!(editor.notice(), Some(crate::remote_edit::REMOVED));
    }

    #[test]
    fn pending_remote_edit_survives_recovery_only_on_the_same_run() {
        use crate::{
            access::AccessFlow,
            events::ManagedEvent,
            fixtures::{health, recovering},
        };
        use shaman_protocol::SessionId;
        let mut access = AccessFlow::default();
        let first = SessionId::new();
        let listed = [remote("studio", "a")];
        access.hear(&ManagedEvent::Connected(health(first)));
        for replaced in [false, true] {
            access.editor.open(&listed[0]);
            assert!(access.editor.submit(&listed));
            let id = access.editor.take().unwrap().id;
            access.hear(&ManagedEvent::Recovering(recovering(1)));
            assert!(access.editor.busy());
            access.hear(&ManagedEvent::Connected(health(if replaced {
                SessionId::new()
            } else {
                first
            })));
            assert_eq!(access.editor.busy(), !replaced);
            assert_eq!(
                access.editor.finish((id, Err("declined".into()))),
                (!replaced).then(|| "declined".into())
            );
            assert!(!access.editor.busy());
        }
    }

    #[test]
    fn local_edit_checks_the_review_and_exact_name() {
        use crate::remote_edit::{Editor, problem};
        let listed = [remote("studio", "a"), remote("desk", "b")];
        let mut editor = Editor::default();
        editor.open(&listed[0]);
        let mut edit = editor.draft().unwrap().clone();
        for name in ["", " ", " desk", "desk ", "EvErYwHeRe", "desk"] {
            edit.name = name.into();
            assert!(problem(&edit, &listed).is_some());
        }
        edit.name = "Build machine".into();
        assert!(problem(&edit, &listed).is_none());
        assert!(problem(&edit, &[remote("studio", "c")]).is_some());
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
            known.resolve_origin(&Origin::Remote("studio".to_owned())),
            Origin::Remote("desk".to_owned())
        );

        // A second rename chains the earlier alias onto the latest name.
        known.hear(vec![remote("study", "aa")]);
        assert_eq!(
            known.resolve_origin(&Origin::Remote("studio".to_owned())),
            Origin::Remote("study".to_owned())
        );
        assert_eq!(
            known.resolve_origin(&Origin::Remote("desk".to_owned())),
            Origin::Remote("study".to_owned())
        );

        // Pairing a new Remote under the old name clears that alias.
        known.hear(vec![remote("study", "aa"), remote("studio", "bb")]);
        assert_eq!(
            known.resolve_origin(&Origin::Remote("studio".to_owned())),
            Origin::Remote("studio".to_owned())
        );
        assert_eq!(
            known.resolve_origin(&Origin::Remote("desk".to_owned())),
            Origin::Remote("study".to_owned())
        );

        // Removing the target clears aliases that pointed to it.
        known.hear(vec![remote("studio", "bb")]);
        assert_eq!(
            known.resolve_origin(&Origin::Remote("desk".to_owned())),
            Origin::Remote("desk".to_owned())
        );
    }

    #[test]
    fn pairing_ended_and_incompatible_notice_sentences_match_spec_without_version_or_floor() {
        let cases = [
            (
                RemoteLeftReason::RemovedByRemote,
                "studio removed this machine. Pair again with a fresh invite using `/pair`.",
            ),
            (
                RemoteLeftReason::RemovedFromThisMachine,
                "studio was removed from this machine.",
            ),
            (
                RemoteLeftReason::RemoteOlder,
                "studio runs an older Shaman. Update it there to reach it.",
            ),
            (
                RemoteLeftReason::LocalOlder,
                "Update Shaman on this machine to reach studio.",
            ),
        ];
        for (reason, expected) in cases {
            let text = reason.notice_text("studio");
            assert_eq!(text, expected);
            let lower = text.to_ascii_lowercase();
            assert!(!lower.contains("version"), "{text} must not say 'version'");
            assert!(!lower.contains("floor"), "{text} must not say 'floor'");
        }
    }

    #[test]
    fn a_remote_out_of_reach_can_be_begun_on_and_one_ended_or_too_old_cannot() {
        for (name, status, why) in [
            ("near", RemoteStatus::Available, None),
            ("silent", RemoteStatus::Unavailable, None),
            (
                "gone",
                RemoteStatus::Revoked,
                Some("gone removed this machine. Pair again with a fresh invite using `/pair`."),
            ),
            (
                "older",
                RemoteStatus::Behind,
                Some("older runs an older Shaman. Update it there to reach it."),
            ),
            (
                "newer",
                RemoteStatus::Ahead,
                Some("Update Shaman on this machine to reach newer."),
            ),
        ] {
            assert_eq!(why_not_begin_on(name, status).as_deref(), why);
        }
    }

    #[test]
    fn only_a_remote_an_update_would_heal_is_asked_again_as_it_is_chosen() {
        use RemoteStatus::{Ahead, Available, Behind, Revoked, Unavailable};
        for status in [Available, Unavailable] {
            assert_eq!(choose_to_begin_on("studio", status), RemoteChosen::Begin);
        }
        for status in [Behind, Ahead] {
            assert_eq!(choose_to_begin_on("studio", status), RemoteChosen::AskAgain);
        }
        let RemoteChosen::Refused(why) = choose_to_begin_on("studio", Revoked) else {
            panic!("a pairing that ended is not asked after");
        };
        assert!(why.contains("removed this machine"), "{why}");
    }

    #[test]
    fn hear_records_terminal_status_transitions_once_and_record_status_updates_in_place() {
        let mut known = KnownRemotes::default();
        known.hear(vec![remote("studio", "aa"), remote("older", "bb")]);

        let mut revoked = remote("studio", "aa");
        revoked.status = RemoteStatus::Revoked;
        let mut behind = remote("older", "bb");
        behind.status = RemoteStatus::Behind;

        let changed = known.hear(vec![revoked.clone(), behind.clone()]);
        assert!(changed.is_empty(), "status moves alone leave names intact");
        assert_eq!(
            changed.status_failed,
            vec![
                ("studio".to_owned(), RemoteStatus::Revoked),
                ("older".to_owned(), RemoteStatus::Behind),
            ]
        );

        // Hearing the same terminal status again does not re-report it as a new transition.
        let again = known.hear(vec![revoked, behind]);
        assert!(again.status_failed.is_empty());

        // Recording a terminal status ahead of `hear` suppresses a duplicate transition.
        let mut ahead_known = KnownRemotes::default();
        ahead_known.hear(vec![remote("newer", "cc")]);
        assert!(ahead_known.record_status("newer", RemoteStatus::Ahead));
        assert!(!ahead_known.record_status("newer", RemoteStatus::Ahead));
        let mut ahead = remote("newer", "cc");
        ahead.status = RemoteStatus::Ahead;
        assert!(ahead_known.hear(vec![ahead]).status_failed.is_empty());
    }
}
