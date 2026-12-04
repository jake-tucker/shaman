//! The brokered Subagents this Server's Sessions spawned on paired Remotes,
//! as the Server of the Session that spawned each holds it (ADR-0095).
//!
//! A remote brokered Subagent lives as a Session of its own on its Remote,
//! so nothing of it stands among this store's Sessions. What is held here is
//! the link to it — which Session spawned it, on which Remote, and by which
//! Pairing — and what its Remote last said of it on its `brokered-events`
//! stream: how it stands, the tree it heads there, and what waits on the user
//! in that tree. From those its parent Session reads it as it reads a
//! Subagent of its own: Working while it works (ADR 0015), Monitoring while
//! its Watches there live (ADR 0030), Needing what waits in its tree, and an
//! entry in the tree its top-level Session heads, followed by the Sessions it
//! spawned there.
//!
//! The rows each stretch of its work stands as in the delegating Transcript
//! are this store's, as a local Subagent's are, but no Turn here settles
//! them: what its Remote reports of each stretch does, and what that report
//! says reaches the delegating Agent as a Subagent Report naming the Remote.
//! While its Remote does not answer, nothing is reported of it, its entries
//! read as unanswered, and what waits in its tree is set aside from its
//! parent's Standing until its Remote answers again; its work is still read
//! as it last stood, so the parent stays Working.
//!
//! Nothing here reaches the Remote: the Server's operations ask it, follow
//! it, and record each link, and tell the store what they hear.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::protocol::{
    ActId, Activity, ActivityId, ActivityStatus, BrokerSettings, BrokeredStillRunning,
    BrokeredSubagentEvent, BrokeredSubagentReading as RemoteReading, BrokeredSubagentSnapshotEvent,
    BrokeredSubagentStatus, InheritedApprovalPosture, LeftRunning as RemoteLeftRunning, ProviderId,
    QuestionnaireId, SessionChange, SessionId, SessionTimestamp, SubagentInterventions,
    SubagentReportOutcome as RemoteOutcome, SubagentStretch as RemoteStretch, SubagentTreeChange,
    SubagentTreeEntry, TurnId, WorkEnding as RemoteEnding,
};
use crate::provider::{
    LeftRunning, SubagentQuestionnaire, SubagentReport, SubagentReportOutcome, SubagentStretch,
    SubagentWorkEnded, WorkEnding,
};
use crate::storage::RemoteSubagentRow;

use super::{
    SessionStore, SessionStoreState,
    brokered::{BrokeredReadError, BrokeredSpawnCap, BrokeredSpawnError},
    subagent_reports::StillRunning,
    subagents::subagent_title,
};

/// What was last read of a remote brokered Subagent, kept with its link so
/// its parent's tree names it while its Remote does not answer and across a
/// restart, beside the rows of its stretches standing open here.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct RemoteMeta {
    /// The name its rows carry, as its spawn gave it.
    name: String,
    /// The Provider it runs on there.
    #[serde(default)]
    provider: Option<ProviderId>,
    /// How its Remote last said it stands.
    reading: RemoteReading,
    /// The rows standing open here for stretches of its work.
    #[serde(default)]
    open_rows: Vec<OpenRow>,
    /// The Session whose Agent last delegated to it, which a Report naming
    /// no open row is told to.
    #[serde(default)]
    last_delegator: Option<SessionId>,
    /// The Approval Posture its Remote was last told it inherits.
    #[serde(default)]
    posture_told: Option<InheritedApprovalPosture>,
}

/// A row standing open in a delegating Transcript for a stretch of a remote
/// brokered Subagent's work: the Turn its Remote opened for that stretch,
/// the Session holding the row, the row, and when it stood.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct OpenRow {
    turn_id: TurnId,
    holder: SessionId,
    activity_id: ActivityId,
    opened_at: SessionTimestamp,
}

/// A Delegation queued behind a remote brokered Subagent's work, which its
/// Remote names by the act it was sent as once it begins: the Session whose
/// Agent sent it, and what its row is to describe.
#[derive(Clone, Debug)]
struct QueuedRemote {
    holder: SessionId,
    description: String,
}

/// One remote brokered Subagent this Server's Session spawned.
#[derive(Clone, Debug)]
struct RemoteLink {
    session_id: SessionId,
    parent: SessionId,
    remote_name: String,
    fingerprint: String,
    spawn_order: u32,
    created_at: SessionTimestamp,
    meta: RemoteMeta,
    last_seq: u64,
    pending_stop: bool,
    /// The Sessions its Remote holds beneath it, as that Remote's own tree
    /// names them.
    descendants: Vec<SubagentTreeEntry>,
    /// What waits on the user in the tree it heads there.
    interventions: Vec<SubagentInterventions>,
    /// Whether its Remote does not answer now.
    unanswered: bool,
    queued: HashMap<ActId, QueuedRemote>,
    /// The stretches an interrupt from above stopped, which report nothing.
    stopped_from_above: HashSet<TurnId>,
    /// The Questionnaires waiting in its tree a Sidekick was told of.
    told_questionnaires: HashSet<QuestionnaireId>,
}

impl RemoteLink {
    fn row(&self) -> RemoteSubagentRow {
        RemoteSubagentRow {
            session_id: self.session_id,
            parent_session_id: self.parent,
            remote_name: self.remote_name.clone(),
            fingerprint: self.fingerprint.clone(),
            spawn_order: self.spawn_order,
            cached_meta_json: serde_json::to_string(&self.meta)
                .expect("a remote subagent's meta always serializes"),
            last_seq: self.last_seq,
            pending_delete: false,
            pending_stop: self.pending_stop,
            created_at: self.created_at,
        }
    }

    /// Whether its work runs on there: its own latest stretch, or anything
    /// a stretch left going that owes more.
    fn is_working(&self) -> bool {
        self.meta.reading.status == BrokeredSubagentStatus::Working
    }

    /// Whether anything more is owed of it: a stretch working, work it left
    /// going, a Delegation queued behind it here, or a row standing open.
    fn owes_more(&self) -> bool {
        self.is_working()
            || self.meta.reading.owes_more
            || !self.queued.is_empty()
            || !self.meta.open_rows.is_empty()
    }

    /// Its entry in its parent's tree, as the Server heading that tree names
    /// it.
    fn entry(&self, spawn_order: u32) -> SubagentTreeEntry {
        let reading = &self.meta.reading;
        SubagentTreeEntry {
            session_id: self.session_id,
            origin: Some(self.remote_name.clone()),
            origin_fingerprint: Some(self.fingerprint.clone()),
            unanswered: self.unanswered,
            parent_session_id: self.parent,
            parent_origin: None,
            spawn_order,
            name: self.meta.name.clone(),
            title: reading.title.clone(),
            model: reading.model.clone(),
            status: activity_status(reading.status),
            worked_ms: reading.worked_ms,
            working_since: reading.working_since,
            monitoring_since: reading.monitoring_since,
            needs_intervention: reading.needs_intervention,
            waiting: reading.waiting,
            workspace_path: reading.workspace_path.clone(),
            workspace_icon: reading.workspace_icon.clone(),
            brokered: true,
            provider: self.meta.provider.clone(),
            queued_delegations: reading.queued_delegations,
        }
    }

    /// The Sessions its Remote holds beneath it, as entries of its parent's
    /// tree: each on that Remote, spawned by a Session there.
    fn descendant_entries(&self) -> Vec<SubagentTreeEntry> {
        self.descendants
            .iter()
            .cloned()
            .map(|mut entry| {
                entry.origin = Some(self.remote_name.clone());
                entry.origin_fingerprint = Some(self.fingerprint.clone());
                entry.parent_origin = Some(self.remote_name.clone());
                entry.unanswered = self.unanswered;
                entry
            })
            .collect()
    }

