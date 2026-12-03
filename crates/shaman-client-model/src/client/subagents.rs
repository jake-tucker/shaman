//! Subagent tree, Subagent bar, Subagent Picker, band trail / `begun by`,
//! Sidebar highlight, and Aside unified-list focus readings on [`ClientModel`].

use std::time::Instant;

use shaman_protocol::{
    Activity, ActivityStatus, Author, Outlook, ProviderId, SessionReference, SessionSnapshot,
    SubagentTreeEntry, TurnStatus, Waiting,
};

use super::ClientModel;
use crate::{
    events::SubagentTreeEvent,
    status::WorkStanding,
    subagent_picker::{
        AsideFocusState, SubagentBarReading, SubagentBarStanding, SubagentPicker,
        SubagentPickerRow, SubagentPickerRowKind, working_subagents,
    },
    subagent_tree::{BegunByReading, SubagentTreeFollow, TrailCrumb, TreeNode},
    working::model_named,
};

impl ClientModel {
    /// The followed Subagent tree state for the open Session.
    pub fn subagent_tree(&self) -> &SubagentTreeFollow {
        &self.subagent_tree
    }

    /// The followed Subagent tree state, to drive directly in tests or
    /// fixtures.
    pub fn subagent_tree_mut(&mut self) -> &mut SubagentTreeFollow {
        &mut self.subagent_tree
    }

    /// The Subagent Picker's selection state.
    pub fn subagent_picker(&self) -> &SubagentPicker {
        &self.subagent_picker
    }

    /// The Subagent Picker's selection state, to drive.
    pub fn subagent_picker_mut(&mut self) -> &mut SubagentPicker {
        &mut self.subagent_picker
    }

    /// The Aside's unified list focus state across Sections.
    pub fn aside_focus(&self) -> &AsideFocusState {
        &self.aside_focus
    }

    /// The Aside's unified list focus state, to drive.
    pub fn aside_focus_mut(&mut self) -> &mut AsideFocusState {
        &mut self.aside_focus
    }

    /// The Session the per-tree subscription should be asked through for the
    /// open Session, or `None` on the Landing or after the tree's subscription
    /// ended.
    pub fn subagent_tree_request(&self) -> Option<SessionReference> {
        self.subagent_tree.tree_request(self.open.route())
    }

    /// Takes one event from the per-tree subscription asked through `through`,
    /// reconciling the Subagent Picker when the tree moves.
    pub(crate) fn receive_subagent_tree(
        &mut self,
        through: SessionReference,
        event: SubagentTreeEvent,
    ) -> bool {
        let open = self.open.route().cloned();
        let changed = self.subagent_tree.receive(through, event, open.as_ref());
        if changed {
            self.reconcile_subagent_picker();
        }
        changed
    }

    /// Notes that the open Session moved to `opened`, refreshing any ended
    /// tree subscription and closing the Subagent Picker.
    pub(crate) fn note_subagent_tree_opened(&mut self, opened: &SessionReference, now: Instant) {
        self.subagent_picker.close();
        self.subagent_tree.note_opened(opened, now);
    }

    /// Records brokered Subagents and Providers observed in the open Session's
    /// snapshot, and reconciles the Subagent Picker against what is working.
    pub(crate) fn note_open_snapshot_for_subagents(&mut self) {
        if let (Some(reference), Some(snapshot)) = (self.open.reference(), self.open.snapshot()) {
            self.subagent_tree.note_snapshot(reference, snapshot);
        }
        self.reconcile_subagent_picker();
    }

