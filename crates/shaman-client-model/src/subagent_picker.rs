//! The Subagent Picker, Subagent bar reading, and unified Aside list focus:
//! shared state and readings drawn by both Clients (ADR-0084).
//!
//! - [`SubagentPicker`] holds whether the docked picker over the composer (or
//!   bar) is open and which entry stands selected, reconciling automatically as
//!   Subagents settle and closing when none remain.
//! - [`SubagentBarReading`] holds what stands in the composer's place while a
//!   Subagent's Session is open: Marker, name, confirmed Model, standing,
//!   whether any Subagents beneath it work, whether it may be stopped, and its
//!   parent Session to return to.
//! - [`AsideFocusState`] tracks row focus across the Aside as one flat list
//!   spanning its Sections (Subagents and Changes).

use std::path::PathBuf;

use shaman_protocol::{
    Activity, ActivityStatus, ModelId, ProviderId, SessionId, SessionReference, SessionSnapshot,
    SessionTimestamp, Waiting,
};

use crate::{
    pairings::Reach, remotes::RemoteRenames, status::WorkStanding, subagent_tree::EntryLocation,
};

/// One working Subagent on offer directly from a Session's snapshot: the child
/// Session its entry opens, the name and description its row is drawn from,
/// pending Interventions beneath it, and whether Shaman spawned it through the
/// Broker, which lets it be stopped whatever the open Session's Provider
/// allows.
#[derive(Clone, Copy, Debug)]
pub struct WorkingSubagent<'a> {
    pub session_id: SessionId,
    pub name: &'a str,
    pub pending_questionnaires: usize,
    pub pending_approvals: usize,
    pub description: &'a str,
    pub model: Option<&'a ModelId>,
    pub brokered: bool,
    /// The Remote it was spawned on, by the open Session's Server's name for
    /// it, and that Remote's key; none for one of that Server's own.
    pub origin: Option<&'a str>,
    pub origin_fingerprint: Option<&'a str>,
}

/// The open Session's direct working Subagents, in the order they spawned.
/// Settled Subagents are omitted; a resumed Subagent works through the row of
/// its latest stretch, so it is offered once.
pub fn working_subagents(snapshot: &SessionSnapshot) -> Vec<WorkingSubagent<'_>> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Subagent {
                status: ActivityStatus::Active,
                name,
                description,
                model,
                session_id,
                brokered,
                origin,
                origin_fingerprint,
                ..
            } => Some(WorkingSubagent {
                pending_questionnaires: snapshot.pending_questionnaires_in_subagent(*session_id),
                pending_approvals: snapshot.pending_approvals_in_subagent(*session_id),
                session_id: *session_id,
                name,
                description,
                model: model.as_ref(),
                brokered: *brokered,
                origin: origin.as_deref(),
                origin_fingerprint: origin_fingerprint.as_deref(),
            }),
            _ => None,
        })
        .collect()
}

/// Pure selection state for the Subagent Picker.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubagentPicker {
    open: bool,
    selected: Option<SessionReference>,
}

impl SubagentPicker {
    /// Opens over the working entries on offer, standing on the first. With
    /// nothing to browse the picker stays closed, keeping the key that asks
    /// for it inert.
    pub fn open_over(&mut self, working: &[SessionReference]) -> bool {
        let Some(first) = working.first() else {
            return false;
        };
        self.open = true;
        self.selected = Some(first.clone());
        true
    }

    pub fn close(&mut self) {
        self.open = false;
        self.selected = None;
    }

    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub fn selected(&self) -> Option<&SessionReference> {
        self.selected.as_ref()
    }

    /// Selects `session` if it is currently open and not already selected.
    pub fn select(&mut self, session: SessionReference) -> bool {
        if !self.open || self.selected.as_ref() == Some(&session) {
            return false;
        }
        self.selected = Some(session);
        true
    }