    /// The Subagents it delegated to there that still work, by their
    /// Sessions and names.
    fn working_children(&self) -> Vec<(SessionId, String)> {
        self.descendants
            .iter()
            .filter(|entry| {
                entry.parent_session_id == self.session_id && entry.status == ActivityStatus::Active
            })
            .map(|entry| (entry.session_id, entry.name.clone()))
            .collect()
    }

    /// How many brokered Subagents work in the tree it heads there, itself
    /// among them where it works.
    fn working_count(&self) -> u32 {
        let own = u32::from(self.is_working());
        let beneath = self
            .descendants
            .iter()
            .filter(|entry| entry.brokered && entry.status == ActivityStatus::Active)
            .count();
        own.saturating_add(u32::try_from(beneath).unwrap_or(u32::MAX))
    }
}

/// The Marker an entry reads for a remote brokered Subagent standing as
/// `status` says.
fn activity_status(status: BrokeredSubagentStatus) -> ActivityStatus {
    match status {
        BrokeredSubagentStatus::Working => ActivityStatus::Active,
        BrokeredSubagentStatus::Completed => ActivityStatus::Completed,
        BrokeredSubagentStatus::Failed => ActivityStatus::Failed,
        BrokeredSubagentStatus::Stopped => ActivityStatus::Interrupted,
        BrokeredSubagentStatus::Unknown => ActivityStatus::Unknown,
    }
}

/// Every remote brokered Subagent this Server's Sessions spawned, and what
/// moves on with each change to any of them.
pub(super) struct RemoteSubagents {
    links: HashMap<SessionId, RemoteLink>,
    changes: watch::Sender<u64>,
    /// Whoever asked to hear which remote brokered Subagents are wanted
    /// followed again: those in a tree some Client began to watch.
    follow_notices: Option<mpsc::UnboundedSender<SessionId>>,
}

impl Default for RemoteSubagents {
    fn default() -> Self {
        Self {
            links: HashMap::new(),
            changes: watch::channel(0).0,
            follow_notices: None,
        }
    }
}

impl RemoteSubagents {
    fn changed(&self) {
        self.changes
            .send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// What a spawn on a Remote is asked with, from the Session spawning:
/// where that Session stands in its tree, and what it hands down.
#[derive(Clone, Debug)]
pub(crate) struct RemoteSpawnTerms {
    pub(crate) root_session_id: SessionId,
    pub(crate) delegator_name: Option<String>,
    /// How many Sessions stand above the Subagent here.
    pub(crate) ancestor_depth: u32,
    pub(crate) max_depth: u32,
    pub(crate) max_concurrent: u32,
    pub(crate) spawner_posture: Option<InheritedApprovalPosture>,
}

/// A brokered Subagent its Remote spawned, as its Server tells the store.
pub(crate) struct RemoteSpawned {
    pub(crate) session_id: SessionId,
    pub(crate) turn_id: TurnId,
    pub(crate) remote_name: String,
    pub(crate) fingerprint: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) provider: ProviderId,
    pub(crate) workspace_path: PathBuf,
    pub(crate) workspace_icon: Option<String>,
    pub(crate) spawner_posture: Option<InheritedApprovalPosture>,
}

/// A remote brokered Subagent as an Agent reaching it through the Broker
/// finds it: its Remote, by name and Pairing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteTarget {
    pub(crate) session_id: SessionId,
    pub(crate) parent: SessionId,
    pub(crate) remote_name: String,
    pub(crate) fingerprint: String,
}

/// How a remote brokered Subagent stands, as an Agent above it reads it:
/// its Remote's last reading, the Subagents it delegated to there still
/// working, and whether its Remote does not answer now.
#[derive(Clone, Debug)]
pub(crate) struct RemoteSubagentReading {
    pub(crate) session_id: SessionId,
    pub(crate) remote_name: String,
    pub(crate) reading: RemoteReading,
    pub(crate) working_children: Vec<(SessionId, String)>,
    pub(crate) unanswered: bool,
    /// Whether more is owed of its work.
    pub(crate) owes_more: bool,
}

impl RemoteSubagentReading {
    /// What of its work still runs, as a reading of a Subagent here says it.
    pub(crate) fn still_running(&self) -> StillRunning {
        let BrokeredStillRunning {
            watches,
            queued_delegations,
            continuation,
            ..
        } = self.reading.still_running;
        StillRunning {
            watches: (0..watches)
                .map(|_| format!("a watch on the remote \"{}\"", self.remote_name))
                .collect(),
            subagents: self.working_children.clone(),
            moving: continuation,
            queued_delegations,
        }
    }
}

/// A remote brokered Subagent an interrupt from above stops: its Remote, by
/// name, to be asked to stop it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteStop {
    pub(crate) session_id: SessionId,
    pub(crate) remote_name: String,
    pub(crate) fingerprint: String,
}

/// The remote brokered Subagents a deletion here took with it, each owed a
/// deletion on its Remote.
pub(crate) type RemoteDeletions = Vec<RemoteSubagentRow>;

/// What a report of the Pairing ending tells the Agent delegating.
const PAIRING_ENDED: &str = "the pairing with the remote it worked on ended, so Shaman can no \
                             longer reach it";