    /// The Session whose Sidebar row should carry the open-Session highlight:
    /// the top-level Session heading the open Subagent's tree, or — for a
    /// Subsession (or Subagent of a Subsession) — the heading Session (which
    /// its Sidekick's row stands for while Subsessions are hidden, falling back
    /// to the Sidekick itself when the Subsession is not listed).
    pub fn sidebar_highlight(&self) -> Option<SessionReference> {
        let open = self.open.route()?;
        if let Some(tree) = self.subagent_tree.tree_for(open)
            && let Some(heading) = tree.heading(open)
        {
            if heading != tree.top_level_reference()
                && (self.sidebar.hides_subsessions()
                    || self.sidebar.listed_session(&heading).is_none())
            {
                return Some(tree.top_level_reference());
            }
            return Some(heading);
        }
        if let Some(parent) = self.open_subagent_parent() {
            return Some(parent);
        }
        if self.sidebar.hides_subsessions()
            && let Some(snapshot) = self.open.snapshot()
            && let Some(Author::Sidekick { session_id, .. }) = snapshot.session.begun_by.as_ref()
        {
            return Some(SessionReference::new(open.origin.clone(), *session_id));
        }
        Some(open.clone())
    }

    /// The Session that directly spawned the open Subagent's Session, or
    /// `None` when the open Session is not a Subagent's.
    pub fn open_subagent_parent(&self) -> Option<SessionReference> {
        let open = self.open.reference()?;
        let parent_id = self.open.snapshot()?.session.parent?;
        Some(SessionReference::new(open.origin.clone(), parent_id))
    }