    /// Re-keys the selected entry in one atomic pass when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(selected) = &mut self.selected {
            renames.apply_reference(selected);
        }
    }

    /// Keeps the picker true to the working entries still on offer: the
    /// selection moves off an entry that settled, and a picker with nothing
    /// left to browse closes rather than standing over nothing.
    pub fn reconcile(&mut self, working: &[SessionReference]) {
        if !self.open {
            return;
        }
        if working.is_empty() {
            self.close();
            return;
        }
        if !self
            .selected
            .as_ref()
            .is_some_and(|selected| working.contains(selected))
        {
            self.selected = working.first().cloned();
        }
    }

    /// Moves selection by `distance`, wrapping at either end.
    pub fn move_selection(&mut self, working: &[SessionReference], distance: isize) -> bool {
        if working.is_empty() {
            return false;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| working.iter().position(|entry| entry == selected))
            .unwrap_or(0);
        let len = working.len() as isize;
        let next = (current as isize + distance).rem_euclid(len) as usize;
        self.selected = Some(working[next].clone());
        true
    }

    /// Drops selection if the selected Session lived on a removed Remote.
    pub fn forget_origin(&mut self, origin: &shaman_protocol::Outlook) {
        if self.selected.as_ref().is_some_and(|r| r.origin == *origin) {
            self.close();
        }
    }
}

/// One row offered by the Subagent Picker, preserving the spawn tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentPickerRow {
    /// The Session choosing the row opens, or, where it [`Self::opens`]
    /// nothing, the identity the row is known by.
    pub session: SessionReference,
    /// Continuation guides for each ancestor level beneath the open Session.
    pub continues: Vec<bool>,
    /// Whether this row is the last sibling under its parent.
    pub last: bool,
    pub kind: SubagentPickerRowKind,
}

impl SubagentPickerRow {
    /// How deep beneath the open Session this row stands (0 for direct
    /// children).
    pub fn depth(&self) -> usize {
        self.continues.len()
    }

    /// Tree guides leading this row (`├ `, `└ `, with `│ ` / `  ` per ancestor).
    pub fn guides(&self) -> String {
        let mut guides = String::new();
        for continues in &self.continues {
            guides.push_str(if *continues { "│ " } else { "  " });
        }
        guides.push_str(if self.last { "└ " } else { "├ " });
        guides
    }

    /// Whether choosing this row opens its Session: everywhere but on a
    /// Server this Client holds no Pairing with.
    pub const fn opens(&self) -> bool {
        self.reach().origin().is_some()
    }

    /// Where the row's Subagent lives, as this Client reaches it.
    pub const fn reach(&self) -> &Reach {
        let SubagentPickerRowKind::Subagent { reach, .. } = &self.kind;
        reach
    }

    /// What the row says of a Subagent on a Server this Client holds no
    /// Pairing with, beside its place.
    pub fn not_paired(&self) -> Option<String> {
        self.reach().not_paired()
    }

    /// Whether this row may be stopped directly from the picker right now.
    pub const fn stoppable(&self) -> bool {
        let SubagentPickerRowKind::Subagent { stoppable, .. } = &self.kind;
        *stoppable
    }

    /// Whether this row offers a Stop button at all (enabled or disabled for an
    /// Unreachable Remote).
    pub const fn offers_stop(&self) -> bool {
        self.stoppable() || self.stop_disabled()
    }

    /// Whether this row's Stop button stands disabled because its Remote is
    /// Unreachable.
    pub const fn stop_disabled(&self) -> bool {
        let SubagentPickerRowKind::Subagent { stop_disabled, .. } = &self.kind;
        *stop_disabled
    }
}

/// What a row of the Subagent Picker represents: every row is a Subagent,
/// whoever heads the tree, and the picker is headed `"Subagents"`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubagentPickerRowKind {
    /// A working Subagent beneath the open Session (at any depth).
    Subagent {
        name: String,
        title: String,
        model: Option<ModelId>,
        provider: Option<ProviderId>,
        /// What waits on the reader in the Subagent's own Session, where
        /// anything does.
        waiting: Option<Waiting>,
        /// Where it works, only where its Server or Workspace differs from
        /// its immediate parent's: its Workspace, preceded by its Remote
        /// where that is not the open tree's heading Origin.
        location: Option<EntryLocation>,
        /// Where it lives, as this Client reaches it: on a Server this
        /// Client holds no Pairing with, the row says so beside its place,
        /// subdued, names no Model, opens nothing and offers no Stop.
        reach: Reach,
        stoppable: bool,
        stop_disabled: bool,
    },
}