impl SessionStore {
    /// Takes up the remote brokered Subagents recorded before this Server
    /// started: each still standing, linked to its parent again, and each
    /// owed a deletion on its Remote handed back. A stretch whose row stood
    /// open when Shaman stopped was told of by no one since, so its row
    /// settles as failed once its Transcript is read (ADR 0029), and its
    /// Remote is owed a stop; the rows recorded anew so are handed back too.
    pub(crate) fn take_up_remote_subagents(
        &self,
        rows: Vec<RemoteSubagentRow>,
    ) -> (Vec<RemoteSubagentRow>, Vec<RemoteSubagentRow>) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut orphans = Vec::new();
        let mut rerecorded = Vec::new();
        for row in rows {
            if row.pending_delete {
                orphans.push(row);
                continue;
            }
            let Ok(mut meta) = serde_json::from_str::<RemoteMeta>(&row.cached_meta_json) else {
                tracing::warn!(
                    session_id = %row.session_id,
                    "a remote brokered subagent's record could not be read, and was passed over"
                );
                continue;
            };
            let mut pending_stop = row.pending_stop;
            if !meta.open_rows.is_empty() || meta.reading.status == BrokeredSubagentStatus::Working
            {
                meta.open_rows.clear();
                stood_still(&mut meta.reading, BrokeredSubagentStatus::Failed);
                pending_stop = true;
            }
            let link = RemoteLink {
                session_id: row.session_id,
                parent: row.parent_session_id,
                remote_name: row.remote_name.clone(),
                fingerprint: row.fingerprint.clone(),
                spawn_order: row.spawn_order,
                created_at: row.created_at,
                meta,
                last_seq: row.last_seq,
                pending_stop,
                descendants: Vec::new(),
                interventions: Vec::new(),
                unanswered: false,
                queued: HashMap::new(),
                stopped_from_above: HashSet::new(),
                told_questionnaires: HashSet::new(),
            };
            if link.row() != row {
                rerecorded.push(link.row());
            }
            state.remote_subagents.links.insert(link.session_id, link);
        }
        (orphans, rerecorded)
    }

    /// Asks to hear of each remote brokered Subagent wanted followed again,
    /// standing in a tree some Client began to watch.
    pub(crate) fn announce_remote_follows_to(&self, notices: mpsc::UnboundedSender<SessionId>) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .follow_notices = Some(notices);
    }

    /// What moves on with every change to what is held of any remote
    /// brokered Subagent.
    pub(crate) fn remote_subagent_changes(&self) -> watch::Receiver<u64> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .changes
            .subscribe()
    }

    /// What a spawn on a Remote by the Agent of `caller` is asked with, or
    /// why it is refused before anything is asked: `caller` not held, or the
    /// spawn passing either of this Server's caps, counting the brokered
    /// Subagents working on Remotes beneath the caller's top-level Session
    /// beside its own.
    pub(crate) fn remote_spawn_terms(
        &self,
        caller: SessionId,
    ) -> Result<RemoteSpawnTerms, BrokeredSpawnError> {
        let broker = self.settings.borrow().settings.broker;
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(caller) || !state.sessions.contains_key(&caller) {
            return Err(BrokeredSpawnError::CallerNotFound);
        }
        let line = state.ancestors(caller).collect::<Vec<_>>();
        let ancestor_depth = u32::try_from(line.len()).unwrap_or(u32::MAX);
        let depth = ancestor_depth.saturating_add(1);
        if depth > broker.max_depth {
            return Err(BrokeredSpawnError::Capped(BrokeredSpawnCap::Depth {
                max_depth: broker.max_depth,
                depth,
            }));
        }
        if let Some(cap) = state.brokered_concurrency_cap_for_remote(caller, None, &broker) {
            return Err(BrokeredSpawnError::Capped(cap));
        }
        let (root, _) = *line.last().expect("the line begins at the caller");
        Ok(RemoteSpawnTerms {
            root_session_id: root,
            delegator_name: super::subagents::delegator(&state.sessions, caller).name,
            ancestor_depth,
            max_depth: broker.max_depth,
            max_concurrent: broker.max_concurrent_subagents,
            spawner_posture: state.spawner_posture(caller),
        })
    }

    /// Why a Delegation from the Agent of `caller` would be refused for
    /// setting the remote brokered Subagent `subagent` working again, where
    /// it stands settled and doing so would pass
    /// `broker.maxConcurrentSubagents`; and otherwise what the Delegation is
    /// asked with: this Server's cap, and the posture its spawner holds now.
    pub(crate) fn remote_delegation_terms(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Result<(u32, Option<InheritedApprovalPosture>), BrokeredSpawnCap> {
        let broker = self.settings.borrow().settings.broker;
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent);
        let resting = link.is_some_and(|link| !link.is_working());
        if resting
            && let Some(cap) =
                state.brokered_concurrency_cap_for_remote(caller, Some(subagent), &broker)
        {
            return Err(cap);
        }
        let posture = link.and_then(|link| state.spawner_posture(link.parent));
        Ok((broker.max_concurrent_subagents, posture))
    }

    /// Stands the remote brokered Subagent its Remote spawned for the Agent
    /// of `caller`: linked beneath `caller`, and its first stretch standing
    /// as a row naming its Remote in the Turn that Agent works in — or a
    /// Continuation begun to hold it — leading into its Session there.
    /// Answers its link as recorded.
    pub(crate) fn stand_remote_subagent(
        &self,
        caller: SessionId,
        spawned: RemoteSpawned,
    ) -> anyhow::Result<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let spawn_order = state.next_spawn_order(caller);
        let now = SessionTimestamp::now();
        let title = subagent_title(&spawned.name, &spawned.description);
        let mut link = RemoteLink {
            session_id: spawned.session_id,
            parent: caller,
            remote_name: spawned.remote_name.clone(),
            fingerprint: spawned.fingerprint.clone(),
            spawn_order,
            created_at: now,
            meta: RemoteMeta {
                name: spawned.name.clone(),
                provider: Some(spawned.provider),
                reading: RemoteReading {
                    status: BrokeredSubagentStatus::Working,
                    duration_ms: None,
                    message: None,
                    error: None,
                    still_running: BrokeredStillRunning::default(),
                    owes_more: true,
                    model: None,
                    title,
                    worked_ms: Some(0),
                    working_since: Some(now),
                    monitoring_since: None,
                    needs_intervention: false,
                    waiting: Default::default(),
                    queued_delegations: 0,
                    workspace_path: spawned.workspace_path.clone(),
                    workspace_icon: spawned.workspace_icon,
                },
                open_rows: Vec::new(),
                last_delegator: Some(caller),
                posture_told: spawned.spawner_posture,
            },
            last_seq: 0,
            pending_stop: false,
            descendants: Vec::new(),
            interventions: Vec::new(),
            unanswered: false,
            queued: HashMap::new(),
            stopped_from_above: HashSet::new(),
            told_questionnaires: HashSet::new(),
        };
        let activity_id = state.stand_remote_row(
            &self.storage,
            caller,
            &link,
            spawned.name,
            spawned.description,
            Some(spawned.workspace_path),
        )?;
        link.meta.open_rows.push(OpenRow {
            turn_id: spawned.turn_id,
            holder: caller,
            activity_id,
            opened_at: now,
        });
        let row = link.row();
        state.remote_subagents.links.insert(link.session_id, link);
        state.remote_moved(&self.storage, caller);
        Ok(row)
    }

    /// The remote brokered Subagent `subagent`, where the Agent of `caller`
    /// may reach it through the Broker: one its Session or a Session beneath
    /// it spawned. `None` where `subagent` names no remote brokered Subagent
    /// at all.
    pub(crate) fn remote_subagent(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Option<Result<RemoteTarget, BrokeredReadError>> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent)?;
        if state.is_deferred(caller) || !state.sessions.contains_key(&caller) {
            return Some(Err(BrokeredReadError::CallerNotFound));
        }
        if !state
            .ancestors(link.parent)
            .any(|(session_id, _)| session_id == caller)
        {
            return Some(Err(BrokeredReadError::NotBrokeredBeneathCaller));
        }
        Some(Ok(RemoteTarget {
            session_id: link.session_id,
            parent: link.parent,
            remote_name: link.remote_name.clone(),
            fingerprint: link.fingerprint.clone(),
        }))
    }

    /// Every remote brokered Subagent held, as an Agent reaching it would
    /// find it.
    pub(crate) fn remote_targets(&self) -> Vec<RemoteTarget> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .values()
            .map(|link| RemoteTarget {
                session_id: link.session_id,
                parent: link.parent,
                remote_name: link.remote_name.clone(),
                fingerprint: link.fingerprint.clone(),
            })
            .collect()
    }

    /// How the remote brokered Subagent `subagent` stands, as its Remote last
    /// said; `None` where none is held.
    pub(crate) fn remote_subagent_reading(
        &self,
        subagent: SessionId,
    ) -> Option<RemoteSubagentReading> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent)?;
        Some(RemoteSubagentReading {
            session_id: link.session_id,
            remote_name: link.remote_name.clone(),
            reading: link.meta.reading.clone(),
            working_children: link.working_children(),
            unanswered: link.unanswered,
            owes_more: link.owes_more(),
        })
    }

    /// Takes up how the Remote of `subagent` says it stands now, read
    /// rather than streamed.
    pub(crate) fn take_up_remote_reading(&self, subagent: SessionId, reading: RemoteReading) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if link.meta.reading == reading {
            return;
        }
        link.meta.reading = reading;
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
    }

    /// Whether `session_id`, on the Remote paired as `remote_name`, is a
    /// remote brokered Subagent the Agent of `delegating` or a Session
    /// beneath it spawned, or a Session that Subagent's Remote holds beneath
    /// it: in `delegating`'s own tree.
    pub(crate) fn stands_in_own_remote_tree(
        &self,
        delegating: SessionId,
        remote_name: &str,
        session_id: SessionId,
    ) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.remote_subagents.links.values().any(|link| {
            link.remote_name == remote_name
                && (link.session_id == session_id
                    || link
                        .descendants
                        .iter()
                        .any(|entry| entry.session_id == session_id))
                && state
                    .ancestors(link.parent)
                    .any(|(ancestor, _)| ancestor == delegating)
        })
    }

    /// Takes up that the Remote paired by `fingerprint` is paired as `name`
    /// now.
    pub(crate) fn remote_renamed(&self, fingerprint: &str, name: &str) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut parents = Vec::new();
        for link in state.remote_subagents.links.values_mut() {
            if link.fingerprint == fingerprint && link.remote_name != name {
                link.remote_name = name.to_owned();
                parents.push(link.parent);
            }
        }
        for parent in parents {
            state.remote_moved(&self.storage, parent);
        }
    }

    /// The name the Agent of `session_id` delegates by, where it has one:
    /// the name its rows carry as a Subagent.
    pub(crate) fn delegator_name(&self, session_id: SessionId) -> Option<String> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        super::subagents::delegator(&state.sessions, session_id).name
    }

    /// The remote brokered Subagents `caller`'s own Session spawned of whose
    /// work more is owed, in the order they spawned.
    pub(crate) fn owing_remote_children(&self, caller: SessionId) -> Vec<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut owing = state
            .remote_subagents
            .links
            .values()
            .filter(|link| link.parent == caller && link.owes_more())
            .map(|link| (link.created_at, link.spawn_order, link.session_id))
            .collect::<Vec<_>>();
        owing.sort_by_key(|(created_at, spawn_order, _)| (*created_at, *spawn_order));
        owing
            .into_iter()
            .map(|(_, _, session_id)| session_id)
            .collect()
    }

    /// Whether the remote brokered Subagent `subagent` is wanted followed
    /// now: its work owes more, its Remote is owed a stop, or it stands in a
    /// tree some Client watches. `None` where none is held.
    pub(crate) fn remote_follow_wanted(&self, subagent: SessionId) -> Option<bool> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent)?;
        let watched = state
            .top_level_of(link.parent)
            .is_some_and(|head| state.subagent_trees.is_watched(head));
        Some(link.owes_more() || link.pending_stop || watched)
    }

    /// The sequence number of the last event of `subagent`'s stream taken up.
    pub(crate) fn remote_last_seq(&self, subagent: SessionId) -> Option<u64> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .get(&subagent)
            .map(|link| link.last_seq)
    }

    /// The posture the remote brokered Subagent `subagent` inherits now from
    /// its spawner here, where its Remote was last told another, and that
    /// posture: owed its Remote.
    pub(crate) fn remote_posture_owed(
        &self,
        subagent: SessionId,
    ) -> Option<Option<InheritedApprovalPosture>> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent)?;
        let current = state.spawner_posture(link.parent);
        (current != link.meta.posture_told).then_some(current)
    }

    /// Takes up that the Remote of `subagent` was told it inherits `posture`.
    pub(crate) fn remote_posture_told(
        &self,
        subagent: SessionId,
        posture: Option<InheritedApprovalPosture>,
    ) -> Option<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        link.meta.posture_told = posture;
        Some(link.row())
    }

    /// Takes up what the Remote of `subagent` opened its `brokered-events`
    /// stream with: how it stands, its tree there, what waits in that tree,
    /// and the events it kept past what was taken up before, each taken up
    /// in turn. A stretch whose row still stands open here with nothing more
    /// working there settled while its Remote was not heard, telling no one
    /// — a restart of the Remote fails it so (ADR 0029) — and is settled and
    /// reported as the Remote now reads it. Answers the link as recorded.
    pub(crate) fn take_up_remote_snapshot(
        &self,
        subagent: SessionId,
        snapshot: BrokeredSubagentSnapshotEvent,
    ) -> Option<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let parent = {
            let link = state.remote_subagents.links.get_mut(&subagent)?;
            link.meta.reading = snapshot.reading;
            link.descendants = snapshot.tree.subagents;
            link.unanswered = false;
            link.parent
        };
        state.take_up_interventions(subagent, snapshot.interventions);
        for event in snapshot.buffered_events {
            state.take_up_remote_event(&self.storage, subagent, event.seq, event.event);
        }
        if let Some(link) = state.remote_subagents.links.get_mut(&subagent) {
            link.last_seq = link.last_seq.max(snapshot.seq);
        }
        state.settle_rows_unheard(&self.storage, subagent);
        state.remote_moved(&self.storage, parent);
        state
            .remote_subagents
            .links
            .get(&subagent)
            .map(RemoteLink::row)
    }

    /// Takes up one event of the `brokered-events` stream of `subagent`,
    /// numbered `seq`: passed over where an event so numbered was taken up
    /// already. Answers the link as recorded, where it still stands.
    pub(crate) fn take_up_remote_event(
        &self,
        subagent: SessionId,
        seq: u64,
        event: BrokeredSubagentEvent,
    ) -> Option<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let parent = state.remote_subagents.links.get(&subagent)?.parent;
        state.take_up_remote_event(&self.storage, subagent, seq, event);
        state.remote_moved(&self.storage, parent);
        state
            .remote_subagents
            .links
            .get(&subagent)
            .map(RemoteLink::row)
    }

    /// Takes up that the Remote of `subagent` does not answer now: nothing
    /// of it is current, so its entries read as unanswered and what waits in
    /// its tree is set aside from its parent's Standing, while its work
    /// reads as it last stood.
    pub(crate) fn remote_unanswered(&self, subagent: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if link.unanswered {
            return;
        }
        link.unanswered = true;
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
    }

    /// Opens the row of a stretch of the remote brokered Subagent
    /// `subagent`'s work a Delegation from the Agent of `caller` began as
    /// its Turn `turn_id` there, describing it as `description`.
    pub(crate) fn open_remote_resume(
        &self,
        caller: SessionId,
        subagent: SessionId,
        turn_id: TurnId,
        description: String,
    ) -> anyhow::Result<Option<RemoteSubagentRow>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let row = state.open_remote_row(&self.storage, caller, subagent, turn_id, description)?;
        let parent = state
            .remote_subagents
            .links
            .get(&subagent)
            .map(|link| link.parent);
        if let Some(parent) = parent {
            state.remote_moved(&self.storage, parent);
        }
        Ok(row)
    }

    /// Holds that a Delegation from the Agent of `caller` waits queued
    /// behind the remote brokered Subagent `subagent`'s work, sent as `act`
    /// and to be described as `description` once it begins.
    pub(crate) fn queue_remote_delegation(
        &self,
        caller: SessionId,
        subagent: SessionId,
        act: ActId,
        description: String,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(link) = state.remote_subagents.links.get_mut(&subagent) {
            link.queued.insert(
                act,
                QueuedRemote {
                    holder: caller,
                    description,
                },
            );
            link.meta.last_delegator = Some(caller);
        }
        state.remote_subagents.changed();
    }

    /// Takes up that the Agent of `caller` delegated to `subagent` again,
    /// into the stretch working there.
    pub(crate) fn remote_delegated(&self, caller: SessionId, subagent: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(link) = state.remote_subagents.links.get_mut(&subagent) {
            link.meta.last_delegator = Some(caller);
        }
    }

    /// The remote brokered Subagents an interrupt of `session_id` stops: each
    /// spawned by it or by a Session beneath it whose work runs on there.
    /// The stretches each has open report nothing from here on, an
    /// interrupt from above having stopped them.
    pub(crate) fn interrupt_remote_beneath(&self, session_id: SessionId) -> Vec<RemoteStop> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let subtree = state
            .subtree(session_id)
            .into_iter()
            .collect::<HashSet<_>>();
        let mut stops = Vec::new();
        for link in state.remote_subagents.links.values_mut() {
            if !subtree.contains(&link.parent) || !link.owes_more() {
                continue;
            }
            link.stopped_from_above
                .extend(link.meta.open_rows.iter().map(|row| row.turn_id));
            link.queued.clear();
            stops.push(RemoteStop {
                session_id: link.session_id,
                remote_name: link.remote_name.clone(),
                fingerprint: link.fingerprint.clone(),
            });
        }
        stops
    }

    /// Takes up that the Remote of `subagent` could not be asked to stop it
    /// for an interrupt from above: its open rows settle as interrupted here
    /// at once, its work reads as stopped, and the stop is owed its Remote
    /// once it answers. Answers the link as recorded.
    pub(crate) fn remote_stop_owed(&self, subagent: SessionId) -> Option<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let parent = state.remote_subagents.links.get(&subagent)?.parent;
        let rows = std::mem::take(
            &mut state
                .remote_subagents
                .links
                .get_mut(&subagent)?
                .meta
                .open_rows,
        );
        for row in rows {
            state.settle_remote_row(&self.storage, row, ActivityStatus::Interrupted, true);
        }
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        stood_still(&mut link.meta.reading, BrokeredSubagentStatus::Stopped);
        link.pending_stop = true;
        let row = link.row();
        state.remote_moved(&self.storage, parent);
        Some(row)
    }

    /// Takes up that the stop owed the Remote of `subagent` reached it.
    pub(crate) fn remote_stop_delivered(&self, subagent: SessionId) -> Option<RemoteSubagentRow> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        link.pending_stop = false;
        Some(link.row())
    }

    /// The remote brokered Subagents whose Remotes are owed a stop.
    pub(crate) fn remote_stops_owed(&self) -> Vec<RemoteStop> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .values()
            .filter(|link| link.pending_stop)
            .map(|link| RemoteStop {
                session_id: link.session_id,
                remote_name: link.remote_name.clone(),
                fingerprint: link.fingerprint.clone(),
            })
            .collect()
    }

    /// Takes up that the Pairing each remote brokered Subagent of `ended`
    /// lives under ended: the stretches its rows hold open settle as failed
    /// with no duration, each reported to its delegating Agent as ended with
    /// the Pairing, and nothing more of it is held, its entry leaving its
    /// parent's tree. Answers what was let go of.
    pub(crate) fn remote_pairings_ended(&self, ended: &[SessionId]) -> Vec<SessionId> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut gone = Vec::new();
        for subagent in ended {
            let Some(link) = state.remote_subagents.links.remove(subagent) else {
                continue;
            };
            for row in &link.meta.open_rows {
                state.settle_remote_row(&self.storage, *row, ActivityStatus::Failed, false);
                if link.stopped_from_above.contains(&row.turn_id) {
                    continue;
                }
                let report = SubagentReport::new(
                    link.session_id,
                    link.meta.name.clone(),
                    SubagentReportOutcome::Failed,
                    None,
                    None,
                    Some(PAIRING_ENDED),
                )
                .on_remote(link.remote_name.clone());
                state.hold_report(row.holder, report);
            }
            state.remote_moved(&self.storage, link.parent);
            gone.push(link.session_id);
        }
        state.remote_subagents.changed();
        gone
    }
}