    /// Whether the open Session is a Subagent's Session.
    pub fn is_subagent_session(&self) -> bool {
        self.open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.is_subagent())
    }

    /// The band's trail of ancestor Sessions above the open Subagent's Session,
    /// from the top-level Session down to the Subagent's direct parent. Empty
    /// when the open Session is not a Subagent's.
    pub fn band_trail(&self) -> Vec<TrailCrumb> {
        let (Some(open), Some(snapshot)) = (self.open.reference(), self.open.snapshot()) else {
            return Vec::new();
        };
        if !snapshot.session.is_subagent() {
            return Vec::new();
        }
        if let Some(tree) = self.subagent_tree.tree_for(open) {
            let trail = tree.trail_for(open);
            if !trail.is_empty() {
                return trail;
            }
        }
        let Some(parent_id) = snapshot.session.parent else {
            return Vec::new();
        };
        let parent_ref = SessionReference::new(open.origin.clone(), parent_id);
        let title = self
            .sidebar
            .listed_session(&parent_ref)
            .map(|listed| one_spaced(listed.title()))
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "Parent session".to_owned());
        vec![TrailCrumb {
            reference: parent_ref,
            title,
        }]
    }

    /// What the band says beside a Subsession's Title about the Sidekick that
    /// began it (`begun by …`). None for a Subagent's Session, a normal
    /// Session, or a Session a Sidekick only acted on.
    pub fn band_begun_by(&self) -> Option<BegunByReading> {
        let open = self.open.reference()?;
        let snapshot = self.open.snapshot()?;
        if snapshot.session.is_subagent() {
            return None;
        }
        if let Some(tree) = self.subagent_tree.tree_for(open)
            && let Some(crumb) = tree.begun_by_for(open)
        {
            return Some(if self.has_departed(&crumb.reference) {
                BegunByReading::LabelOnly(crumb.title)
            } else {
                BegunByReading::Clickable(crumb)
            });
        }
        match snapshot.session.begun_by.as_ref()? {
            Author::Sidekick { session_id, title } => {
                let reference = SessionReference::new(open.origin.clone(), *session_id);
                let title = one_spaced(title);
                let title = if title.is_empty() {
                    "Sidekick".to_owned()
                } else {
                    title
                };
                Some(if self.has_departed(&reference) {
                    BegunByReading::LabelOnly(title)
                } else {
                    BegunByReading::Clickable(TrailCrumb { reference, title })
                })
            }
            Author::PeerSidekick { peer, .. } => {
                let peer = one_spaced(peer);
                let label = if peer.is_empty() {
                    "a sidekick on a remote".to_owned()
                } else {
                    format!("a sidekick on {peer}")
                };
                Some(BegunByReading::LabelOnly(label))
            }
            Author::Unknown => None,
        }
    }

    /// What stands in the composer's place while a Subagent's Session is open;
    /// `None` for top-level Sessions, Subsessions, or while nothing is loaded.
    pub fn subagent_bar(&self) -> Option<SubagentBarReading> {
        let open = self.open.reference()?;
        let snapshot = self.open.snapshot()?;
        let parent_id = snapshot.session.parent?;
        let parent = SessionReference::new(open.origin.clone(), parent_id);
        let entry = self
            .subagent_tree
            .tree_for(open)
            .and_then(|tree| tree.subagent_entry(open));

        let name = entry
            .map(|e| e.name.trim())
            .filter(|n| !n.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "Subagent".to_owned());

        let model = entry
            .and_then(|e| e.model.as_ref())
            .or_else(|| evidenced_subagent_model(snapshot))
            .map(|m| model_named(m).to_owned());

        let working = snapshot.working_since().is_some()
            || entry.is_some_and(|e| !e.unanswered && e.status == ActivityStatus::Active);
        let monitoring = !working
            && (snapshot.monitoring_since().is_some()
                || entry.is_some_and(|e| !e.unanswered && e.monitoring_since.is_some()));

        let latest_status = entry
            .filter(|e| !e.unanswered)
            .map(|e| e.status)
            .or_else(|| latest_turn_activity_status(snapshot));

        let marker = if working {
            WorkStanding::Running
        } else {
            latest_status
                .and_then(WorkStanding::of_status)
                .unwrap_or(WorkStanding::Done)
        };

        // The open Session is the Subagent's own, so its snapshot says what
        // waits in it, and its tree entry only until the snapshot does.
        let waiting = if self.interventions_are_held() {
            None
        } else {
            let own = Waiting::counted(
                snapshot.pending_approvals.len(),
                self.pending_questionnaire_count(),
            );
            if own.is_empty() {
                entry
                    .filter(|e| !e.unanswered)
                    .and_then(SubagentTreeEntry::waits)
            } else {
                Some(own)
            }
        };

        let unreachable = self.open_session_unreachable_remote().is_some();
        let standing = if let Some(waiting) = waiting {
            SubagentBarStanding::NeedsIntervention(waiting)
        } else if working {
            SubagentBarStanding::Working {
                since: (!unreachable)
                    .then(|| {
                        snapshot
                            .working_since()
                            .or_else(|| entry.and_then(|e| e.working_since))
                    })
                    .flatten(),
            }
        } else if monitoring {
            SubagentBarStanding::Monitoring
        } else {
            match latest_status {
                Some(ActivityStatus::Failed) => SubagentBarStanding::Failed,
                Some(ActivityStatus::Interrupted) => SubagentBarStanding::Stopped,
                _ => SubagentBarStanding::Completed,
            }
        };

        let offers_stop = working
            && self.subagent_tree.can_stop_entry(
                open,
                Some(open),
                Some(snapshot),
                self.stops_alone(),
            );
        let can_stop = offers_stop && !unreachable;
        let stop_disabled = offers_stop && unreachable;

        Some(SubagentBarReading {
            marker,
            name,
            model,
            standing,
            has_working_subagents: self.has_working_subagents_for_picker(),
            can_stop,
            stop_disabled,
            parent,
        })
    }

    /// Whether any working Sessions a Sidekick has a hand in stand beneath the
    /// open Session.
    pub fn sessions_beneath_working(&self) -> bool {
        self.open
            .route()
            .is_some_and(|open| !self.subagent_tree.working_sessions_beneath(open).is_empty())
    }

    /// The working entries the Subagent Picker lists over the open Session,
    /// preserving the tree they spawned in. Includes working Subagents at any
    /// depth beneath the open Session and, in a Sidekick's own Session, the
    /// working Sessions the Sidekick has a hand in.
    pub fn subagent_picker_rows(&self) -> Vec<SubagentPickerRow> {
        let Some(open) = self.open.reference() else {
            return Vec::new();
        };
        let snapshot = self.open.snapshot();

        if let Some(tree) = self.subagent_tree.tree_for(open) {
            let items = tree.working_subtree_beneath(open);
            if !items.is_empty() {
                return items
                    .into_iter()
                    .map(|item| {
                        let unreachable = self.connection.is_unreachable(&item.reference.origin);
                        let offers_stop = self.subagent_tree.can_stop_entry(
                            &item.reference,
                            Some(open),
                            snapshot,
                            self.stops_alone(),
                        );
                        let stoppable = offers_stop && !unreachable;
                        let stop_disabled = offers_stop && unreachable;
                        let kind = match item.node {
                            TreeNode::Subagent(entry) => {
                                // What the tree says waits, where it says
                                // the kind; else what the open Session knows
                                // of its Subagents' Interventions; else that
                                // something waits, if the tree says so.
                                let said = entry.waits();
                                let known = (!self.interventions_are_held()
                                    && item.reference.origin == open.origin)
                                    .then_some(snapshot)
                                    .flatten()
                                    .map(|s| s.waiting_in_subagent(entry.session_id))
                                    .filter(|known| !known.is_empty());
                                let waiting = match (said, known) {
                                    (Some(said), _) if !said.is_empty() => Some(said),
                                    (_, Some(known)) => Some(known),
                                    (said, None) => said,
                                }
                                .filter(|_| !unreachable);
                                SubagentPickerRowKind::Subagent {
                                    name: entry.name.clone(),
                                    title: entry.title.clone(),
                                    model: entry.model.as_ref().map(|m| model_named(m).to_owned()),
                                    waiting,
                                    stoppable,
                                    stop_disabled,
                                }
                            }
                            TreeNode::Session(session) => {
                                let workspace_name =
                                    if session.workspace_path.as_os_str().is_empty() {
                                        String::new()
                                    } else {
                                        self.checkouts_and_paths.workspace_name(
                                            &item.reference.origin,
                                            &session.workspace_path,
                                        )
                                    };
                                let workspace_icon = session
                                    .workspace_icon
                                    .as_deref()
                                    .and_then(shaman_icons::glyph)
                                    .unwrap_or(shaman_icons::FOLDER);
                                SubagentPickerRowKind::Session {
                                    title: session.title.clone(),
                                    remote: item
                                        .reference
                                        .origin
                                        .remote_name()
                                        .map(ToOwned::to_owned),
                                    workspace_name,
                                    workspace_icon,
                                    provider: session.provider.clone(),
                                    model: session
                                        .model
                                        .as_ref()
                                        .map(|m| model_named(m).to_owned()),
                                    waiting: session.waits().filter(|_| !unreachable),
                                    subsession: session.subsession,
                                    stoppable,
                                    stop_disabled,
                                }
                            }
                        };
                        SubagentPickerRow {
                            session: item.reference,
                            continues: item.continues,
                            last: item.last,
                            kind,
                        }
                    })
                    .collect();
            }
        }

        // Fallback before the per-tree subscription arrives: direct working
        // Subagents read off the open Session's snapshot.
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let held = self.interventions_are_held();
        let working = working_subagents(snapshot);
        let total = working.len();
        let unreachable = self.connection.is_unreachable(&open.origin);
        working
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let reference = SessionReference::new(open.origin.clone(), entry.session_id);
                let offers_stop = entry.brokered
                    || self.subagent_tree.can_stop_entry(
                        &reference,
                        Some(open),
                        Some(snapshot),
                        self.stops_alone(),
                    );
                let stoppable = offers_stop && !unreachable;
                let stop_disabled = offers_stop && unreachable;
                SubagentPickerRow {
                    session: reference,
                    continues: Vec::new(),
                    last: index + 1 == total,
                    kind: SubagentPickerRowKind::Subagent {
                        name: entry.name.to_owned(),
                        title: entry.description.to_owned(),
                        model: entry.model.map(|m| model_named(m).to_owned()),
                        waiting: {
                            let waiting = Waiting::counted(
                                entry.pending_approvals,
                                entry.pending_questionnaires,
                            );
                            (!held && !unreachable && !waiting.is_empty()).then_some(waiting)
                        },
                        stoppable,
                        stop_disabled,
                    },
                }
            })
            .collect()
    }

    /// Whether there is at least one working Subagent (or working Sidekick
    /// Session) beneath the open Session for the Subagent Picker to browse.
    pub fn has_working_subagents_for_picker(&self) -> bool {
        !self.subagent_picker_rows().is_empty()
    }

    /// Opens the Subagent Picker over the open Session's working Subagents.
    /// Returns `true` if opened, `false` when nothing is working (inert).
    pub fn open_subagent_picker(&mut self) -> bool {
        let working: Vec<SessionReference> = self
            .subagent_picker_rows()
            .into_iter()
            .map(|row| row.session)
            .collect();
        self.subagent_picker.open_over(&working)
    }

    /// Moves the Subagent Picker's selection by `distance`, wrapping at ends.
    pub fn move_subagent_picker(&mut self, distance: isize) -> bool {
        let working: Vec<SessionReference> = self
            .subagent_picker_rows()
            .into_iter()
            .map(|row| row.session)
            .collect();
        self.subagent_picker.move_selection(&working, distance)
    }

    /// Closes the Subagent Picker.
    pub fn close_subagent_picker(&mut self) {
        self.subagent_picker.close();
    }

    /// Reconciles the Subagent Picker against what is still working, moving
    /// off settled entries and closing when none remain.
    pub fn reconcile_subagent_picker(&mut self) {
        if !self.subagent_picker.is_open() {
            return;
        }
        let working: Vec<SessionReference> = self
            .subagent_picker_rows()
            .into_iter()
            .map(|row| row.session)
            .collect();
        self.subagent_picker.reconcile(&working);
    }

    /// Whether `target` (a working Subagent or working Sidekick Session) can
    /// be stopped from the Aside or picker right now.
    pub fn can_stop_entry(&self, target: &SessionReference) -> bool {
        if self.connection.is_unreachable(&target.origin) {
            return false;
        }
        self.entry_offers_stop(target)
    }

    /// Whether `target` structurally offers a Stop button (ignoring whether its
    /// Remote is currently Unreachable, so the button can stand disabled where
    /// it stands while Unreachable).
    pub fn entry_offers_stop(&self, target: &SessionReference) -> bool {
        self.subagent_tree.can_stop_entry(
            target,
            self.open.reference(),
            self.open.snapshot(),
            self.stops_alone(),
        )
    }

    /// Whether a Provider on an Origin stops one of its Subagents on its own,
    /// as that Origin's catalog declares.
    fn stops_alone(&self) -> impl Fn(&Outlook, &ProviderId) -> bool + '_ {
        |origin, provider| {
            self.model_picker
                .capabilities_on(origin, provider)
                .supports_subagent_stop
        }
    }

    /// Whether `target` is a Subagent entry in the currently followed tree or
    /// spawned directly by the open Session's Transcript (as opposed to a
    /// top-level Session or Subsession).
    pub fn is_subagent_in_tree(&self, target: &SessionReference) -> bool {
        if self
            .open
            .route()
            .and_then(|open| self.subagent_tree.tree_for(open))
            .is_some_and(|tree| tree.subagent_entry(target).is_some())
        {
            return true;
        }
        self.open
            .reference()
            .filter(|open| open.origin == target.origin)
            .and_then(|_| self.open.snapshot())
            .is_some_and(|snapshot| {
                snapshot.activities.iter().any(|activity| {
                    matches!(
                        activity,
                        Activity::Subagent { session_id, .. } if *session_id == target.session_id
                    )
                })
            })
    }

    /// Where `target` on a Remote is known to work according to the Sidekick's
    /// followed tree, if any.
    pub fn remote_tree_entry_workspace(
        &self,
        target: &SessionReference,
    ) -> Option<Option<&std::path::Path>> {
        self.subagent_tree.remote_entry_workspace(target)
    }

    /// Whether `origin` is a Remote currently answering (not Unreachable).
    pub fn is_origin_reachable(&self, origin: &Outlook) -> bool {
        !self.connection.is_unreachable(origin)
    }
}

