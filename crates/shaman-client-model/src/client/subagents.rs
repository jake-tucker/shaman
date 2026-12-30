//! Subagent tree, Subagent bar, Subagent Picker, band trail, Sidebar
//! highlight, and Aside unified-list focus readings on [`ClientModel`].

use std::time::Instant;

use shaman_protocol::{
    Activity, ActivityStatus, Origin, ProviderId, SessionReference, SessionSnapshot,
    SubagentTreeEntry, TurnStatus, Waiting,
};

use super::ClientModel;
use crate::{
    events::SubagentTreeEvent,
    model_picker::posture_plain_words,
    pairings::Named,
    remote_access::{capped_posture_words, subagent_capped_tooltip},
    status::WorkStanding,
    subagent_picker::{
        AsideFocusState, SubagentBarReading, SubagentBarStanding, SubagentPicker,
        SubagentPickerRow, SubagentPickerRowKind, working_subagents,
    },
    subagent_tree::{SubagentTreeFollow, TrailCrumb},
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

    /// Notes that the open Session moved to `opened`, its tree to be asked
    /// through `tree` where given, refreshing any ended tree subscription and
    /// closing the Subagent Picker.
    pub(crate) fn note_subagent_tree_opened(
        &mut self,
        opened: &SessionReference,
        tree: Option<&SessionReference>,
        now: Instant,
    ) {
        self.subagent_picker.close();
        self.subagent_tree.note_opened_through(opened, tree, now);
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
    /// the top-level Session heading the open Subagent's tree, or the open
    /// Session's own where it heads one.
    pub fn sidebar_highlight(&self) -> Option<SessionReference> {
        let open = self.open.route()?;
        if let Some(tree) = self.subagent_tree.tree_for(open) {
            return Some(tree.top_level_reference());
        }
        if let Some(parent) = self.open_subagent_parent() {
            return Some(parent);
        }
        Some(open.clone())
    }

    /// A manual Settle may name the open session itself or the sidebar row
    /// heading the tree being viewed. A catalog update alone never leaves it.
    pub fn leaves_on_settlement(&self, session: &SessionReference) -> bool {
        self.open.route() == Some(session) || self.sidebar_highlight().as_ref() == Some(session)
    }

    /// The Session that directly spawned the open Subagent's Session, on
    /// whichever Server it lives: where the followed tree holds the open
    /// Session, the spawner its entry names there — so stepping back walks
    /// across Servers, from a Subagent spawned on a Remote to the remote
    /// Subagent that spawned it, and from that to its parent here — and
    /// otherwise the parent its own Session names on its own Server. `None`
    /// when the open Session is not a Subagent's, and for a peer-owned
    /// remote Subagent opened apart from its parent's tree, whose spawner
    /// this Client does not reach through it.
    pub fn open_subagent_parent(&self) -> Option<SessionReference> {
        let open = self.open.reference()?;
        if let Some(parent) = self
            .subagent_tree
            .tree_for(open)
            .and_then(|tree| tree.parent_reference_of(open))
        {
            return Some(parent);
        }
        let parent_id = self.open.snapshot()?.session.parent?;
        Some(SessionReference::new(open.origin.clone(), parent_id))
    }

    /// The name the open Session's Server knows the Peer that owns it by,
    /// where it is a peer-owned Subagent opened apart from its parent's tree:
    /// what the reader is told of whose it is, there being no parent this
    /// Client reaches to return to.
    pub fn subagent_from_peer(&self) -> Option<&str> {
        if self.open_subagent_parent().is_some() {
            return None;
        }
        self.open
            .snapshot()?
            .session
            .remote_parent
            .as_ref()
            .map(|remote_parent| remote_parent.peer_name.as_str())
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
        let Some(parent_ref) = self.open_subagent_parent() else {
            return Vec::new();
        };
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

    /// What stands in the composer's place while a Subagent's Session is open;
    /// `None` for top-level Sessions, or while nothing is loaded.
    pub fn subagent_bar(&self) -> Option<SubagentBarReading> {
        let open = self.open.reference()?;
        let snapshot = self.open.snapshot()?;
        if !snapshot.session.is_subagent() {
            return None;
        }
        let parent = self.open_subagent_parent();
        let entry = self
            .subagent_tree
            .tree_for(open)
            .and_then(|tree| tree.subagent_entry(open));

        // Named as its tree names it, else as the Peer's Delegation named a
        // peer-owned one, which its own Session keeps.
        let name = entry
            .map(|e| e.name.trim())
            .or_else(|| {
                snapshot
                    .session
                    .remote_parent
                    .as_ref()
                    .and_then(|parent| parent.subagent_name.as_deref())
                    .map(str::trim)
            })
            .filter(|n| !n.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "Subagent".to_owned());

        let model = entry
            .and_then(|e| Some((e.provider.as_ref(), e.model.as_ref()?)))
            .or_else(|| {
                let attribution = evidenced_subagent_model(snapshot)?;
                Some((Some(&attribution.provider), &attribution.actual))
            })
            .map(|(provider, model)| {
                self.model_picker
                    .actual_model_display_name_on(&open.origin, provider, model)
            });

        let working = snapshot.working_since().is_some()
            || entry.is_some_and(|e| !e.unanswered && e.status == ActivityStatus::Active);
        let monitoring = !working
            && (snapshot.monitoring_since().is_some()
                || entry.is_some_and(|e| !e.unanswered && e.monitoring_since.is_some()));

        let latest_status = entry
            .filter(|e| !e.unanswered)
            .map(|e| e.status)
            .or_else(|| latest_turn_activity_status(snapshot));

        let marker = if working || monitoring {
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
                crate::questionnaire::pending(snapshot).count(),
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
        let refused = self.acts_on_origin_are_refused(&open.origin);
        let can_stop = offers_stop && !refused;
        let stop_disabled = offers_stop && refused;

        let posture = snapshot.session.approval_posture.as_ref();
        Some(SubagentBarReading {
            marker,
            name,
            model,
            standing,
            has_working_subagents: self.has_subagents_to_browse(),
            can_stop,
            stop_disabled,
            parent,
            queued: snapshot.queued_delegations,
            posture: posture.map(|posture| {
                if posture.clamped {
                    capped_posture_words(&posture.value)
                } else {
                    posture_plain_words(&posture.value)
                }
            }),
            why_posture_capped: posture.filter(|posture| posture.clamped).map(|_| {
                // On a Remote it is this side that is held to a limit, and on
                // this machine the Peer the Subagent, or the one that spawned
                // it here, works for.
                let heading = || {
                    let top = self.subagent_tree.tree_for(open)?.top_level();
                    top.remote_parent.as_ref()
                };
                let owner = open.origin.remote_name().or_else(|| {
                    let parent = snapshot.session.remote_parent.as_ref().or_else(heading);
                    parent.map(|parent| parent.peer_name.as_str())
                });
                subagent_capped_tooltip(owner.unwrap_or("a peer"))
            }),
        })
    }

    /// The working Subagents the Subagent Picker lists over the open Session,
    /// at any depth beneath it, preserving the tree they spawned in.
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
                        let paired = item.reach.origin().is_some();
                        let offers_stop = paired
                            && self.subagent_tree.can_stop_entry(
                                &item.reference,
                                Some(open),
                                snapshot,
                                self.stops_alone(),
                            );
                        let refused = self.acts_on_origin_are_refused(&item.reference.origin);
                        let stoppable = offers_stop && !refused;
                        let stop_disabled = offers_stop && refused;
                        let entry = item.node;
                        // What the tree says waits, where it says the kind;
                        // else what the open Session knows of its Subagents'
                        // Interventions; else that something waits, if the
                        // tree says so.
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
                        // One this Client cannot reach names no Model: it
                        // says why in its stead, as its Aside entry does.
                        let kind = SubagentPickerRowKind::Subagent {
                            name: entry.name.clone(),
                            title: entry.title.clone(),
                            model: entry.model.as_ref().filter(|_| paired).cloned(),
                            provider: entry.provider.clone(),
                            waiting,
                            location: tree.location_beneath_parent(entry),
                            reach: item.reach,
                            stoppable,
                            stop_disabled,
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
        // Subagents read off the open Session's snapshot, each on the Server
        // its row names as this Client reaches it.
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let held = self.interventions_are_held();
        let pairings = self.remotes.pairings();
        let working = working_subagents(snapshot);
        let total = working.len();
        working
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let reach = pairings.reach(Named {
                    heading: &open.origin,
                    origin: entry.origin,
                    origin_fingerprint: entry.origin_fingerprint,
                });
                let lives_on = reach
                    .origin()
                    .cloned()
                    .unwrap_or_else(|| Origin::Remote(entry.origin.unwrap_or_default().to_owned()));
                let reference = SessionReference::new(lives_on, entry.session_id);
                let paired = reach.origin().is_some();
                let unreachable = self.connection.is_unreachable(&reference.origin);
                let offers_stop = paired
                    && (entry.brokered
                        || self.subagent_tree.can_stop_entry(
                            &reference,
                            Some(open),
                            Some(snapshot),
                            self.stops_alone(),
                        ));
                let refused = self.acts_on_origin_are_refused(&reference.origin);
                let stoppable = offers_stop && !refused;
                let stop_disabled = offers_stop && refused;
                SubagentPickerRow {
                    session: reference,
                    continues: Vec::new(),
                    last: index + 1 == total,
                    kind: SubagentPickerRowKind::Subagent {
                        name: entry.name.to_owned(),
                        title: entry.description.to_owned(),
                        model: entry.model.filter(|_| paired).cloned(),
                        provider: None,
                        waiting: {
                            let waiting = Waiting::counted(
                                entry.pending_approvals,
                                entry.pending_questionnaires,
                            );
                            (!held && !unreachable && !waiting.is_empty()).then_some(waiting)
                        },
                        location: None,
                        reach,
                        stoppable,
                        stop_disabled,
                    },
                }
            })
            .collect()
    }

    /// The rows of the Subagent Picker choosing opens, as the picker's
    /// selection walks them: a row on a Server this Client holds no Pairing
    /// with stands among them unchosen.
    fn subagent_picker_choices(&self) -> Vec<SessionReference> {
        self.subagent_picker_rows()
            .into_iter()
            .filter(SubagentPickerRow::opens)
            .map(|row| row.session)
            .collect()
    }

    /// Whether the Subagent Picker has a row to browse: a working Subagent at
    /// any depth beneath the open Session, as [`Self::subagent_picker_rows`]
    /// lists them, that choosing opens.
    pub fn has_subagents_to_browse(&self) -> bool {
        !self.subagent_picker_choices().is_empty()
    }

    /// Opens the Subagent Picker over the open Session's working Subagents.
    /// Returns `true` if opened, `false` when nothing is working (inert).
    pub fn open_subagent_picker(&mut self) -> bool {
        let working = self.subagent_picker_choices();
        self.subagent_picker.open_over(&working)
    }

    /// Moves the Subagent Picker's selection by `distance`, wrapping at ends.
    pub fn move_subagent_picker(&mut self, distance: isize) -> bool {
        let working = self.subagent_picker_choices();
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
        let working = self.subagent_picker_choices();
        self.subagent_picker.reconcile(&working);
    }

    /// Whether `target`, a working or Monitoring Subagent, can be stopped from
    /// the Aside or picker right now.
    pub fn can_stop_entry(&self, target: &SessionReference) -> bool {
        if self.acts_on_origin_are_refused(&target.origin) {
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
    fn stops_alone(&self) -> impl Fn(&Origin, &ProviderId) -> bool + '_ {
        |origin, provider| {
            self.model_picker
                .capabilities_on(origin, provider)
                .supports_subagent_stop
        }
    }

    /// Whether `target` is a Subagent entry in the currently followed tree or
    /// spawned directly by the open Session's Transcript (as opposed to a
    /// top-level Session).
    pub fn is_subagent_in_tree(&self, target: &SessionReference) -> bool {
        if self
            .open
            .route()
            .and_then(|open| self.subagent_tree.tree_for(open))
            .is_some_and(|tree| tree.subagent_entry(target).is_some())
        {
            return true;
        }
        self.transcript_subagent_reach(target.session_id)
            .is_some_and(|reach| reach.origin() == Some(&target.origin))
    }

    /// Where the Subagent `session_id`, spawned by a row of the open
    /// Session's Transcript, lives as this Client reaches it: on the open
    /// Session's own Server, on the Server the row's key names under this
    /// Client's own name for it, or on one it holds no Pairing with, which
    /// the row says it cannot open. `None` where no row spawned it.
    pub fn transcript_subagent_reach(
        &self,
        session_id: shaman_protocol::SessionId,
    ) -> Option<crate::pairings::Reach> {
        let open = self.open.reference()?;
        let row = self.open.snapshot()?.activities.iter().find(|activity| {
            matches!(activity, Activity::Subagent { session_id: spawned, .. } if *spawned == session_id)
        })?;
        Some(
            self.remotes
                .pairings()
                .reach(Named::spawned_by(&open.origin, row)?),
        )
    }

    /// Whether `origin` is a Remote currently answering (not Unreachable).
    pub fn is_origin_reachable(&self, origin: &Origin) -> bool {
        !self.connection.is_unreachable(origin)
    }
}

fn one_spaced(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn evidenced_subagent_model(
    snapshot: &SessionSnapshot,
) -> Option<&shaman_protocol::ModelAttribution> {
    if let Some(current) = &snapshot.current_model {
        return Some(&current.model);
    }
    snapshot.activities.iter().rev().find_map(|activity| {
        if let Activity::ModelCalls { calls, .. } = activity {
            calls.last()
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
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::time::Instant;

    use shaman_protocol::{
        Activity, ActivityStatus, ExecutionDirectory, ModelAvailability, Origin, ProviderId,
        Remote, RemoteStatus, Session, SessionId, SessionReference, SessionRevision,
        SessionSnapshot, SessionStatus, SessionTimestamp, SubagentTreeEntry, SubagentTreeRevision,
        SubagentTreeSnapshot, SubagentTreeTopLevel, Workspace,
    };

    use crate::{
        client::ClientModel,
        entrance::{ClientEvent, ReaderAct},
        events::{ManagedEvent, SubagentTreeEvent},
        fixtures::{paired as remote, remote_entry},
        pairings::Reach,
        subagent_picker::{AsideItemKey, SubagentPickerRow, SubagentPickerRowKind},
        subagent_tree::EntryLocation,
    };

    fn blank_snapshot(session_id: SessionId, title: &str) -> SessionSnapshot {
        SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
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
                remote_parent: None,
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
            running_subagents: 0,
            current_model: None,
            queued_delegations: 0,
        }
    }

    #[test]
    fn removing_a_remote_purges_subagent_tree_picker_aside_focus_and_catalog_origins() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let studio = Origin::Remote("studio".to_owned());

        // Pair `studio` first.
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "fp-studio".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: Instant::now(),
        });

        // Case 1: Remote's own tree, picker, and aside_focus are purged when `studio` is removed.
        let _ = model.apply(ClientEvent::Reader(ReaderAct::MoveLanding(studio.clone())));
        let top_id = SessionId::new();
        let child_id = SessionId::new();
        let top_ref = SessionReference::new(studio.clone(), top_id);
        let child_ref = SessionReference::new(studio.clone(), child_id);
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            top_ref.clone(),
            Instant::now(),
        )));
        let _ = model.apply(ClientEvent::SessionAttached {
            snapshot: Box::new(blank_snapshot(top_id, "Studio work")),
            moment: Instant::now(),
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
                    workspace_path: PathBuf::from("."),
                    workspace_icon: None,
                    provider: Some(ProviderId::new("claude")),
                    model: None,
                    remote_parent: None,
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
                    brokered: false,
                    parent_origin: None,
                    provider: None,
                    queued_delegations: 0,
                    workspace_icon: None,
                    workspace_path: std::path::PathBuf::new(),
                }],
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
            moment: Instant::now(),
        });
        assert!(model.subagent_tree().tree_for(&top_ref).is_none());
        assert!(!model.subagent_picker().is_open());
        assert!(model.aside_focus().focused().is_none());
        assert!(model.subagent_tree().catalog_origins().is_empty());
    }

    fn hear_remotes(model: &mut ClientModel, remotes: Vec<Remote>) -> crate::entrance::Applied {
        model
            .apply(ClientEvent::Lifecycle {
                event: Box::new(ManagedEvent::Remotes(remotes)),
                moment: Instant::now(),
            })
            .unwrap()
    }

    fn entry(session_id: SessionId, parent: SessionId) -> SubagentTreeEntry {
        SubagentTreeEntry {
            session_id,
            origin: None,
            origin_fingerprint: None,
            unanswered: false,
            parent_session_id: parent,
            spawn_order: 0,
            name: "Scout".to_owned(),
            title: "Scouting".to_owned(),
            model: None,
            status: ActivityStatus::Active,
            worked_ms: None,
            working_since: Some(SessionTimestamp(1_000)),
            monitoring_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            brokered: true,
            parent_origin: None,
            provider: None,
            queued_delegations: 0,
            workspace_icon: None,
            workspace_path: PathBuf::from("."),
        }
    }

    fn top_level(session_id: SessionId) -> SubagentTreeTopLevel {
        SubagentTreeTopLevel {
            session_id,
            title: "Plan".to_owned(),
            title_pending: false,
            working_since: Some(SessionTimestamp(1_000)),
            monitoring_since: None,
            status: Some(ActivityStatus::Active),
            worked_ms: None,
            own_working_since: Some(SessionTimestamp(1_000)),
            needs_intervention: false,
            waiting: Default::default(),
            workspace_path: PathBuf::from("."),
            workspace_icon: None,
            provider: Some(ProviderId::new("claude")),
            model: None,
            remote_parent: None,
        }
    }

    /// Opens `top` on `origin` and hands the model its tree of `subagents`.
    fn open_tree(
        model: &mut ClientModel,
        top: SessionReference,
        subagents: Vec<SubagentTreeEntry>,
    ) {
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            top.clone(),
            Instant::now(),
        )));
        let _ = model.apply(ClientEvent::SessionAttached {
            snapshot: Box::new(blank_snapshot(top.session_id, "Plan")),
            moment: Instant::now(),
        });
        let _ = model.apply(ClientEvent::SubagentTree {
            through: top.clone(),
            event: SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: top_level(top.session_id),
                subagents,
            }),
        });
    }

    #[test]
    fn the_followed_tree_reaches_remote_entries_through_the_clients_own_pairings() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        // The Client's own Server says its key as the stream connects.
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::OwnFingerprint("own-fp".to_owned())),
            moment: Instant::now(),
        });
        let (p, r, m) = (SessionId::new(), SessionId::new(), SessionId::new());
        let a = Origin::Remote("a".to_owned());
        hear_remotes(
            &mut model,
            vec![remote("studio", "studio-fp"), remote("a", "a-fp")],
        );
        let _ = model.apply(ClientEvent::Reader(ReaderAct::MoveLanding(a.clone())));
        open_tree(
            &mut model,
            SessionReference::new(a.clone(), p),
            vec![
                // `a` calls studio `workshop`, and this machine `laptop`.
                remote_entry(entry(r, p), "workshop", "studio-fp", None),
                remote_entry(entry(m, p), "laptop", "own-fp", None),
            ],
        );
        let tree = model
            .subagent_tree()
            .tree_for(&SessionReference::new(a.clone(), p))
            .expect("the tree is in hand");
        assert_eq!(
            tree.reference_to(Some("workshop"), r),
            Some(SessionReference::new(
                Origin::Remote("studio".to_owned()),
                r
            ))
        );
        assert_eq!(
            tree.reference_to(Some("laptop"), m),
            Some(SessionReference::new(Origin::Local, m))
        );

        // Renaming studio here reaches the same entry under its new name.
        hear_remotes(
            &mut model,
            vec![remote("atelier", "studio-fp"), remote("a", "a-fp")],
        );
        let tree = model
            .subagent_tree()
            .tree_for(&SessionReference::new(a.clone(), p))
            .expect("the tree is in hand");
        assert_eq!(
            tree.reference_to(Some("workshop"), r),
            Some(SessionReference::new(
                Origin::Remote("atelier".to_owned()),
                r
            ))
        );
        assert_eq!(
            model.subagent_tree().catalog_origins(),
            HashSet::from([Origin::Remote("atelier".to_owned())])
        );

        // Removing it leaves the entry standing, not paired.
        hear_remotes(&mut model, vec![remote("a", "a-fp")]);
        let tree = model
            .subagent_tree()
            .tree_for(&SessionReference::new(a, p))
            .expect("the tree is in hand");
        let workshop = &tree.snapshot().subagents[0];
        assert_eq!(
            tree.entry_reach(workshop).not_paired().as_deref(),
            Some("not paired with workshop")
        );
    }

    fn studio() -> Origin {
        Origin::Remote("studio".to_owned())
    }

    /// The Session of a remote brokered Subagent `session_id` on studio,
    /// spawned by `parent` on the Server paired with studio.
    fn remote_subagent_snapshot(session_id: SessionId, parent: SessionId) -> SessionSnapshot {
        let mut snapshot = blank_snapshot(session_id, "Remote work");
        snapshot.session.remote_parent = Some(crate::fixtures::remote_parent("laptop", parent));
        snapshot
    }

    #[test]
    fn the_banner_answers_for_the_remote_the_open_subagent_lives_on_beside_the_landing() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            remote_subagent_snapshot(r, p),
        );
        let recovering = |model: &mut ClientModel| {
            model
                .apply(ClientEvent::Catalog {
                    origin: studio(),
                    event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                        attempt: 1,
                        retry_in: std::time::Duration::from_secs(5),
                        unreachable: None,
                    })),
                    moment: Instant::now(),
                })
                .unwrap();
            model.apply(ClientEvent::GraceElapsed(studio())).unwrap();
        };
        recovering(&mut model);

        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(
            model.unreachable_remote().map(|remote| remote.name),
            Some("studio"),
            "the open subagent's remote stopped answering, though the landing stands on this machine"
        );

        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            SessionReference::new(Origin::Local, p),
            Instant::now(),
        )));
        assert!(
            model.unreachable_remote().is_none(),
            "back on the parent, the landing's own server answers"
        );
    }

    /// `P` open on Local, its tree holding `R`, a remote brokered Subagent
    /// on studio, and `C`, which `R` spawned there.
    fn local_tree_with_remote_subagents() -> (ClientModel, SessionId, SessionId, SessionId) {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        let (p, r, c) = (SessionId::new(), SessionId::new(), SessionId::new());
        open_tree(
            &mut model,
            SessionReference::new(Origin::Local, p),
            vec![
                remote_entry(entry(r, p), "studio", "studio-fp", None),
                remote_entry(entry(c, r), "studio", "studio-fp", Some("studio")),
            ],
        );
        (model, p, r, c)
    }

    fn open_attached(model: &mut ClientModel, target: SessionReference, snapshot: SessionSnapshot) {
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            target,
            Instant::now(),
        )));
        let _ = model.apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        });
    }

    #[test]
    fn opening_a_remote_subagent_from_its_parents_tree_keeps_the_landing_on_the_trees_origin() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let parent = SessionReference::new(Origin::Local, p);
        let remote = SessionReference::new(studio(), r);

        open_attached(&mut model, remote.clone(), remote_subagent_snapshot(r, p));

        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(model.open().reference(), Some(&remote));
        assert_eq!(
            model.session_header().and_then(|header| header.remote),
            Some("studio".to_owned())
        );
        assert_eq!(model.subagent_tree_request(), Some(parent.clone()));
        assert_eq!(model.sidebar_highlight(), Some(parent.clone()));
        assert!(model.is_subagent_session());
        assert_eq!(model.open_subagent_parent(), Some(parent.clone()));
        let bar = model.subagent_bar().expect("a Subagent's bar stands");
        assert_eq!(bar.parent, Some(parent.clone()));
        assert!(bar.can_stop, "a paired, working brokered Subagent stops");
        assert_eq!(
            model
                .band_trail()
                .into_iter()
                .map(|crumb| crumb.reference)
                .collect::<Vec<_>>(),
            vec![parent]
        );

        // Reachability is the open Session's Origin's, not the Landing's.
        let _ = model.apply(ClientEvent::Catalog {
            origin: studio(),
            event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(5),
                unreachable: None,
            })),
            moment: Instant::now(),
        });
        assert!(model.open_session_is_unreachable());
        assert!(!model.landing_is_unreachable());
        let bar = model.subagent_bar().expect("a Subagent's bar stands");
        assert!(!bar.can_stop && bar.stop_disabled);
    }

    #[test]
    fn a_change_an_open_remote_subagents_server_sends_unknown_says_that_server_is_newer() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let snapshot = remote_subagent_snapshot(r, p);
        let revision = snapshot.revision;
        open_attached(&mut model, SessionReference::new(studio(), r), snapshot);
        assert!(model.notices().showing().is_none());

        let _ = model.apply(ClientEvent::Session {
            event: crate::events::SessionEvent::Updated(shaman_protocol::SessionUpdate {
                session_id: r,
                revision,
                changes: vec![shaman_protocol::SessionChange::Unknown],
            }),
            moment: Instant::now(),
        });

        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(
            model.notices().showing().map(|notice| notice.kind.clone()),
            Some(crate::notice::NoticeKind::NewerRemote("studio".to_owned())),
            "the open subagent's server is the newer one, though the landing stands on this machine"
        );
    }

    #[test]
    fn stepping_back_walks_the_followed_tree_across_servers() {
        let (mut model, p, r, c) = local_tree_with_remote_subagents();
        let mut child = blank_snapshot(c, "Remote child");
        child.session.parent = Some(r);
        open_attached(&mut model, SessionReference::new(studio(), c), child);
        assert_eq!(
            model.open_subagent_parent(),
            Some(SessionReference::new(studio(), r))
        );
        assert_eq!(
            model.subagent_tree_request(),
            Some(SessionReference::new(Origin::Local, p))
        );

        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            remote_subagent_snapshot(r, p),
        );
        assert_eq!(
            model.open_subagent_parent(),
            Some(SessionReference::new(Origin::Local, p))
        );
        assert_eq!(model.landing_origin(), &Origin::Local);
    }

    #[test]
    fn without_a_tree_in_hand_a_subagents_parent_is_the_one_its_session_names() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let (p, child) = (SessionId::new(), SessionId::new());
        let mut snapshot = blank_snapshot(child, "Local child");
        snapshot.session.parent = Some(p);
        open_attached(
            &mut model,
            SessionReference::new(Origin::Local, child),
            snapshot,
        );
        assert_eq!(
            model.open_subagent_parent(),
            Some(SessionReference::new(Origin::Local, p))
        );

        // A peer-owned Subagent opened directly has no parent this Client
        // reaches, so it stands with no way back.
        let r = SessionId::new();
        open_attached(
            &mut model,
            SessionReference::new(Origin::Local, r),
            remote_subagent_snapshot(r, p),
        );
        assert!(model.is_subagent_session());
        assert_eq!(model.open_subagent_parent(), None);
    }

    #[test]
    fn a_peer_owned_subagent_opened_directly_stands_in_its_bar_with_no_way_back_and_says_whose() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let (p, r) = (SessionId::new(), SessionId::new());
        open_attached(
            &mut model,
            SessionReference::new(Origin::Local, r),
            remote_subagent_snapshot(r, p),
        );

        let bar = model
            .subagent_bar()
            .expect("a peer-owned Subagent's bar stands in the composer's place");
        assert_eq!(bar.parent, None, "no Back: no parent this Client reaches");
        assert_eq!(
            bar.name, "researcher",
            "named as the Peer's Delegation named it, with no tree entry to name it"
        );
        assert!(
            bar.can_stop,
            "working, it stops: a Peer's Subagent is brokered, whatever its Provider"
        );
        assert_eq!(model.subagent_from_peer(), Some("laptop"));

        // Opened inside its parent's tree, it is the tree's, and says no peer.
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            remote_subagent_snapshot(r, p),
        );
        assert_eq!(model.subagent_from_peer(), None);
        assert_eq!(
            model.subagent_bar().and_then(|bar| bar.parent),
            Some(SessionReference::new(Origin::Local, p))
        );
    }

    #[test]
    fn a_subagents_bar_counts_the_delegations_queued_behind_its_work_and_reads_its_inherited_posture()
     {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let posture = shaman_protocol::ApprovalPosture::Claude {
            permission_mode: shaman_protocol::ClaudePermissionMode::AcceptEdits,
        };
        let mut snapshot = remote_subagent_snapshot(r, p);
        snapshot.session.approval_posture = Some(shaman_protocol::SessionApprovalPosture {
            value: posture.clone(),
            pinned: false,
            application: shaman_protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        });
        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            snapshot.clone(),
        );
        let bar = model.subagent_bar().expect("a Subagent's bar stands");
        assert_eq!(bar.queued, 0);
        assert_eq!(
            bar.posture,
            Some(crate::model_picker::posture_plain_words(&posture))
        );

        snapshot.queued_delegations = 2;
        open_attached(&mut model, SessionReference::new(studio(), r), snapshot);
        assert_eq!(model.subagent_bar().map(|bar| bar.queued), Some(2));
    }

    /// On a Remote it is this side that is held to a limit; on this machine it is the Peer the Subagent works for.
    #[test]
    fn a_subagent_held_to_a_limit_says_so_and_whose_limit_it_is() {
        let (mut on_studio, p, r, _) = local_tree_with_remote_subagents();
        let mut on_this_machine = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let mut snapshot = remote_subagent_snapshot(r, p);
        snapshot.session.approval_posture = Some(shaman_protocol::SessionApprovalPosture {
            value: shaman_protocol::ApprovalPosture::Claude {
                permission_mode: shaman_protocol::ClaudePermissionMode::AcceptEdits,
            },
            pinned: false,
            application: shaman_protocol::ApprovalPostureApplication::Applied,
            clamped: true,
        });
        for (model, origin, capped_by) in [
            (&mut on_studio, studio(), "Capped by studio's posture limit"),
            (
                &mut on_this_machine,
                Origin::Local,
                "Capped by laptop's posture limit",
            ),
        ] {
            open_attached(model, SessionReference::new(origin, r), snapshot.clone());
            let bar = model.subagent_bar().expect("a Subagent's bar stands");
            assert_eq!(bar.posture.as_deref(), Some("Accept edits (capped)"));
            assert_eq!(bar.why_posture_capped.as_deref(), Some(capped_by));
        }
    }

    #[test]
    fn settling_the_highlighted_parent_leaves_its_open_subagent_for_the_landing() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let remote = SessionReference::new(studio(), r);
        open_attached(&mut model, remote, remote_subagent_snapshot(r, p));
        let parent = SessionReference::new(Origin::Local, p);
        assert_eq!(model.sidebar_highlight().as_ref(), Some(&parent));
        model
            .apply(ClientEvent::SessionSettled { session: parent })
            .unwrap();
        assert!(model.open().route().is_none());
    }

    #[test]
    fn a_remote_subagent_deleted_on_its_server_ends_while_the_landing_stays() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let remote = SessionReference::new(studio(), r);
        open_attached(&mut model, remote.clone(), remote_subagent_snapshot(r, p));

        let applied = model
            .apply(ClientEvent::Catalog {
                origin: studio(),
                event: Box::new(ManagedEvent::SessionDeleted(
                    shaman_protocol::SessionDeleted { session_id: r },
                )),
                moment: Instant::now(),
            })
            .unwrap();

        assert_eq!(applied.ended, Some(remote));
        assert_eq!(model.landing_origin(), &Origin::Local);
    }

    /// Whether the model raised a Notice that a Remote's Pairing ended.
    fn told_remote_ended(model: &ClientModel) -> bool {
        model
            .notices()
            .active()
            .iter()
            .any(|notice| matches!(notice.kind, crate::notice::NoticeKind::RemoteEnded(_)))
    }

    #[test]
    fn a_remote_subagents_pairing_removed_while_open_steps_back_to_its_parent() {
        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        let remote = SessionReference::new(studio(), r);
        let parent = SessionReference::new(Origin::Local, p);
        open_attached(&mut model, remote.clone(), remote_subagent_snapshot(r, p));

        use crate::draft::DraftKey;
        model
            .drafts_mut()
            .draft_mut(DraftKey::Landing)
            .replace(0..0, "local")
            .unwrap();
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(remote.clone()))
            .replace(0..0, "child")
            .unwrap();
        let applied = hear_remotes(&mut model, Vec::new());

        let landing = model.drafts_mut().draft_mut(DraftKey::Landing);
        assert_eq!(landing.text(), "local");
        landing.recall_previous().unwrap();
        assert_eq!(landing.text(), "child");
        assert_eq!(applied.ended, Some(remote));
        assert!(
            !applied.left,
            "the reader is carried to the parent, not the Landing"
        );
        assert_eq!(
            applied.stepped_back,
            Some(crate::entrance::SteppedBack {
                to: parent.clone(),
                subagent: false,
            })
        );
        assert_eq!(model.open().route(), Some(&parent));
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert!(applied.landing_sent_home.is_none());
        assert!(told_remote_ended(&model));
        assert_eq!(model.subagent_tree_request(), Some(parent));
    }

    #[test]
    fn a_remote_subagents_pairing_revoked_or_incompatible_while_open_steps_back_too() {
        for status in [RemoteStatus::Revoked, RemoteStatus::Behind] {
            let (mut model, p, r, _) = local_tree_with_remote_subagents();
            let parent = SessionReference::new(Origin::Local, p);
            open_attached(
                &mut model,
                SessionReference::new(studio(), r),
                remote_subagent_snapshot(r, p),
            );

            let applied = model
                .apply(ClientEvent::Catalog {
                    origin: studio(),
                    event: Box::new(ManagedEvent::RemoteFailed {
                        status,
                        message: "studio ended".to_owned(),
                    }),
                    moment: Instant::now(),
                })
                .unwrap();

            assert_eq!(applied.ended, Some(SessionReference::new(studio(), r)));
            assert_eq!(
                applied.stepped_back.map(|back| back.to),
                Some(parent.clone()),
                "{status:?}"
            );
            assert_eq!(model.open().route(), Some(&parent));
            assert_eq!(model.landing_origin(), &Origin::Local);
            assert!(told_remote_ended(&model), "{status:?}");
        }
    }

    #[test]
    fn a_subagent_spawned_on_an_ended_remote_steps_back_to_its_nearest_surviving_ancestor() {
        let (mut model, p, r, c) = local_tree_with_remote_subagents();
        let mut child = blank_snapshot(c, "Remote child");
        child.session.parent = Some(r);
        open_attached(&mut model, SessionReference::new(studio(), c), child);

        let applied = hear_remotes(&mut model, Vec::new());

        // Its spawner `R` went with studio; `P` survives.
        let parent = SessionReference::new(Origin::Local, p);
        assert_eq!(applied.ended, Some(SessionReference::new(studio(), c)));
        assert!(!applied.left);
        assert_eq!(
            applied.stepped_back,
            Some(crate::entrance::SteppedBack {
                to: parent.clone(),
                subagent: false,
            })
        );
        assert_eq!(model.open().route(), Some(&parent));
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert!(told_remote_ended(&model));
    }

    #[test]
    fn a_subagent_opened_from_its_notification_steps_back_to_the_tree_it_was_asked_through() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        let (p, r) = (SessionId::new(), SessionId::new());
        let parent = SessionReference::new(Origin::Local, p);
        let _ = model.apply(ClientEvent::Reader(ReaderAct::OpenInTree {
            session: SessionReference::new(studio(), r),
            tree: parent.clone(),
            moment: Instant::now(),
        }));

        let applied = hear_remotes(&mut model, Vec::new());

        assert_eq!(
            applied.stepped_back.map(|back| back.to),
            Some(parent.clone())
        );
        assert_eq!(model.open().route(), Some(&parent));
    }

    #[test]
    fn a_remote_subagent_with_no_surviving_ancestor_steps_back_to_the_landing() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        let (p, r) = (SessionId::new(), SessionId::new());
        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            remote_subagent_snapshot(r, p),
        );

        let applied = hear_remotes(&mut model, Vec::new());

        assert_eq!(applied.ended, Some(SessionReference::new(studio(), r)));
        assert!(applied.left);
        assert_eq!(applied.stepped_back, None);
        assert_eq!(model.open().route(), None);
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert!(told_remote_ended(&model));
    }

    fn picker_rows(
        model: &ClientModel,
    ) -> Vec<(SessionReference, String, Option<EntryLocation>, bool, bool)> {
        model
            .subagent_picker_rows()
            .into_iter()
            .map(|row| {
                let SubagentPickerRowKind::Subagent { location, .. } = &row.kind;
                (
                    row.session.clone(),
                    row.guides(),
                    location.clone(),
                    row.stoppable(),
                    row.stop_disabled(),
                )
            })
            .collect()
    }

    #[test]
    fn the_picker_lists_the_whole_working_tree_across_servers_and_stops_remote_subagents() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        let ids: [SessionId; 7] = std::array::from_fn(|_| SessionId::new());
        let [p, l, w, r, c, u, n] = ids;
        let spawned = |mut entry: SubagentTreeEntry, order: u32| {
            entry.spawn_order = order;
            entry
        };
        let mut settled = spawned(entry(l, p), 0);
        settled.status = ActivityStatus::Completed;
        settled.working_since = None;
        let mut moved = entry(w, l);
        moved.workspace_path = PathBuf::from("/other");
        let mut unanswered = spawned(remote_entry(entry(u, p), "studio", "studio-fp", None), 2);
        unanswered.unanswered = true;
        open_tree(
            &mut model,
            SessionReference::new(Origin::Local, p),
            vec![
                settled,
                moved,
                spawned(remote_entry(entry(r, p), "studio", "studio-fp", None), 1),
                remote_entry(entry(c, r), "studio", "studio-fp", Some("studio")),
                unanswered,
                spawned(
                    shaman_protocol::SubagentTreeEntry {
                        model: Some(shaman_protocol::ModelId::new("claude-sonnet-4-6")),
                        ..remote_entry(entry(n, p), "vault", "vault-fp", None)
                    },
                    3,
                ),
            ],
        );
        let local = |id| SessionReference::new(Origin::Local, id);
        let on_studio = |id| SessionReference::new(studio(), id);
        let place = |remote: Option<&str>, path: &str| {
            Some(EntryLocation {
                remote: remote.map(str::to_owned),
                workspace_path: PathBuf::from(path),
                workspace_icon: None,
            })
        };

        let on_vault = SessionReference::new(Origin::Remote("vault".to_owned()), n);

        // The settled Subagent's working child is lifted and the Subagent
        // whose Remote does not answer is left out; the one on a Server this
        // Client holds no Pairing with stands last, saying so, with no Stop.
        assert_eq!(
            picker_rows(&model),
            vec![
                (
                    local(w),
                    "├ ".to_owned(),
                    place(None, "/other"),
                    true,
                    false
                ),
                (
                    on_studio(r),
                    "├ ".to_owned(),
                    place(Some("studio"), "."),
                    true,
                    false
                ),
                (on_studio(c), "│ └ ".to_owned(), None, true, false),
                (
                    on_vault.clone(),
                    "└ ".to_owned(),
                    place(Some("vault"), "."),
                    false,
                    false
                ),
            ]
        );
        let rows = model.subagent_picker_rows();
        assert_eq!(
            rows.iter()
                .map(SubagentPickerRow::not_paired)
                .collect::<Vec<_>>(),
            vec![None, None, None, Some("not paired with vault".to_owned())]
        );
        let SubagentPickerRowKind::Subagent {
            model: unpaired, ..
        } = &rows[3].kind;
        assert_eq!(
            *unpaired, None,
            "a Subagent this Client cannot reach names no Model, saying why in its stead"
        );
        assert!(!rows[3].opens() && rows[2].opens());
        assert!(model.has_subagents_to_browse());
        assert!(model.open_subagent_picker());
        assert!(model.move_subagent_picker(1));
        assert_eq!(model.subagent_picker().selected(), Some(&on_studio(r)));
        assert!(model.can_stop_entry(&on_studio(r)));
        // Moving passes over the row it cannot open.
        assert!(model.move_subagent_picker(2));
        assert_eq!(model.subagent_picker().selected(), Some(&local(w)));

        // While studio does not answer its rows stand with Stop disabled.
        let _ = model.apply(ClientEvent::Catalog {
            origin: studio(),
            event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(5),
                unreachable: None,
            })),
            moment: Instant::now(),
        });
        let rows = picker_rows(&model);
        assert_eq!(
            rows[1],
            (
                on_studio(r),
                "├ ".to_owned(),
                place(Some("studio"), "."),
                false,
                true
            )
        );
        assert!(!model.can_stop_entry(&on_studio(r)));
    }

    #[test]
    fn before_its_tree_arrives_the_picker_reaches_remote_rows_of_the_open_transcript() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        hear_remotes(&mut model, vec![remote("studio", "studio-fp")]);
        let p = SessionId::new();
        let mut snapshot = blank_snapshot(p, "Plan");
        let row = |session_id, origin: Option<(&str, &str)>| Activity::Subagent {
            id: shaman_protocol::ActivityId::new(),
            turn_id: shaman_protocol::TurnId::new(),
            status: ActivityStatus::Active,
            name: "Scout".to_owned(),
            description: "Scouting".to_owned(),
            model: None,
            session_id,
            brokered: true,
            duration_ms: None,
            delegated_at: None,
            origin: origin.map(|(name, _)| name.to_owned()),
            origin_fingerprint: origin.map(|(_, key)| key.to_owned()),
            workspace_path: origin.map(|_| PathBuf::from("/s")),
        };
        let (here, there, unpaired) = (SessionId::new(), SessionId::new(), SessionId::new());
        snapshot.activities = vec![
            row(here, None),
            row(there, Some(("studio", "studio-fp"))),
            row(unpaired, Some(("vault", "vault-fp"))),
        ];
        open_attached(
            &mut model,
            SessionReference::new(Origin::Local, p),
            snapshot,
        );

        assert_eq!(
            model
                .subagent_picker_rows()
                .into_iter()
                .map(|row| (row.session.clone(), row.stoppable(), row.opens()))
                .collect::<Vec<_>>(),
            vec![
                (SessionReference::new(Origin::Local, here), true, true),
                (SessionReference::new(studio(), there), true, true),
                (
                    SessionReference::new(Origin::Remote("vault".to_owned()), unpaired),
                    false,
                    false
                ),
            ]
        );
        assert_eq!(
            model.transcript_subagent_reach(unpaired),
            Some(Reach::NotPaired {
                origin: "vault".to_owned()
            })
        );
        assert_eq!(
            model.transcript_subagent_reach(there),
            Some(Reach::Paired(studio()))
        );
    }

    fn studio_stops_answering(model: &mut ClientModel) {
        let _ = model.apply(ClientEvent::Catalog {
            origin: studio(),
            event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(5),
                unreachable: None,
            })),
            moment: Instant::now(),
        });
    }

    #[test]
    fn commands_on_an_open_remote_subagent_wait_on_its_origin_not_the_landings() {
        use crate::client::{AvailabilityContext, CommandAvailability};
        use crate::commands::SemanticCommandId;

        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            remote_subagent_snapshot(r, p),
        );
        let ctx = AvailabilityContext::for_desktop();
        assert_eq!(model.remote_retry_origin(), None);
        studio_stops_answering(&mut model);

        for id in [
            SemanticCommandId::SubagentStop,
            SemanticCommandId::SessionContext,
            SemanticCommandId::ApprovalOpen,
            SemanticCommandId::ApprovalAccept,
            SemanticCommandId::QuestionnaireOpen,
        ] {
            assert!(
                matches!(
                    model.command_availability(id, &ctx),
                    CommandAvailability::Unavailable(ref reason) if reason.contains("studio")
                ),
                "{id:?} waits on studio"
            );
        }
        // What begins on the Landing's Server, which answers, does not wait.
        assert_eq!(
            model.command_availability(SemanticCommandId::SessionNew, &ctx),
            CommandAvailability::Available
        );
        // Retrying reaches the open Session's Remote.
        assert_eq!(
            model.command_availability(SemanticCommandId::RemoteRetry, &ctx),
            CommandAvailability::Available
        );
        assert_eq!(model.remote_retry_origin(), Some(studio()));
    }

    #[test]
    fn a_picker_holding_only_subagents_it_cannot_open_has_nothing_to_browse() {
        let mut model = ClientModel::new(Workspace::directory(PathBuf::from(".")));
        let (p, n) = (SessionId::new(), SessionId::new());
        open_tree(
            &mut model,
            SessionReference::new(Origin::Local, p),
            vec![remote_entry(entry(n, p), "vault", "vault-fp", None)],
        );

        assert_eq!(model.subagent_picker_rows().len(), 1);
        assert!(!model.has_subagents_to_browse());
        assert!(!model.open_subagent_picker());
    }

    #[test]
    fn an_open_remote_subagent_is_named_by_its_own_origins_model_catalog() {
        use crate::fixtures::{hear_catalog, listed, on_provider};

        let (mut model, p, r, _) = local_tree_with_remote_subagents();
        hear_catalog(
            &mut model,
            &Origin::Local,
            vec![listed("gemini", "Gemini here", None, None)],
        );
        hear_catalog(
            &mut model,
            &studio(),
            vec![listed("gemini", "Gemini on studio", None, None)],
        );

        open_attached(
            &mut model,
            SessionReference::new(studio(), r),
            on_provider(remote_subagent_snapshot(r, p), "gemini"),
        );

        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(
            model.open_session_provider_name().as_deref(),
            Some("Gemini on studio")
        );
    }
}