/// `reading`, its work no longer running there, as `status` says it ended.
fn stood_still(reading: &mut RemoteReading, status: BrokeredSubagentStatus) {
    reading.status = status;
    reading.working_since = None;
    reading.monitoring_since = None;
    reading.owes_more = false;
    reading.still_running = BrokeredStillRunning::default();
    reading.queued_delegations = 0;
}

impl SessionStoreState {
    /// The posture a brokered Subagent spawned or delegated to by the Agent
    /// of `spawner` inherits, as its Remote is told it (ADR-0036).
    fn spawner_posture(&self, spawner: SessionId) -> Option<InheritedApprovalPosture> {
        self.sessions
            .get(&spawner)?
            .snapshot
            .session
            .approval_posture
            .as_ref()
            .map(|posture| InheritedApprovalPosture {
                value: posture.value.clone(),
                pinned: posture.pinned,
            })
    }

    /// Where the next Subagent `spawner` spawns stands among its Subagents.
    fn next_spawn_order(&self, spawner: SessionId) -> u32 {
        let spawned = self
            .sessions
            .get(&spawner)
            .into_iter()
            .flat_map(|record| &record.snapshot.activities)
            .filter_map(|activity| match activity {
                Activity::Subagent { session_id, .. } => Some(*session_id),
                _ => None,
            })
            .collect::<HashSet<_>>();
        u32::try_from(spawned.len()).unwrap_or(u32::MAX)
    }