fn one_spaced(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn evidenced_subagent_model(snapshot: &SessionSnapshot) -> Option<&shaman_protocol::ModelId> {
    if let Some(current) = &snapshot.current_model {
        return Some(&current.model.actual);
    }
    snapshot.activities.iter().rev().find_map(|activity| {
        if let Activity::ModelCalls { calls, .. } = activity {
            calls.last().map(|call| &call.actual)
        } else {
            None
        }
    })
}

fn latest_turn_activity_status(snapshot: &SessionSnapshot) -> Option<ActivityStatus> {
    snapshot.turns.last().map(|turn| match turn.status {
        TurnStatus::Active => ActivityStatus::Active,
        TurnStatus::Completed => ActivityStatus::Completed,
        TurnStatus::Failed => ActivityStatus::Failed,
        TurnStatus::Interrupted => ActivityStatus::Interrupted,
        TurnStatus::Unknown => ActivityStatus::Unknown,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use shaman_protocol::{
        ActivityStatus, ExecutionDirectory, ModelAvailability, Outlook, ProviderId, Remote,
        RemoteStatus, Session, SessionId, SessionReference, SessionRevision, SessionSnapshot,
        SessionStatus, SessionTimestamp, SubagentTreeEntry, SubagentTreeRevision,
        SubagentTreeSession, SubagentTreeSnapshot, SubagentTreeTopLevel, Workspace,
    };

    use crate::{
        client::ClientModel,
        entrance::{ClientEvent, ReaderAct},
        events::{ManagedEvent, SubagentTreeEvent},
        keys::Moment,
        subagent_picker::AsideItemKey,
    };

    fn moment() -> Moment {
        Moment {
            now: Instant::now(),
            sessions_beneath_working: false,
        }
    }

    fn blank_snapshot(session_id: SessionId, title: &str) -> SessionSnapshot {
        SessionSnapshot {
            title: title.to_owned(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill: None,
                prompt_cache: None,
                id: session_id,
                execution_directory: ExecutionDirectory {
                    path: PathBuf::from("."),
                },
                workspace: Workspace::directory(PathBuf::from(".")),
                agent_selection: None,
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: None,
                status: SessionStatus::Active,
                working_since: Some(SessionTimestamp(1_000)),
                monitoring_since: None,
                parent: None,
                begun_by: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: Vec::new(),
            messages: Vec::new(),
            activities: Vec::new(),
            transcript: Vec::new(),
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: SessionRevision(0),
            watches: Vec::new(),
            attachments: Vec::new(),
            waiting_on_subagents: None,
            current_model: None,
        }
    }

    #[test]
    fn removing_a_remote_purges_subagent_tree_picker_aside_focus_and_catalog_origins() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let studio = Outlook::Remote("studio".to_owned());

        // Pair `studio` first.
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                name: "studio".to_owned(),
                fingerprint: "fp-studio".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
            }])),
            moment: moment(),
        });

        // Case 1: Remote's own tree, picker, and aside_focus are purged when `studio` is removed.
        let _ = model.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(studio.clone())));
        let top_id = SessionId::new();
        let child_id = SessionId::new();
        let top_ref = SessionReference::new(studio.clone(), top_id);
        let child_ref = SessionReference::new(studio.clone(), child_id);
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            top_ref.clone(),
            moment(),
        )));
        let _ = model.apply(ClientEvent::SessionAttached {
            snapshot: Box::new(blank_snapshot(top_id, "Studio work")),
            moment: moment(),
        });
        let _ = model.apply(ClientEvent::SubagentTree {
            through: top_ref.clone(),
            event: SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: SubagentTreeTopLevel {
                    session_id: top_id,
                    title: "Studio work".to_owned(),
                    title_pending: false,
                    working_since: Some(SessionTimestamp(1_000)),
                    monitoring_since: None,
                    status: Some(ActivityStatus::Active),
                    worked_ms: None,
                    own_working_since: Some(SessionTimestamp(1_000)),
                    needs_intervention: false,
                    waiting: Default::default(),
                    sidekick: false,
                    workspace_path: PathBuf::from("."),
                    workspace_icon: None,
                    provider: Some(ProviderId::new("claude")),
                    model: None,
                },
                subagents: vec![SubagentTreeEntry {
                    session_id: child_id,
                    origin: None,
                    origin_fingerprint: None,
                    unanswered: false,
                    parent_session_id: top_id,
                    spawn_order: 0,
                    name: "Scout".to_owned(),
                    title: "Inspect studio".to_owned(),
                    model: None,
                    status: ActivityStatus::Active,
                    worked_ms: None,
                    working_since: Some(SessionTimestamp(1_000)),
                    monitoring_since: None,
                    needs_intervention: false,
                    waiting: Default::default(),
                }],
                sessions: Vec::new(),
            }),
        });
        assert!(model.open_subagent_picker());
        model
            .aside_focus_mut()
            .seed(&[AsideItemKey::Session(child_ref.clone())], None);
        assert!(model.subagent_tree().tree_for(&top_ref).is_some());
        assert!(model.subagent_picker().is_open());
        assert!(model.aside_focus().focused().is_some());

        // Remove `studio`.
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(Vec::new())),
            moment: moment(),
        });
        assert!(model.subagent_tree().tree_for(&top_ref).is_none());
        assert!(!model.subagent_picker().is_open());
        assert!(model.aside_focus().focused().is_none());
        assert!(model.subagent_tree().catalog_origins().is_empty());

        // Case 2: Re-pair `studio`, open a Local Sidekick tree holding a `studio` Subsession,
        // then remove `studio` -> `studio` entry and `catalog_origins()` are purged.
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                name: "studio".to_owned(),
                fingerprint: "fp-studio".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
            }])),
            moment: moment(),
        });
        let sidekick_id = SessionId::new();
        let remote_sub_id = SessionId::new();
        let sidekick_ref = SessionReference::new(Outlook::Local, sidekick_id);
        let remote_sub_ref = SessionReference::new(studio.clone(), remote_sub_id);
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            sidekick_ref.clone(),
            moment(),
        )));
        let _ = model.apply(ClientEvent::SessionAttached {
            snapshot: Box::new(blank_snapshot(sidekick_id, "Sidekick")),
            moment: moment(),
        });
        let _ = model.apply(ClientEvent::SubagentTree {
            through: sidekick_ref.clone(),
            event: SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: SubagentTreeTopLevel {
                    session_id: sidekick_id,
                    title: "Sidekick".to_owned(),
                    title_pending: false,
                    working_since: Some(SessionTimestamp(1_000)),
                    monitoring_since: None,
                    status: Some(ActivityStatus::Active),
                    worked_ms: None,
                    own_working_since: Some(SessionTimestamp(1_000)),
                    needs_intervention: false,
                    waiting: Default::default(),
                    sidekick: true,
                    workspace_path: PathBuf::from("."),
                    workspace_icon: None,
                    provider: Some(ProviderId::new("claude")),
                    model: None,
                },
                subagents: Vec::new(),
                sessions: vec![SubagentTreeSession {
                    session_id: remote_sub_id,
                    origin: Some("studio".to_owned()),
                    origin_fingerprint: Some("fp-studio".to_owned()),
                    unanswered: false,
                    unconfirmed: false,
                    subagents_unshown: false,
                    title: "Remote work".to_owned(),
                    subsession: true,
                    workspace_path: PathBuf::from("."),
                    workspace_icon: None,
                    provider: Some(ProviderId::new("claude")),
                    model: None,
                    status: Some(ActivityStatus::Active),
                    worked_ms: None,
                    working_since: Some(SessionTimestamp(1_000)),
                    monitoring_since: None,
                    needs_intervention: false,
                    waiting: Default::default(),
                    acted_at: SessionTimestamp(1_000),
                }],
            }),
        });
        assert!(model.subagent_tree().catalog_origins().contains(&studio));
        assert!(model.open_subagent_picker());
        model
            .aside_focus_mut()
            .seed(&[AsideItemKey::Session(remote_sub_ref)], None);

        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(Vec::new())),
            moment: moment(),
        });
        assert!(!model.subagent_tree().catalog_origins().contains(&studio));
        assert!(!model.subagent_picker().is_open());
        assert!(model.aside_focus().focused().is_none());
    }
}