/// How the Subagent bar describes the open Subagent's standing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubagentBarStanding {
    Working {
        since: Option<SessionTimestamp>,
    },
    Monitoring,
    Completed,
    Failed,
    Stopped,
    /// An Intervention waits in the Subagent's own Session, carrying what
    /// waits so the label can say which kind.
    NeedsIntervention(Waiting),
}

impl SubagentBarStanding {
    /// The plain-English label the bar shows for this standing.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Working { .. } => "Working",
            Self::Monitoring => "Monitoring",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::NeedsIntervention(waiting) => waiting.words(),
        }
    }
}

/// What stands in the composer's place while a Subagent's Session is open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentBarReading {
    /// The Marker drawn at the start of the bar.
    pub marker: WorkStanding,
    /// The Subagent's name (e.g. `"Explore"`).
    pub name: String,
    /// The Model confirmed for the Subagent, if any (never inherited from its
    /// parent's Agent Selection).
    pub model: Option<String>,
    /// How the Subagent stands right now.
    pub standing: SubagentBarStanding,
    /// Whether any Subagents beneath this Subagent work right now, showing the
    /// `"Subagents"` button on the bar.
    pub has_working_subagents: bool,
    /// Whether `"Stop"` stands on the bar and can be pressed right now
    /// (working, stoppable, and reachable).
    pub can_stop: bool,
    /// Whether `"Stop"` stands disabled on the bar because the Subagent's
    /// Remote is Unreachable, or does not let this side stop it.
    pub stop_disabled: bool,
    /// The Session that spawned this Subagent, which `"Back"` and `Esc` return
    /// to; none for a peer-owned Subagent opened apart from its parent's
    /// tree, whose spawner this Client does not reach, where neither stands.
    pub parent: Option<SessionReference>,
    /// How many Delegations wait queued for the Subagent's current work to
    /// end, said beside its standing while any do.
    pub queued: usize,
    /// The Approval Posture it inherited, in plain words, where it has one:
    /// read, never chosen, since a Subagent's posture is its parent's. One a
    /// Posture Ceiling lowered says so after it.
    pub posture: Option<String>,
    /// Why it was lowered, where a Posture Ceiling did, naming whose: what
    /// explains the `(capped)` after it.
    pub why_posture_capped: Option<String>,
}

/// What a Subagent says of the Delegations waiting queued behind its work,
/// where any do: `N queued`.
pub fn queued_words(queued: usize) -> Option<String> {
    (queued > 0).then(|| format!("{queued} queued"))
}

impl SubagentBarReading {
    /// What the bar says of the Delegations waiting queued behind the
    /// Subagent's work, where any do.
    pub fn queued_words(&self) -> Option<String> {
        queued_words(self.queued)
    }

    /// Whether the bar renders a `"Stop"` button (enabled or disabled).
    pub const fn offers_stop(&self) -> bool {
        self.can_stop || self.stop_disabled
    }
}

/// One focusable entry across the Aside's Sections (Subagents and Changes).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum AsideItemKey {
    /// An entry in the Subagents Section.
    Session(SessionReference),
    /// A file entry in the Changes Section.
    ChangedFile(PathBuf),
}

/// Unified row focus across the Aside's Sections: follows the same entry by
/// key as rows move around it, and falls back to the nearest surviving entry
/// when its entry disappears.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AsideFocusState {
    focused: Option<AsideItemKey>,
    position: usize,
}

impl AsideFocusState {
    pub fn focused(&self) -> Option<&AsideItemKey> {
        self.focused.as_ref()
    }

    pub fn clear(&mut self) {
        self.focused = None;
        self.position = 0;
    }

    /// Seeds focus when the Aside takes the keys: stands on `current` (e.g.
    /// the open Session's entry) when present, otherwise the first entry.
    pub fn seed(&mut self, items: &[AsideItemKey], current: Option<&AsideItemKey>) {
        if items.is_empty() {
            self.focused = None;
            self.position = 0;
            return;
        }
        let index = current
            .and_then(|target| items.iter().position(|item| item == target))
            .unwrap_or(0);
        self.focused = Some(items[index].clone());
        self.position = index;
    }