    /// The concurrency cap this Server's `broker` puts on the tree `within`
    /// stands in, counting the brokered Subagents working on Remotes beneath
    /// its top-level Session — and in the trees they head there — beside
    /// those working here, where setting one more working would pass it:
    /// `resuming`, a remote brokered Subagent settled, or otherwise one a
    /// spawn adds.
    fn brokered_concurrency_cap_for_remote(
        &self,
        within: SessionId,
        resuming: Option<SessionId>,
        broker: &BrokerSettings,
    ) -> Option<BrokeredSpawnCap> {
        let (top_level, _) = self.ancestors(within).last()?;
        let remote = self.remote_working_beneath(top_level, resuming);
        self.concurrency_cap_among_with(
            self.actor_owners_beneath(top_level),
            None,
            broker.max_concurrent_subagents,
            remote,
        )
    }

    /// How many brokered Subagents work on Remotes beneath `top_level`, and
    /// in the trees they head there, passing over `except`.
    pub(super) fn remote_working_beneath(
        &self,
        top_level: SessionId,
        except: Option<SessionId>,
    ) -> u32 {
        if self.remote_subagents.links.is_empty() {
            return 0;
        }
        let subtree = self.subtree(top_level).into_iter().collect::<HashSet<_>>();
        self.remote_subagents
            .links
            .values()
            .filter(|link| subtree.contains(&link.parent) && Some(link.session_id) != except)
            .map(RemoteLink::working_count)
            .fold(0, u32::saturating_add)
    }

    /// Stands the row of a stretch of `link`'s work in the Transcript of
    /// `holder`, named `name` and describing `description`, naming its
    /// Remote and where it works there.
    fn stand_remote_row(
        &mut self,
        storage: &crate::storage::StorageSink,
        holder: SessionId,
        link: &RemoteLink,
        name: String,
        description: String,
        workspace_path: Option<PathBuf>,
    ) -> anyhow::Result<ActivityId> {
        let activity_id = ActivityId::new();
        let (session_id, origin, fingerprint) = (
            link.session_id,
            link.remote_name.clone(),
            link.fingerprint.clone(),
        );
        self.stand_row(storage, holder, |turn_id| Activity::Subagent {
            id: activity_id,
            turn_id,
            status: ActivityStatus::Active,
            name,
            description,
            model: None,
            session_id,
            brokered: true,
            duration_ms: None,
            delegated_at: None,
            origin: Some(origin),
            origin_fingerprint: Some(fingerprint),
            workspace_path,
        })?;
        Ok(activity_id)
    }

    /// Opens a row for the stretch `turn_id` of `subagent`'s work a
    /// Delegation from `holder`'s Agent began, describing it as
    /// `description`.
    fn open_remote_row(
        &mut self,
        storage: &crate::storage::StorageSink,
        holder: SessionId,
        subagent: SessionId,
        turn_id: TurnId,
        description: String,
    ) -> anyhow::Result<Option<RemoteSubagentRow>> {
        let Some(link) = self.remote_subagents.links.get(&subagent).cloned() else {
            return Ok(None);
        };
        if link.meta.open_rows.iter().any(|row| row.turn_id == turn_id) {
            return Ok(Some(link.row()));
        }
        let workspace_path = Some(link.meta.reading.workspace_path.clone());
        let activity_id = self.stand_remote_row(
            storage,
            holder,
            &link,
            link.meta.name.clone(),
            description,
            workspace_path,
        )?;
        let now = SessionTimestamp::now();
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return Ok(None);
        };
        link.meta.open_rows.push(OpenRow {
            turn_id,
            holder,
            activity_id,
            opened_at: now,
        });
        link.meta.last_delegator = Some(holder);
        // A stretch beginning there sets it working, as its Remote will say.
        if link.meta.reading.status != BrokeredSubagentStatus::Working {
            link.meta.reading.status = BrokeredSubagentStatus::Working;
            link.meta.reading.working_since = Some(now);
            link.meta.reading.owes_more = true;
        }
        Ok(Some(link.row()))
    }

    /// Settles `row` as `status` says, with the time since it stood where
    /// `timed`.
    fn settle_remote_row(
        &mut self,
        storage: &crate::storage::StorageSink,
        row: OpenRow,
        status: ActivityStatus,
        timed: bool,
    ) {
        let duration_ms = timed.then(|| SessionTimestamp::now().0.saturating_sub(row.opened_at.0));
        let still_open = self.sessions.get(&row.holder).is_some_and(|record| {
            record.snapshot.activities.iter().any(|activity| {
                matches!(
                    activity,
                    Activity::Subagent { id, status: ActivityStatus::Active, .. }
                        if *id == row.activity_id
                )
            })
        });
        if !still_open || self.is_deferred(row.holder) {
            return;
        }
        if let Err(error) = self.commit(
            storage,
            row.holder,
            vec![SessionChange::SubagentStatusChanged {
                activity_id: row.activity_id,
                status,
                duration_ms,
            }],
        ) {
            tracing::warn!(
                session_id = %row.holder,
                "a remote brokered subagent's row could not be settled: {error}"
            );
        }
    }

    /// Takes up one event of `subagent`'s stream, numbered `seq`.
    fn take_up_remote_event(
        &mut self,
        storage: &crate::storage::StorageSink,
        subagent: SessionId,
        seq: u64,
        event: BrokeredSubagentEvent,
    ) {
        {
            let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
                return;
            };
            if seq <= link.last_seq {
                return;
            }
            link.last_seq = seq;
        }
        match event {
            BrokeredSubagentEvent::ReadingChanged { reading } => {
                if let Some(link) = self.remote_subagents.links.get_mut(&subagent) {
                    link.meta.reading = reading;
                }
            }
            BrokeredSubagentEvent::TreeChanged { update } => {
                if update.change == SubagentTreeChange::TreeDeleted {
                    if let Some(link) = self.remote_subagents.links.remove(&subagent) {
                        for row in &link.meta.open_rows {
                            self.settle_remote_row(storage, *row, ActivityStatus::Failed, false);
                        }
                        self.remote_moved(storage, link.parent);
                    }
                    return;
                }
                if let Some(link) = self.remote_subagents.links.get_mut(&subagent) {
                    apply_tree_change(link, update.change);
                }
            }
            BrokeredSubagentEvent::InterventionsChanged { interventions } => {
                self.take_up_interventions(subagent, interventions);
            }
            BrokeredSubagentEvent::DelegationStarted { act_id, turn_id } => {
                let queued = self
                    .remote_subagents
                    .links
                    .get_mut(&subagent)
                    .and_then(|link| link.queued.remove(&act_id));
                if let Some(queued) = queued
                    && let Err(error) = self.open_remote_row(
                        storage,
                        queued.holder,
                        subagent,
                        turn_id,
                        queued.description,
                    )
                {
                    tracing::warn!(
                        session_id = %subagent,
                        "the row of a queued delegation that began on a remote could not stand: \
                         {error}"
                    );
                }
            }
            BrokeredSubagentEvent::SubagentReport {
                turn_id,
                outcome,
                stretch,
                excerpt,
                error,
                left_running,
                dropped_queued_delegations,
            } => self.take_up_remote_report(
                storage,
                subagent,
                RemoteReport {
                    turn_id,
                    outcome,
                    stretch,
                    excerpt,
                    error,
                    left_running,
                    dropped_queued_delegations,
                },
            ),
            BrokeredSubagentEvent::SubagentWorkEnded { ending, .. } => {
                let Some(link) = self.remote_subagents.links.get(&subagent) else {
                    return;
                };
                let Some(ending) = work_ending(ending) else {
                    return;
                };
                let recipient = link.meta.last_delegator.unwrap_or(link.parent);
                let report = SubagentWorkEnded {
                    subagent,
                    name: link.meta.name.clone(),
                    ending,
                    origin: Some(link.remote_name.clone()),
                };
                self.hold_report(recipient, report);
            }
            // What is asked in its tree is told as what waits there changes,
            // each Questionnaire once, which passes over one answered before
            // it was heard of.
            BrokeredSubagentEvent::QuestionnaireOwed { .. } | BrokeredSubagentEvent::Unknown => {}
        }
    }

    /// Takes up a report of a stretch of `subagent`'s work settling: its row
    /// settles, and its delegating Agent is told — unless an interrupt from
    /// above stopped it, which tells no one.
    fn take_up_remote_report(
        &mut self,
        storage: &crate::storage::StorageSink,
        subagent: SessionId,
        report: RemoteReport,
    ) {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        let Some(outcome) = report_outcome(report.outcome) else {
            return;
        };
        let stretch = match report.stretch {
            RemoteStretch::Delegated => SubagentStretch::Delegated,
            RemoteStretch::Continuation => SubagentStretch::Continuation,
            RemoteStretch::Unbegun => SubagentStretch::Unbegun,
            RemoteStretch::Unknown => return,
        };
        let row = match stretch {
            SubagentStretch::Unbegun => None,
            _ => link
                .meta
                .open_rows
                .iter()
                .position(|row| row.turn_id == report.turn_id)
                .map(|index| link.meta.open_rows.remove(index)),
        };
        let from_above = link.stopped_from_above.remove(&report.turn_id);
        let recipient = row
            .map(|row| row.holder)
            .or(link.meta.last_delegator)
            .unwrap_or(link.parent);
        let name = link.meta.name.clone();
        let remote_name = link.remote_name.clone();
        let duration_ms = row.map(|row| SessionTimestamp::now().0.saturating_sub(row.opened_at.0));
        if let Some(row) = row {
            let status = match outcome {
                SubagentReportOutcome::Completed => ActivityStatus::Completed,
                SubagentReportOutcome::Failed => ActivityStatus::Failed,
                SubagentReportOutcome::Stopped => ActivityStatus::Interrupted,
            };
            self.settle_remote_row(storage, row, status, true);
        }
        if from_above {
            return;
        }
        let left_running = LeftRunning {
            watches: report.left_running.watches,
            subagents: report.left_running.subagents,
            moving: report.left_running.moving,
            queued_delegations: report.left_running.queued_delegations,
        };
        let told = if stretch == SubagentStretch::Unbegun {
            SubagentReport::queued_delegations_dropped(
                subagent,
                name,
                report.dropped_queued_delegations,
                report.error.as_deref().unwrap_or_default(),
            )
        } else {
            SubagentReport::new(
                subagent,
                name,
                outcome,
                duration_ms,
                report.excerpt.as_deref(),
                report.error.as_deref(),
            )
            .left_working(stretch, left_running)
            .dropping_queued(report.dropped_queued_delegations)
        }
        .on_remote(remote_name);
        self.hold_report(recipient, told);
    }

    /// Settles each row of `subagent`'s stretches still standing open while
    /// nothing works there, as its Remote now reads its latest stretch, and
    /// tells the delegating Agent: a stretch that settled while its Remote
    /// was not heard, which told no one of it — failed, with no duration,
    /// where its Remote stopped under it (ADR 0029).
    fn settle_rows_unheard(&mut self, storage: &crate::storage::StorageSink, subagent: SessionId) {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if link.is_working() || link.meta.open_rows.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut link.meta.open_rows);
        let reading = link.meta.reading.clone();
        let (name, remote_name) = (link.meta.name.clone(), link.remote_name.clone());
        let from_above = link.stopped_from_above.clone();
        link.stopped_from_above.clear();
        let (outcome, status) = match reading.status {
            BrokeredSubagentStatus::Completed => {
                (SubagentReportOutcome::Completed, ActivityStatus::Completed)
            }
            BrokeredSubagentStatus::Stopped => {
                (SubagentReportOutcome::Stopped, ActivityStatus::Interrupted)
            }
            _ => (SubagentReportOutcome::Failed, ActivityStatus::Failed),
        };
        let settled_alike = outcome == SubagentReportOutcome::Completed;
        for row in rows {
            let duration_ms = reading.duration_ms.filter(|_| settled_alike);
            self.commit_remote_status(storage, row, status, duration_ms);
            if from_above.contains(&row.turn_id) {
                continue;
            }
            let report = SubagentReport::new(
                subagent,
                name.clone(),
                outcome,
                duration_ms,
                reading.message.as_deref().filter(|_| settled_alike),
                reading.error.as_deref(),
            )
            .on_remote(remote_name.clone());
            self.hold_report(row.holder, report);
        }
    }

    /// Settles `row` as `status` with `duration_ms`, where it still stands
    /// open.
    fn commit_remote_status(
        &mut self,
        storage: &crate::storage::StorageSink,
        row: OpenRow,
        status: ActivityStatus,
        duration_ms: Option<u64>,
    ) {
        if self.is_deferred(row.holder) {
            return;
        }
        if let Err(error) = self.commit(
            storage,
            row.holder,
            vec![SessionChange::SubagentStatusChanged {
                activity_id: row.activity_id,
                status,
                duration_ms,
            }],
        ) {
            tracing::warn!(
                session_id = %row.holder,
                "a remote brokered subagent's row could not be settled: {error}"
            );
        }
    }

    /// Takes up what waits on the user in `subagent`'s tree now, telling the
    /// Sidekick heading its parent's tree of each Questionnaire newly waiting
    /// there, once.
    fn take_up_interventions(
        &mut self,
        subagent: SessionId,
        interventions: Vec<SubagentInterventions>,
    ) {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        link.interventions = interventions;
        let parent = link.parent;
        let asked = link
            .interventions
            .iter()
            .flat_map(|entry| {
                entry
                    .pending_questionnaires
                    .iter()
                    .map(move |questionnaire| (entry.session_id, *questionnaire))
            })
            .filter(|(_, questionnaire)| !link.told_questionnaires.contains(questionnaire))
            .collect::<Vec<_>>();
        if asked.is_empty() {
            return;
        }
        let remote_name = link.remote_name.clone();
        link.told_questionnaires
            .extend(asked.iter().map(|(_, questionnaire)| *questionnaire));
        let Some((sidekick, child)) = self.sidekick_heading(parent, subagent) else {
            return;
        };
        let name = if child == subagent {
            self.remote_subagents
                .links
                .get(&subagent)
                .map(|link| link.meta.name.clone())
                .unwrap_or_default()
        } else {
            super::subagents::delegator(&self.sessions, child)
                .name
                .unwrap_or_default()
        };
        for (asking, questionnaire_id) in asked {
            self.hold_report(
                sidekick,
                SubagentQuestionnaire {
                    subagent: child,
                    name: name.clone(),
                    asking,
                    questionnaire_id,
                    origin: Some(remote_name.clone()),
                },
            );
        }
    }

    /// The Sidekick heading the tree `parent` stands in, and its brokered
    /// Subagent the remote brokered Subagent `subagent` stands in or
    /// beneath; `None` where no Sidekick heads it.
    fn sidekick_heading(
        &self,
        parent: SessionId,
        subagent: SessionId,
    ) -> Option<(SessionId, SessionId)> {
        let sidekick_workspace = self.sidekick_workspace.as_ref()?;
        let line = self.ancestors(parent).collect::<Vec<_>>();
        let (sidekick, record) = line.last()?;
        if record.snapshot.session.parent.is_some()
            || !sidekick_workspace.is_sidekicks(&record.snapshot.session)
        {
            return None;
        }
        let child = match line.as_slice() {
            [_] => subagent,
            [.., (child, child_record), _] if child_record.is_brokered_subagent() => *child,
            _ => return None,
        };
        Some((*sidekick, child))
    }

    /// Re-derives what `parent` and every Session above it read of the
    /// remote brokered Subagents beneath them — Working, Monitoring, what
    /// waits, and their tree — and says something moved to whoever waits on
    /// them.
    fn remote_moved(&mut self, storage: &crate::storage::StorageSink, parent: SessionId) {
        if self.sessions.contains_key(&parent) && !self.is_deferred(parent) {
            self.reconcile_liveness(storage, parent);
            self.reconcile_interventions(storage, parent);
            self.announce_subagent_tree(parent);
        }
        self.remote_subagents.changed();
    }

    /// The working intervals of the remote brokered Subagents spawned by any
    /// of `subtree`, and the earliest moment any of them, or any Session
    /// beneath them there, began Monitoring.
    pub(super) fn remote_liveness(
        &self,
        subtree: &[SessionId],
    ) -> (
        Vec<(SessionTimestamp, Option<SessionTimestamp>)>,
        Option<SessionTimestamp>,
    ) {
        if self.remote_subagents.links.is_empty() {
            return (Vec::new(), None);
        }
        let mut working = Vec::new();
        let mut monitoring: Option<SessionTimestamp> = None;
        for link in self
            .remote_subagents
            .links
            .values()
            .filter(|link| subtree.contains(&link.parent))
        {
            let reading = &link.meta.reading;
            if link.is_working() {
                working.push((reading.working_since.unwrap_or(link.created_at), None));
            }
            for entry in &link.descendants {
                if entry.status == ActivityStatus::Active
                    && let Some(since) = entry.working_since
                {
                    working.push((since, None));
                }
            }
            let watched = std::iter::once(reading.monitoring_since)
                .chain(link.descendants.iter().map(|entry| entry.monitoring_since))
                .flatten()
                .min();
            monitoring = match (monitoring, watched) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (left, right) => left.or(right),
            };
        }
        (working, monitoring)
    }

    /// What waits on the user in the trees the remote brokered Subagents
    /// beneath `current` head on their Remotes — each Remote answering now —
    /// as `current` reads it: each by the Session asking, and the Subagent
    /// directly beneath `current` it stands in or beneath.
    pub(super) fn remote_interventions(
        &self,
        current: SessionId,
        subtree: &[SessionId],
    ) -> Vec<SubagentInterventions> {
        let mut reading = Vec::new();
        for link in self.remote_subagents.links.values() {
            if link.unanswered || !subtree.contains(&link.parent) {
                continue;
            }
            let (via, via_origin) = if link.parent == current {
                (link.session_id, Some(link.remote_name.clone()))
            } else {
                let mut via = link.parent;
                while let Some(parent) = self
                    .sessions
                    .get(&via)
                    .and_then(|record| record.snapshot.session.parent)
                {
                    if parent == current {
                        break;
                    }
                    via = parent;
                }
                (via, None)
            };
            for entry in &link.interventions {
                reading.push(SubagentInterventions {
                    via_session_id: via,
                    origin: Some(link.remote_name.clone()),
                    origin_fingerprint: Some(link.fingerprint.clone()),
                    via_origin: via_origin.clone(),
                    ..entry.clone()
                });
            }
        }
        reading
    }

    /// The entry the remote brokered Subagent `session_id`, spawned by
    /// `spawner`, stands as in its tree, standing `spawn_order` among its
    /// spawner's Subagents, followed by the Sessions its Remote holds
    /// beneath it; `None` where none is held.
    pub(super) fn remote_entries(
        &self,
        spawner: SessionId,
        session_id: SessionId,
        spawn_order: u32,
    ) -> Option<Vec<SubagentTreeEntry>> {
        let link = self.remote_subagents.links.get(&session_id)?;
        if link.parent != spawner {
            return None;
        }
        let mut entries = vec![link.entry(spawn_order)];
        entries.extend(link.descendant_entries());
        Some(entries)
    }

    /// Whether `activity` is a row of a remote brokered Subagent's stretch
    /// this process stood and still follows.
    pub(super) fn follows_remote_row(&self, activity: ActivityId) -> bool {
        self.remote_subagents.links.values().any(|link| {
            link.meta
                .open_rows
                .iter()
                .any(|row| row.activity_id == activity)
        })
    }

    /// Lets go of every remote brokered Subagent a Session among `deleted`
    /// spawned, answering each as recorded, each owed a deletion on its
    /// Remote.
    pub(super) fn forget_remote_subagents(&mut self, deleted: &[SessionId]) -> RemoteDeletions {
        let gone = self
            .remote_subagents
            .links
            .values()
            .filter(|link| deleted.contains(&link.parent))
            .map(|link| link.session_id)
            .collect::<Vec<_>>();
        let mut deletions = Vec::new();
        for session_id in gone {
            if let Some(link) = self.remote_subagents.links.remove(&session_id) {
                let mut row = link.row();
                row.pending_delete = true;
                deletions.push(row);
            }
        }
        if !deletions.is_empty() {
            self.remote_subagents.changed();
        }
        deletions
    }

    /// Tells whoever asked that the remote brokered Subagents in the tree
    /// `head` heads are wanted followed again, some Client watching it.
    pub(super) fn want_remote_follows(&mut self, head: SessionId) {
        if self.remote_subagents.links.is_empty() {
            return;
        }
        let subtree = self.subtree(head).into_iter().collect::<HashSet<_>>();
        let wanted = self
            .remote_subagents
            .links
            .values()
            .filter(|link| subtree.contains(&link.parent))
            .map(|link| link.session_id)
            .collect::<Vec<_>>();
        if let Some(notices) = &self.remote_subagents.follow_notices {
            for session_id in wanted {
                if notices.send(session_id).is_err() {
                    self.remote_subagents.follow_notices = None;
                    break;
                }
            }
        }
    }
}