    /// Resolves the focused entry against the current `items`, keeping focus
    /// on the same key where it survives or moving to the nearest surviving
    /// position where it does not.
    pub fn resolve(&mut self, items: &[AsideItemKey]) -> Option<usize> {
        let held = self.focused.as_ref()?;
        if let Some(index) = items.iter().position(|item| item == held) {
            self.position = index;
            return Some(index);
        }
        if items.is_empty() {
            return None;
        }
        let index = self.position.min(items.len() - 1);
        self.focused = Some(items[index].clone());
        self.position = index;
        Some(index)
    }

    /// Moves focus by `delta` across `items` as one list spanning all
    /// Sections, wrapping past either end.
    pub fn move_selection(
        &mut self,
        items: &[AsideItemKey],
        delta: isize,
        current: Option<&AsideItemKey>,
    ) -> Option<&AsideItemKey> {
        if items.is_empty() {
            return None;
        }
        let next = match self.resolve(items) {
            Some(index) => {
                let len = items.len() as isize;
                (index as isize + delta).rem_euclid(len) as usize
            }
            None => current
                .and_then(|target| items.iter().position(|item| item == target))
                .unwrap_or(0),
        };
        self.focused = Some(items[next].clone());
        self.position = next;
        self.focused.as_ref()
    }

    /// Re-keys focused Session entries when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(AsideItemKey::Session(reference)) = &mut self.focused {
            renames.apply_reference(reference);
        }
    }

    /// Clears focus if the focused Session lived on a removed Remote.
    pub fn forget_origin(&mut self, origin: &shaman_protocol::Outlook) {
        if matches!(
            self.focused,
            Some(AsideItemKey::Session(ref reference)) if reference.origin == *origin
        ) {
            self.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::Outlook;

    use super::*;

    fn entry() -> SessionReference {
        SessionReference::new(Outlook::Local, SessionId::new())
    }

    #[test]
    fn subagent_picker_opens_moves_reconciles_and_closes_when_empty() {
        let mut picker = SubagentPicker::default();
        assert!(!picker.open_over(&[]));
        assert!(!picker.is_open());

        let working = [entry(), entry(), entry()];
        assert!(picker.open_over(&working));
        assert!(picker.is_open());
        assert_eq!(picker.selected(), Some(&working[0]));

        picker.move_selection(&working, -1);
        assert_eq!(picker.selected(), Some(&working[2]));
        picker.move_selection(&working, 1);
        assert_eq!(picker.selected(), Some(&working[0]));

        picker.move_selection(&working, 1);
        picker.reconcile(&working[..1]);
        assert_eq!(picker.selected(), Some(&working[0]));

        picker.reconcile(&[]);
        assert!(!picker.is_open());
        assert_eq!(picker.selected(), None);
    }

    #[test]
    fn aside_focus_walks_across_sections_as_one_list_and_wraps() {
        let s1 = AsideItemKey::Session(entry());
        let s2 = AsideItemKey::Session(entry());
        let f1 = AsideItemKey::ChangedFile(PathBuf::from("src/a.rs"));
        let f2 = AsideItemKey::ChangedFile(PathBuf::from("src/b.rs"));
        let items = [s1.clone(), s2.clone(), f1.clone(), f2.clone()];

        let mut focus = AsideFocusState::default();
        focus.seed(&items, Some(&s2));
        assert_eq!(focus.focused(), Some(&s2));

        // Walks seamlessly from Subagents Section into Changes Section.
        assert_eq!(focus.move_selection(&items, 1, None), Some(&f1));
        assert_eq!(focus.move_selection(&items, 1, None), Some(&f2));
        // Wraps from end of Changes Section back to top of Subagents Section.
        assert_eq!(focus.move_selection(&items, 1, None), Some(&s1));
        // Wraps backwards from top of Subagents Section to bottom of Changes Section.
        assert_eq!(focus.move_selection(&items, -1, None), Some(&f2));

        // If the focused item vanishes, falls back to the nearest surviving item.
        let shorter = [s1.clone(), s2.clone(), f1.clone()];
        assert_eq!(focus.resolve(&shorter), Some(2));
        assert_eq!(focus.focused(), Some(&f1));
    }
}