/// A report of a stretch of a remote brokered Subagent's work, as its Remote
/// told it.
struct RemoteReport {
    turn_id: TurnId,
    outcome: RemoteOutcome,
    stretch: RemoteStretch,
    excerpt: Option<String>,
    error: Option<String>,
    left_running: RemoteLeftRunning,
    dropped_queued_delegations: usize,
}

/// How a stretch settled, as a Report says it; `None` for a kind this build
/// does not know.
fn report_outcome(outcome: RemoteOutcome) -> Option<SubagentReportOutcome> {
    match outcome {
        RemoteOutcome::Completed => Some(SubagentReportOutcome::Completed),
        RemoteOutcome::Failed => Some(SubagentReportOutcome::Failed),
        RemoteOutcome::Stopped => Some(SubagentReportOutcome::Stopped),
        RemoteOutcome::Unknown => None,
    }
}

/// How the last of a remote Subagent's work ended, as a Report says it;
/// `None` for a kind this build does not know.
fn work_ending(ending: RemoteEnding) -> Option<WorkEnding> {
    Some(match ending {
        RemoteEnding::WatchesWokeNoOne => WorkEnding::WatchesWokeNoOne,
        RemoteEnding::WatchesSettledWithinAnotherTurn => {
            WorkEnding::WatchesSettledWithinAnotherTurn
        }
        RemoteEnding::SubagentsWakeNoOne => WorkEnding::SubagentsWakeNoOne,
        RemoteEnding::SubagentsReportedWithinAnotherTurn => {
            WorkEnding::SubagentsReportedWithinAnotherTurn
        }
        RemoteEnding::MoveWakesNoOne => WorkEnding::MoveWakesNoOne,
        RemoteEnding::MoveTakenWithinAnotherTurn => WorkEnding::MoveTakenWithinAnotherTurn,
        RemoteEnding::Unknown => return None,
    })
}

/// Applies one change to the tree `link` heads on its Remote to what is held
/// of the Sessions beneath it there. A change to its own reading travels as
/// a change of reading too, which is what its own entry reads.
fn apply_tree_change(link: &mut RemoteLink, change: SubagentTreeChange) {
    let descendants = &mut link.descendants;
    match change {
        SubagentTreeChange::SubagentSpawned { entry } => {
            match descendants
                .iter_mut()
                .find(|held| held.session_id == entry.session_id)
            {
                Some(held) => *held = entry,
                None => descendants.push(entry),
            }
        }
        SubagentTreeChange::SubagentRemoved { session_id, .. } => {
            let mut gone = HashSet::from([session_id]);
            // Everything beneath it leaves with it.
            loop {
                let before = gone.len();
                for entry in descendants.iter() {
                    if gone.contains(&entry.parent_session_id) {
                        gone.insert(entry.session_id);
                    }
                }
                if gone.len() == before {
                    break;
                }
            }
            descendants.retain(|entry| !gone.contains(&entry.session_id));
        }
        SubagentTreeChange::SubagentWorkingChanged {
            session_id,
            status,
            worked_ms,
            working_since,
            monitoring_since,
        } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.status = status;
                entry.worked_ms = worked_ms;
                entry.working_since = working_since;
                entry.monitoring_since = monitoring_since;
            }
        }
        SubagentTreeChange::SubagentRetitled {
            session_id,
            name,
            title,
        } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.name = name;
                entry.title = title;
            }
        }
        SubagentTreeChange::SubagentModelChanged { session_id, model } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.model = Some(model);
            }
        }
        SubagentTreeChange::NeedsInterventionChanged {
            session_id,
            needs_intervention,
            waiting,
        } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.needs_intervention = needs_intervention;
                entry.waiting = waiting;
            }
        }
        SubagentTreeChange::SubagentQueuedDelegationsChanged {
            session_id,
            queued_delegations,
        } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.queued_delegations = queued_delegations;
            }
        }
        SubagentTreeChange::SubagentWorkspaceChanged {
            session_id,
            workspace_path,
            workspace_icon,
        } => {
            if let Some(entry) = descendants
                .iter_mut()
                .find(|entry| entry.session_id == session_id)
            {
                entry.workspace_path = workspace_path;
                entry.workspace_icon = workspace_icon;
            }
        }
        _ => {}
    }
}
