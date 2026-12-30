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
//! A Subagent whose work this Server has stopped answering for — an
//! interrupt from above stopped it, or this Server restarted under a stretch
//! of it (ADR 0029) — is let go of: its open rows settle here at once, and
//! whatever its Remote says of that work afterwards reports nothing and
//! sets no one Working, until another Delegation takes it up again. That it
//! was let go of is recorded with its link, so a restart keeps it so.
//!
//! A Subagent whose Pairing ends, or whose Remote holds it no longer, ends
//! here: its open rows settle as failed, its delegating Agent is told why,
//! and it leaves its parent's tree.
//!
//! Nothing here reaches the Remote: the Server's operations ask it, follow
//! it, and record each link as the store reads it, and tell the store what
//! they hear.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::protocol::{
    ActId, Activity, ActivityId, ActivityStatus, BrokerForgeWrites, BrokerSettings,
    BrokeredStillRunning, BrokeredSubagentEvent, BrokeredSubagentReading as RemoteReading,
    BrokeredSubagentSnapshotEvent, BrokeredSubagentStatus, InheritedApprovalPosture,
    LeftRunning as RemoteLeftRunning, ProviderId, SessionChange, SessionId, SessionTimestamp,
    SpawnerForgeReach, SubagentInterventions, SubagentReportOutcome as RemoteOutcome,
    SubagentStretch as RemoteStretch, SubagentTreeChange, SubagentTreeEntry, TurnId,
    WorkEnding as RemoteWorkEnding,
};
use crate::provider::{
    LeftRunning, SubagentQuestionnaire, SubagentReport, SubagentReportOutcome, SubagentStretch,
    SubagentWorkEnded, WorkEnding,
};
use crate::storage::{RemoteSubagentRow, StorageSink};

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
    /// What its Remote was last told it inherits; none where nothing is known
    /// of that.
    #[serde(default)]
    told: Option<Inherited>,
    /// How its work stood as this Server let go of it, where it did: an
    /// interrupt from above stopped it, or a restart failed it. Whatever its
    /// Remote says of that work afterwards reports nothing and sets no one
    /// Working, until a Delegation takes it up again.
    #[serde(default)]
    let_go: Option<BrokeredSubagentStatus>,
}

/// What a brokered Subagent on a Remote inherits from the Session here that
/// spawned it, as its Remote is told it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Inherited {
    pub(crate) posture: Option<InheritedApprovalPosture>,
    pub(crate) forge: SpawnerForgeReach,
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

impl OpenRow {
    /// How long the stretch it stands for has worked, as this Server saw it.
    fn worked_ms(self) -> u64 {
        SessionTimestamp::now().0.saturating_sub(self.opened_at.0)
    }
}

/// A Delegation queued behind a remote brokered Subagent's work, which its
/// Remote names by the act it was sent as once it begins: the Session whose
/// Agent sent it, what its row is to describe, and how many fresh readings
/// of the Subagent this Server had asked for when its Remote answered that
/// it queued, so none asked for earlier, which may tell of the Subagent
/// before it was queued, can drop it.
#[derive(Clone, Debug)]
struct QueuedRemote {
    seconds: Option<u64>,
    holder: SessionId,
    description: String,
    readings_asked: u64,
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
    unreachable_since: Option<SessionTimestamp>,
    queued: HashMap<ActId, QueuedRemote>,
    /// How many fresh readings of it — each stream opening with one, and
    /// each read — this Server has asked its Remote for.
    readings_asked: u64,
    /// The Questionnaires asked in its tree a Sidekick was told of, by their
    /// Activities.
    told_questionnaires: HashSet<ActivityId>,
}

impl RemoteLink {
    fn observation(&self) -> Option<super::inactivity::Observation<'_>> {
        let reading = &self.meta.reading;
        if self.meta.let_go.is_some()
            || self.pending_stop
            || !(self.is_working() || self.unanswered && self.owes_more())
        {
            return None;
        }
        let progress = reading.progress.as_deref();
        let row = self.meta.open_rows.last();
        Some(super::inactivity::Observation {
            child: self.session_id,
            recipient: row
                .map(|r| r.holder)
                .or(self.meta.last_delegator)
                .unwrap_or(self.parent),
            turn: progress
                .map(|p| p.turn_id)
                .or_else(|| row.map(|r| r.turn_id)),
            evidence: progress
                .map(|p| p.last_output_at.unwrap_or(p.started_at))
                .or_else(|| row.map(|r| r.opened_at))
                .or(reading.working_since)
                .unwrap_or(self.created_at),
            waiting: !self.unanswered
                && (progress.is_some_and(|p| p.waiting) || reading.needs_intervention),
            unreachable: self.unreachable_since,
            remote: Some(&self.remote_name),
            progress,
        })
    }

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

    fn target(&self) -> RemoteTarget {
        RemoteTarget {
            session_id: self.session_id,
            parent: self.parent,
            remote_name: self.remote_name.clone(),
            fingerprint: self.fingerprint.clone(),
        }
    }

    /// Whether its work runs on there for this Server: its own latest
    /// stretch, unless this Server let go of it.
    fn is_working(&self) -> bool {
        self.meta.let_go.is_none() && self.meta.reading.status == BrokeredSubagentStatus::Working
    }

    /// Whether anything more is owed of it: a stretch working, work it left
    /// going, a Delegation queued behind it here, or a row standing open.
    fn owes_more(&self) -> bool {
        self.meta.let_go.is_none()
            && (self.is_working()
                || self.meta.reading.owes_more
                || !self.queued.is_empty()
                || !self.meta.open_rows.is_empty())
    }

    /// Whether a Watch holds it, or a Session beneath it there, for this
    /// Server.
    fn is_monitoring(&self) -> bool {
        self.meta.let_go.is_none()
            && (self.meta.reading.monitoring_since.is_some()
                || self
                    .descendants
                    .iter()
                    .any(|entry| entry.monitoring_since.is_some()))
    }

    /// Takes up how its Remote said it stood in the reading this Server
    /// asked for as the `asked`th. A Remote holding nothing queued behind it
    /// with nothing working begins nothing more, so whatever this Server
    /// held queued there before asking was dropped, and is owed no longer.
    fn take_fresh_reading(&mut self, asked: u64, reading: RemoteReading) {
        if holds_nothing_queued(&reading) {
            self.queued
                .retain(|_, queued| queued.readings_asked >= asked);
        }
        self.meta.reading = reading;
    }

    /// Whether its Remote last said along its stream that it holds nothing
    /// queued behind its work while this Server holds some queued there.
    /// Such a reading drops nothing: it may have been told before a
    /// Delegation whose queueing was answered sooner. Most drops are told
    /// otherwise — a failure, or a stop by anyone but this Server, in a
    /// Report; a stop this Server asked, in the stop's answer; a restart of
    /// the Remote, in the snapshot opening the next stream — but a stop
    /// whose answer was lost is not, so a fresh reading is to settle it.
    fn queue_in_doubt(&self) -> bool {
        !self.queued.is_empty() && holds_nothing_queued(&self.meta.reading)
    }

    /// Takes it up again for a Delegation from `holder`'s Agent.
    fn taken_up_by(&mut self, holder: SessionId) {
        self.meta.last_delegator = Some(holder);
        self.meta.let_go = None;
    }

    /// Its entry in its parent's tree, as the Server heading that tree names
    /// it: as it stood when it was let go of while its Remote still says it
    /// works.
    fn entry(&self, spawn_order: u32) -> SubagentTreeEntry {
        let reading = &self.meta.reading;
        let let_go = self
            .meta
            .let_go
            .filter(|_| reading.status == BrokeredSubagentStatus::Working);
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
            status: activity_status(let_go.unwrap_or(reading.status)),
            worked_ms: reading.worked_ms,
            working_since: reading.working_since.filter(|_| let_go.is_none()),
            // One let go of is Monitoring for no one here, whatever its Remote
            // has yet to say of the Watches it was asked to stop.
            monitoring_since: reading
                .monitoring_since
                .filter(|_| self.meta.let_go.is_none()),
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

    /// How many brokered Subagents work in the tree it heads there for this
    /// Server, itself among them where it works.
    fn working_count(&self) -> u32 {
        if self.meta.let_go.is_some() {
            return 0;
        }
        let own = u32::from(self.is_working());
        let beneath = self
            .descendants
            .iter()
            .filter(|entry| entry.brokered && entry.status == ActivityStatus::Active)
            .count();
        own.saturating_add(u32::try_from(beneath).unwrap_or(u32::MAX))
    }
}

/// Whether a remote brokered Subagent reading as `reading` holds nothing
/// queued behind its work there and does nothing, so begins nothing more.
fn holds_nothing_queued(reading: &RemoteReading) -> bool {
    reading.queued_delegations == 0 && reading.status != BrokeredSubagentStatus::Working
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
    /// The slots spawns asked of Remotes hold under the concurrency cap
    /// until each stands or is refused: each spawn's Subagent, by the Session
    /// spawning it.
    reserved: HashMap<SessionId, SessionId>,
    changes: watch::Sender<u64>,
    /// Whoever asked to hear which remote brokered Subagents are wanted
    /// followed again: those in a tree some Client began to watch.
    follow_notices: Option<mpsc::UnboundedSender<SessionId>>,
}

impl Default for RemoteSubagents {
    fn default() -> Self {
        Self {
            links: HashMap::new(),
            reserved: HashMap::new(),
            changes: watch::channel(0).0,
            follow_notices: None,
        }
    }
}

impl RemoteSubagents {
    pub(super) fn shrink_sparse(&mut self) {
        super::shrink_sparse_map(&mut self.links);
        super::shrink_sparse_map(&mut self.reserved);
    }

    pub(super) fn observations(&self) -> impl Iterator<Item = super::inactivity::Observation<'_>> {
        self.links.values().filter_map(RemoteLink::observation)
    }

    pub(super) fn progress(&self, child: SessionId) -> Option<&crate::protocol::BrokeredProgress> {
        let link = self.links.get(&child)?;
        if link.unanswered {
            return None;
        }
        link.meta.reading.progress.as_deref()
    }

    pub(super) fn unreachable_since(&self, child: SessionId) -> Option<SessionTimestamp> {
        self.links.get(&child)?.unreachable_since
    }

    pub(super) fn changed(&self) {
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
    pub(crate) inherited: Inherited,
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
    pub(crate) inherited: Inherited,
}

/// A remote brokered Subagent as this Server reaches it: its Session, the
/// Session here that spawned it, and its Remote by name and Pairing.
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

/// The remote brokered Subagents a deletion here took with it, each owed a
/// deletion on its Remote.
pub(crate) type RemoteDeletions = Vec<RemoteSubagentRow>;

/// How soon what changed of a link is to be recorded: at once, for what a
/// restart must find — its rows, what is owed its Remote, that it was let go
/// of — or with the next write, for what it was last heard saying.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Persist {
    Now,
    Later,
}

/// What taking up something its Remote said of a Subagent came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Heard {
    /// It is held as it was said to be, to be recorded so soon.
    Changed(Persist),
    /// Its Remote deleted it, which this Server did not ask. It is held still,
    /// for whoever heard it to ask why and end it.
    Deleted,
    /// Nothing: it was heard before, or is held no more.
    Nothing,
}

/// Why a remote brokered Subagent ended here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemoteEnding {
    /// The Pairing with its Remote ended, on either side.
    PairingEnded,
    /// Its Remote holds it no longer.
    Gone,
    /// Its Remote no longer lets Agents here act there, so it stopped and
    /// deleted it (ADR-0106).
    Disallowed,
}

impl RemoteEnding {
    /// What the delegating Agent is told it failed with.
    fn words(self) -> &'static str {
        match self {
            Self::PairingEnded => {
                "the pairing with the remote it worked on ended, so Shaman can no longer reach it"
            }
            Self::Gone => "the remote it worked on no longer holds it",
            Self::Disallowed => {
                "the remote it worked on no longer allows agents here to act there, so it was \
                 stopped"
            }
        }
    }
}

/// What taking up the remote brokered Subagents recorded before this Server
/// started found.
#[derive(Debug, Default)]
pub(crate) struct TakenUp {
    /// Those owed a deletion on their Remotes: asked for before, or whose
    /// parent here is gone.
    pub(crate) orphans: Vec<RemoteSubagentRow>,
    /// Those whose records changed as they were taken up.
    pub(crate) rerecorded: Vec<SessionId>,
    /// Those wanted followed: owing more, owed a stop, or standing in a
    /// watched tree.
    pub(crate) to_follow: Vec<SessionId>,
}

impl SessionStore {
    /// Takes up the remote brokered Subagents recorded before this Server
    /// started, linking each to its parent again. One whose parent is gone
    /// is owed a deletion on its Remote. One whose stretch stood open when
    /// Shaman stopped was told of by no one since, so its row settles as
    /// failed once its Transcript is read (ADR 0029), this Server lets go of
    /// its work, and its Remote is owed a stop. That stop is owed across
    /// every restart until the Remote answers it or the Pairing ends; a stop
    /// an interrupt owed is owed no longer. Each tree a Client already
    /// watches is told of what it holds.
    pub(crate) fn take_up_remote_subagents(&self, rows: Vec<RemoteSubagentRow>) -> TakenUp {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut taken = TakenUp::default();
        for mut row in rows {
            if !row.pending_delete && !state.names_a_session_here(row.parent_session_id) {
                row.pending_delete = true;
                taken.rerecorded.push(row.session_id);
            }
            if row.pending_delete {
                taken.orphans.push(row);
                continue;
            }
            let Ok(mut meta) = serde_json::from_str::<RemoteMeta>(&row.cached_meta_json) else {
                tracing::warn!(
                    session_id = %row.session_id,
                    "a remote brokered subagent's record could not be read, and was passed over"
                );
                continue;
            };
            let mut link = RemoteLink {
                session_id: row.session_id,
                parent: row.parent_session_id,
                remote_name: row.remote_name.clone(),
                fingerprint: row.fingerprint.clone(),
                spawn_order: row.spawn_order,
                created_at: row.created_at,
                meta: meta.clone(),
                last_seq: row.last_seq,
                // Only a restart lets go of work as failed, so a stop owed
                // one let go of so is the stop a restart owes, still
                // unanswered.
                pending_stop: row.pending_stop
                    && meta.let_go == Some(BrokeredSubagentStatus::Failed),
                descendants: Vec::new(),
                interventions: Vec::new(),
                unanswered: false,
                unreachable_since: None,
                queued: HashMap::new(),
                readings_asked: 0,
                told_questionnaires: HashSet::new(),
            };
            if meta.let_go.is_none()
                && (!meta.open_rows.is_empty()
                    || meta.reading.status == BrokeredSubagentStatus::Working)
            {
                meta.open_rows.clear();
                meta.let_go = Some(BrokeredSubagentStatus::Failed);
                link.meta = meta;
                link.pending_stop = true;
            }
            if link.row() != row {
                taken.rerecorded.push(link.session_id);
            }
            if link.owes_more() || link.pending_stop {
                taken.to_follow.push(link.session_id);
            }
            let parent = link.parent;
            state.remote_subagents.links.insert(link.session_id, link);
            if let Some(head) = state.top_level_of(parent)
                && state.subagent_trees.is_watched(head)
            {
                taken.to_follow.push(row.session_id);
            }
            state.remote_moved(&self.storage, parent);
        }
        taken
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

    /// The remote brokered Subagent `subagent` as its link records it now;
    /// `None` where none is held.
    pub(crate) fn remote_link_row(&self, subagent: SessionId) -> Option<RemoteSubagentRow> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .get(&subagent)
            .map(RemoteLink::row)
    }

    /// What a spawn on a Remote by the Agent of `caller` of the Subagent
    /// `subagent` is asked with, or why it is refused before anything is
    /// asked: `caller` not held, or the spawn passing either of this Server's
    /// caps, counting the brokered Subagents working on Remotes beneath the
    /// caller's top-level Session — and the spawns asked there not yet
    /// answered — beside its own. A spawn not refused holds its slot under
    /// the concurrency cap from now on, in the same moment it was counted,
    /// until its Subagent stands or [`Self::release_remote_spawn`] lets go of
    /// it.
    pub(crate) fn remote_spawn_terms(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Result<RemoteSpawnTerms, BrokeredSpawnError> {
        let broker = self.settings.borrow().settings.broker;
        let mut state = self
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
        let terms = RemoteSpawnTerms {
            root_session_id: root,
            delegator_name: super::subagents::delegator(&state.sessions, caller).name,
            ancestor_depth,
            max_depth: broker.max_depth,
            max_concurrent: broker.max_concurrent_subagents,
            inherited: state.inherited_from(caller, broker.forge_writes),
        };
        state.remote_subagents.reserved.insert(subagent, caller);
        Ok(terms)
    }

    /// Lets go of the slot the spawn of `subagent` on a Remote held under
    /// the concurrency cap, its spawn refused or abandoned; nothing where it
    /// holds none, standing already.
    pub(crate) fn release_remote_spawn(&self, subagent: SessionId) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .reserved
            .remove(&subagent);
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
    ) -> Result<(u32, Inherited), BrokeredSpawnCap> {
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
        let spawner = link.map_or(caller, |link| link.parent);
        Ok((
            broker.max_concurrent_subagents,
            state.inherited_from(spawner, broker.forge_writes),
        ))
    }

    /// Stands the remote brokered Subagent its Remote spawned for the Agent
    /// of `caller`: linked beneath `caller`, and its first stretch standing
    /// as a row naming its Remote in the Turn that Agent works in — or a
    /// Continuation begun to hold it — leading into its Session there.
    pub(crate) fn stand_remote_subagent(
        &self,
        caller: SessionId,
        spawned: RemoteSpawned,
    ) -> anyhow::Result<()> {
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
                    progress: None,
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
                told: Some(spawned.inherited),
                let_go: None,
            },
            last_seq: 0,
            pending_stop: false,
            descendants: Vec::new(),
            interventions: Vec::new(),
            unanswered: false,
            unreachable_since: None,
            queued: HashMap::new(),
            readings_asked: 0,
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
        // The slot its spawn held is its own now it stands.
        state.remote_subagents.reserved.remove(&link.session_id);
        state.remote_subagents.links.insert(link.session_id, link);
        state.remote_moved(&self.storage, caller);
        Ok(())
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
        Some(Ok(link.target()))
    }

    /// The remote brokered Subagent `subagent`, where one is held.
    pub(crate) fn remote_target(&self, subagent: SessionId) -> Option<RemoteTarget> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .get(&subagent)
            .map(RemoteLink::target)
    }

    /// Every remote brokered Subagent held.
    pub(crate) fn remote_targets(&self) -> Vec<RemoteTarget> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .values()
            .map(RemoteLink::target)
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
    /// rather than streamed, in the `asked`th fresh reading this Server
    /// asked for, as [`RemoteLink::take_fresh_reading`] takes it.
    pub(crate) fn take_up_remote_reading(
        &self,
        subagent: SessionId,
        asked: u64,
        reading: RemoteReading,
    ) -> Option<Persist> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        let queued = link.queued.len();
        let unchanged = link.meta.reading == reading;
        link.take_fresh_reading(asked, reading);
        if unchanged && link.queued.len() == queued {
            return None;
        }
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
        Some(Persist::Later)
    }

    /// Whether `session_id`, on the Remote paired by `fingerprint`, is a
    /// remote brokered Subagent the Agent of `delegating` or a Session
    /// beneath it spawned, or a Session that Subagent's Remote holds beneath
    /// it: in `delegating`'s own tree.
    pub(crate) fn stands_in_own_remote_tree(
        &self,
        delegating: SessionId,
        fingerprint: &str,
        session_id: SessionId,
    ) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.remote_subagents.links.values().any(|link| {
            link.fingerprint == fingerprint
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

    /// The Sidekick heading, on this Server, the tree `session_id` on the
    /// Remote paired as `remote_name` stands in — as a remote brokered
    /// Subagent a Session of that tree spawned, or a Session its Remote holds
    /// beneath one — where a Sidekick heads it.
    pub(crate) fn remote_tree_sidekick(
        &self,
        remote_name: &str,
        session_id: SessionId,
    ) -> Option<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let sidekick_workspace = state.sidekick_workspace.as_ref()?;
        let link = state.remote_subagents.links.values().find(|link| {
            link.remote_name == remote_name
                && (link.session_id == session_id
                    || link
                        .descendants
                        .iter()
                        .any(|entry| entry.session_id == session_id))
        })?;
        let head = state.top_level_of(link.parent)?;
        state
            .sessions
            .get(&head)
            .is_some_and(|record| sidekick_workspace.is_sidekicks(&record.snapshot.session))
            .then_some(head)
    }

    /// Takes up that the Remote paired by `fingerprint` is paired as `name`
    /// now, answering each remote brokered Subagent renamed so.
    pub(crate) fn remote_renamed(&self, fingerprint: &str, name: &str) -> Vec<SessionId> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut renamed = Vec::new();
        for link in state.remote_subagents.links.values_mut() {
            if link.fingerprint == fingerprint && link.remote_name != name {
                link.remote_name = name.to_owned();
                renamed.push((link.session_id, link.parent));
            }
        }
        for (_, parent) in &renamed {
            state.remote_moved(&self.storage, *parent);
        }
        renamed
            .into_iter()
            .map(|(session_id, _)| session_id)
            .collect()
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

    /// Counts that this Server is asking the Remote of `subagent` for a
    /// fresh reading of it, opening a stream or reading it, answering which
    /// that is; `0` where it is held no more.
    pub(crate) fn remote_reading_asked(&self, subagent: SessionId) -> u64 {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .remote_subagents
            .links
            .get_mut(&subagent)
            .map_or(0, |link| {
                link.readings_asked += 1;
                link.readings_asked
            })
    }

    /// Whether what the Remote of `subagent` last said along its stream
    /// leaves the Delegations queued there in doubt, for a fresh reading to
    /// settle: see [`RemoteLink::queue_in_doubt`].
    pub(crate) fn remote_queue_in_doubt(&self, subagent: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .get(&subagent)
            .is_some_and(RemoteLink::queue_in_doubt)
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

    /// What the remote brokered Subagent `subagent` inherits now from its
    /// spawner here, and what its Remote was last told it does.
    pub(crate) fn remote_inheritance(
        &self,
        subagent: SessionId,
    ) -> Option<(Inherited, Option<Inherited>)> {
        let forge_writes = self.settings.borrow().settings.broker.forge_writes;
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get(&subagent)?;
        Some((
            state.inherited_from(link.parent, forge_writes),
            link.meta.told.clone(),
        ))
    }

    /// Takes up that the Remote of `subagent` was told it inherits
    /// `inherited`.
    pub(crate) fn remote_inheritance_told(
        &self,
        subagent: SessionId,
        inherited: Inherited,
    ) -> Option<Persist> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        if link.meta.told.as_ref() == Some(&inherited) {
            return None;
        }
        link.meta.told = Some(inherited);
        Some(Persist::Later)
    }

    /// Takes up what the Remote of `subagent` opened its `brokered-events`
    /// stream with: how it stands, its tree there, what waits in that tree,
    /// and the events it kept past what was taken up before, each taken up
    /// in turn. Every event it kept came before its reading, so how it
    /// stands is what that reading says once they are all taken up, however
    /// any of them — a queued Delegation beginning — set it meanwhile. That
    /// reading is the `asked`th this Server asked for, and is taken as
    /// [`RemoteLink::take_fresh_reading`] takes it. A
    /// stretch whose row still stands open here with nothing more working
    /// there settled while its Remote was not heard, telling no one — a
    /// restart of the Remote fails it so (ADR 0029) — and is settled and
    /// reported as the Remote now reads it. `None` where it is held no more.
    pub(crate) fn take_up_remote_snapshot(
        &self,
        subagent: SessionId,
        asked: u64,
        snapshot: BrokeredSubagentSnapshotEvent,
    ) -> Heard {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let parent = {
            let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
                return Heard::Nothing;
            };
            link.meta.reading = snapshot.reading.clone();
            link.descendants = snapshot.tree.subagents;
            link.interventions = snapshot.interventions;
            link.unanswered = false;
            link.unreachable_since = None;
            link.parent
        };
        let mut persist = Persist::Later;
        for event in snapshot.buffered_events {
            match state.take_up_remote_event(&self.storage, subagent, event.seq, event.event, true)
            {
                Heard::Changed(Persist::Now) => persist = Persist::Now,
                Heard::Deleted => {
                    state.remote_moved(&self.storage, parent);
                    return Heard::Deleted;
                }
                Heard::Changed(Persist::Later) | Heard::Nothing => {}
            }
        }
        if let Some(link) = state.remote_subagents.links.get_mut(&subagent) {
            link.last_seq = link.last_seq.max(snapshot.seq);
            link.take_fresh_reading(asked, snapshot.reading);
        }
        if state.settle_rows_unheard(&self.storage, subagent) {
            persist = Persist::Now;
        }
        state.remote_moved(&self.storage, parent);
        if state.remote_subagents.links.contains_key(&subagent) {
            Heard::Changed(persist)
        } else {
            Heard::Nothing
        }
    }

    /// Takes up one event of the `brokered-events` stream of `subagent`,
    /// numbered `seq`: passed over where an event so numbered was taken up
    /// already. `None` where it is held no more.
    pub(crate) fn take_up_remote_event(
        &self,
        subagent: SessionId,
        seq: u64,
        event: BrokeredSubagentEvent,
    ) -> Heard {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(parent) = state
            .remote_subagents
            .links
            .get(&subagent)
            .map(|link| link.parent)
        else {
            return Heard::Nothing;
        };
        let heard = state.take_up_remote_event(&self.storage, subagent, seq, event, false);
        state.remote_moved(&self.storage, parent);
        heard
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
        link.unreachable_since = Some(SessionTimestamp::now());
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
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.open_remote_row(&self.storage, caller, subagent, turn_id, description)?;
        if let Some(parent) = state
            .remote_subagents
            .links
            .get(&subagent)
            .map(|link| link.parent)
        {
            state.remote_moved(&self.storage, parent);
        }
        Ok(())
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
        seconds: Option<u64>,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        let readings_asked = link.readings_asked;
        link.queued.insert(
            act,
            QueuedRemote {
                seconds,
                holder: caller,
                description,
                readings_asked,
            },
        );
        link.taken_up_by(caller);
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
    }

    /// Takes up that the Agent of `caller` delegated to `subagent` again,
    /// into the stretch working there.
    pub(crate) fn remote_delegated(&self, caller: SessionId, subagent: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        link.taken_up_by(caller);
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
    }

    /// Lets go of every remote brokered Subagent an interrupt of
    /// `session_id` stops — each spawned by it or by a Session beneath it
    /// whose work owes more, or whose Watches hold it — at once: its open
    /// rows settle as interrupted, what was queued behind it here is dropped,
    /// and nothing more it does reports or sets anyone Working or Monitoring.
    /// Answers each, for its Remote to be asked to stop it.
    pub(crate) fn interrupt_remote_beneath(&self, session_id: SessionId) -> Vec<RemoteTarget> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let subtree = state
            .subtree(session_id)
            .into_iter()
            .collect::<HashSet<_>>();
        let stopped = state
            .remote_subagents
            .links
            .values()
            .filter(|link| {
                subtree.contains(&link.parent) && (link.owes_more() || link.is_monitoring())
            })
            .map(RemoteLink::target)
            .collect::<Vec<_>>();
        for target in &stopped {
            let Some(link) = state.remote_subagents.links.get_mut(&target.session_id) else {
                continue;
            };
            let rows = std::mem::take(&mut link.meta.open_rows);
            link.queued.clear();
            link.meta.let_go = Some(BrokeredSubagentStatus::Stopped);
            for row in rows {
                state.settle_remote_row(
                    &self.storage,
                    row,
                    ActivityStatus::Interrupted,
                    Some(row.worked_ms()),
                );
            }
            state.remote_moved(&self.storage, target.parent);
        }
        stopped
    }

    /// Takes up that the Remote of `subagent` stopped it, or found nothing
    /// of it at work, as the Agent above it asked: whatever was queued
    /// behind its work there was dropped with it, and is owed no longer.
    pub(crate) fn remote_subagent_stopped(&self, subagent: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(link) = state.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if link.queued.is_empty() {
            return;
        }
        link.queued.clear();
        let parent = link.parent;
        state.remote_moved(&self.storage, parent);
    }

    /// Takes up that the Remote of `subagent` could not be asked to stop it
    /// as an interrupt asked: the stop is owed it once it answers, unless
    /// this Server restarts or its Pairing ends first.
    pub(crate) fn remote_stop_owed(&self, subagent: SessionId) -> Option<Persist> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        link.pending_stop = true;
        Some(Persist::Now)
    }

    /// Takes up that the stop owed the Remote of `subagent` reached it.
    pub(crate) fn remote_stop_delivered(&self, subagent: SessionId) -> Option<Persist> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let link = state.remote_subagents.links.get_mut(&subagent)?;
        if !link.pending_stop {
            return None;
        }
        link.pending_stop = false;
        Some(Persist::Now)
    }

    /// Whether the Remote of `subagent` is owed a stop.
    pub(crate) fn remote_stop_is_owed(&self, subagent: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .get(&subagent)
            .is_some_and(|link| link.pending_stop)
    }

    /// The remote brokered Subagents whose Remotes are owed a stop.
    pub(crate) fn remote_stops_owed(&self) -> Vec<RemoteTarget> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .remote_subagents
            .links
            .values()
            .filter(|link| link.pending_stop)
            .map(RemoteLink::target)
            .collect()
    }

    /// Ends each of `ended` for `ending`: see
    /// [`SessionStoreState::end_remote_links`]. Answers what was let go of.
    pub(crate) fn end_remote_subagents(
        &self,
        ended: &[SessionId],
        ending: RemoteEnding,
    ) -> Vec<SessionId> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .end_remote_links(&self.storage, ended, ending)
    }
}

impl SessionStoreState {
    /// What a brokered Subagent spawned or delegated to by the Agent of
    /// `spawner` inherits, as its Remote is told it: its posture, where it has
    /// one (ADR-0036), and how far the whole tree above may change things on a
    /// Forge whatever that posture says, or where there is none to say it
    /// (ADR-0112), `forge_writes` being this Server's own Setting.
    fn inherited_from(&self, spawner: SessionId, forge_writes: BrokerForgeWrites) -> Inherited {
        Inherited {
            posture: self
                .sessions
                .get(&spawner)
                .and_then(|record| record.snapshot.session.approval_posture.as_ref())
                .map(|posture| InheritedApprovalPosture {
                    value: posture.value.clone(),
                    pinned: posture.pinned,
                }),
            forge: self.forge_reach_beneath(spawner, forge_writes),
        }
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
    /// in the trees they head there — each spawn asked there not yet
    /// answered among them — passing over `except`.
    pub(super) fn remote_working_beneath(
        &self,
        top_level: SessionId,
        except: Option<SessionId>,
    ) -> u32 {
        if self.remote_subagents.links.is_empty() && self.remote_subagents.reserved.is_empty() {
            return 0;
        }
        let subtree = self.subtree(top_level).into_iter().collect::<HashSet<_>>();
        let reserved = self
            .remote_subagents
            .reserved
            .values()
            .filter(|spawner| subtree.contains(spawner))
            .count();
        self.remote_subagents
            .links
            .values()
            .filter(|link| subtree.contains(&link.parent) && Some(link.session_id) != except)
            .map(RemoteLink::working_count)
            .fold(
                u32::try_from(reserved).unwrap_or(u32::MAX),
                u32::saturating_add,
            )
    }

    /// Stands the row of a stretch of `link`'s work in the Transcript of
    /// `holder`, named `name` and describing `description`, naming its
    /// Remote and where it works there.
    fn stand_remote_row(
        &mut self,
        storage: &StorageSink,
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
        storage: &StorageSink,
        holder: SessionId,
        subagent: SessionId,
        turn_id: TurnId,
        description: String,
    ) -> anyhow::Result<()> {
        let Some(link) = self.remote_subagents.links.get(&subagent).cloned() else {
            return Ok(());
        };
        if link.meta.open_rows.iter().any(|row| row.turn_id == turn_id) {
            return Ok(());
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
            return Ok(());
        };
        link.meta.open_rows.push(OpenRow {
            turn_id,
            holder,
            activity_id,
            opened_at: now,
        });
        link.taken_up_by(holder);
        // A stretch beginning there sets it working, as its Remote will say.
        if link.meta.reading.status != BrokeredSubagentStatus::Working {
            link.meta.reading.status = BrokeredSubagentStatus::Working;
            link.meta.reading.working_since = Some(now);
            link.meta.reading.owes_more = true;
        }
        Ok(())
    }

    /// Settles `row` as `status` with `duration_ms`, where it still stands
    /// open in a Transcript held here.
    fn settle_remote_row(
        &mut self,
        storage: &StorageSink,
        row: OpenRow,
        status: ActivityStatus,
        duration_ms: Option<u64>,
    ) {
        let still_open = !self.is_deferred(row.holder)
            && self.sessions.get(&row.holder).is_some_and(|record| {
                record.snapshot.activities.iter().any(|activity| {
                    matches!(
                        activity,
                        Activity::Subagent { id, status: ActivityStatus::Active, .. }
                            if *id == row.activity_id
                    )
                })
            });
        if !still_open {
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

    /// Ends each of `ended` for `ending`: the stretches its rows hold open
    /// settle as failed with no duration, each reported to its delegating
    /// Agent as ended so — unless this Server let go of that work already —
    /// and nothing more of it is held, its entry leaving its parent's tree.
    /// Answers what was let go of.
    fn end_remote_links(
        &mut self,
        storage: &StorageSink,
        ended: &[SessionId],
        ending: RemoteEnding,
    ) -> Vec<SessionId> {
        let mut gone = Vec::new();
        for subagent in ended {
            let Some(link) = self.remote_subagents.links.remove(subagent) else {
                continue;
            };
            for row in &link.meta.open_rows {
                self.settle_remote_row(storage, *row, ActivityStatus::Failed, None);
            }
            if link.meta.let_go.is_none() {
                let mut told = HashSet::new();
                let holders = link.meta.open_rows.iter().map(|row| row.holder).chain(
                    (link.meta.open_rows.is_empty() && link.owes_more())
                        .then(|| link.meta.last_delegator.unwrap_or(link.parent)),
                );
                for holder in holders {
                    if !told.insert(holder) {
                        continue;
                    }
                    let report = SubagentReport::new(
                        link.session_id,
                        link.meta.name.clone(),
                        SubagentReportOutcome::Failed,
                        None,
                        None,
                        Some(ending.words()),
                    )
                    .on_remote(link.remote_name.clone());
                    self.hold_report(holder, report);
                }
            }
            self.remote_moved(storage, link.parent);
            gone.push(link.session_id);
        }
        self.remote_subagents.changed();
        gone
    }

    /// Takes up one event of `subagent`'s stream, numbered `seq` — told
    /// again in the snapshot a stream opened with where `replayed` — saying
    /// what that came to. A deletion ends nothing here: why its Remote deleted
    /// it is whoever follows it's to ask, however it was told.
    fn take_up_remote_event(
        &mut self,
        storage: &StorageSink,
        subagent: SessionId,
        seq: u64,
        event: BrokeredSubagentEvent,
        replayed: bool,
    ) -> Heard {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return Heard::Nothing;
        };
        if seq <= link.last_seq {
            return Heard::Nothing;
        }
        if let BrokeredSubagentEvent::TreeChanged { update } = &event
            && update.change == SubagentTreeChange::TreeDeleted
        {
            // Told again by the next stream, should this Server stop first.
            return Heard::Deleted;
        }
        link.last_seq = seq;
        self.change_remote_link(storage, subagent, event, replayed)
            .map_or(Heard::Nothing, Heard::Changed)
    }

    /// Changes what is held of `subagent` as `event` says, saying how soon
    /// that is to be recorded. `None` where it is held no more.
    fn change_remote_link(
        &mut self,
        storage: &StorageSink,
        subagent: SessionId,
        event: BrokeredSubagentEvent,
        replayed: bool,
    ) -> Option<Persist> {
        match event {
            BrokeredSubagentEvent::ReadingChanged { reading } => {
                self.remote_subagents.links.get_mut(&subagent)?.meta.reading = reading;
                Some(Persist::Later)
            }
            BrokeredSubagentEvent::TreeChanged { update } => {
                apply_tree_change(
                    self.remote_subagents.links.get_mut(&subagent)?,
                    update.change,
                );
                Some(Persist::Later)
            }
            BrokeredSubagentEvent::InterventionsChanged { interventions } => {
                self.remote_subagents
                    .links
                    .get_mut(&subagent)?
                    .interventions = interventions;
                Some(Persist::Later)
            }
            BrokeredSubagentEvent::DelegationStarted { act_id, turn_id } => {
                let queued = self
                    .remote_subagents
                    .links
                    .get_mut(&subagent)?
                    .queued
                    .remove(&act_id);
                if let Some(queued) = &queued {
                    self.set_interval(queued.holder, subagent, queued.seconds);
                }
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
                Some(Persist::Now)
            }
            BrokeredSubagentEvent::SubagentReport {
                turn_id,
                outcome,
                stretch,
                excerpt,
                error,
                left_running,
                dropped_queued_delegations,
            } => {
                self.take_up_remote_report(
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
                );
                Some(Persist::Now)
            }
            BrokeredSubagentEvent::SubagentWorkEnded { ending, .. } => {
                let link = self.remote_subagents.links.get(&subagent)?;
                if let Some(ending) = work_ending(ending)
                    && link.meta.let_go.is_none()
                {
                    let recipient = link.meta.last_delegator.unwrap_or(link.parent);
                    let report = SubagentWorkEnded {
                        subagent,
                        name: link.meta.name.clone(),
                        ending,
                        origin: Some(link.remote_name.clone()),
                    };
                    self.hold_report(recipient, report);
                }
                Some(Persist::Later)
            }
            BrokeredSubagentEvent::QuestionnaireOwed {
                activity_id,
                questionnaire_id,
                asking_session_id,
                ..
            } => {
                self.take_up_questionnaire(
                    subagent,
                    activity_id,
                    questionnaire_id,
                    asking_session_id,
                    replayed,
                );
                Some(Persist::Later)
            }
            BrokeredSubagentEvent::Unknown => Some(Persist::Later),
        }
    }

    /// Takes up a Questionnaire asked in `subagent`'s tree there, by the
    /// Activity `activity_id` it stands as in `asking`'s Transcript: the
    /// Sidekick heading the tree it stands in is told of it, once — and not
    /// at all where it was told again as a stream opened, and nothing waits
    /// of it any longer, having been answered before it was heard of.
    fn take_up_questionnaire(
        &mut self,
        subagent: SessionId,
        activity_id: ActivityId,
        questionnaire_id: Option<crate::protocol::QuestionnaireId>,
        asking: SessionId,
        replayed: bool,
    ) {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if link.meta.let_go.is_some() || !link.told_questionnaires.insert(activity_id) {
            return;
        }
        // A Remote that does not name the Questionnaire gives no answer
        // anything to name.
        let Some(questionnaire_id) = questionnaire_id else {
            return;
        };
        if replayed
            && !link.interventions.iter().any(|entry| {
                entry.session_id == asking
                    && entry.pending_questionnaires.contains(&questionnaire_id)
            })
        {
            return;
        }
        let (parent, remote_name) = (link.parent, link.remote_name.clone());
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
        self.hold_report(
            sidekick,
            SubagentQuestionnaire {
                subagent: child,
                name,
                asking,
                questionnaire_id,
                subagent_origin: (child == subagent).then(|| remote_name.clone()),
                origin: Some(remote_name),
            },
        );
    }

    /// Takes up a report of a stretch of `subagent`'s work settling: its row
    /// settles, and its delegating Agent is told — unless this Server let go
    /// of that work, which tells no one. A report telling of Delegations
    /// dropped before they began — its Remote drops every one queued at
    /// once — leaves nothing queued here.
    fn take_up_remote_report(
        &mut self,
        storage: &StorageSink,
        subagent: SessionId,
        report: RemoteReport,
    ) {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return;
        };
        if report.dropped_queued_delegations > 0 || report.stretch == RemoteStretch::Unbegun {
            link.queued.clear();
        }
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
        let let_go = link.meta.let_go.is_some();
        let recipient = row
            .map(|row| row.holder)
            .or(link.meta.last_delegator)
            .unwrap_or(link.parent);
        let name = link.meta.name.clone();
        let remote_name = link.remote_name.clone();
        let duration_ms = row.map(OpenRow::worked_ms);
        if let Some(row) = row {
            let status = match outcome {
                SubagentReportOutcome::Completed => ActivityStatus::Completed,
                SubagentReportOutcome::Failed => ActivityStatus::Failed,
                SubagentReportOutcome::Stopped => ActivityStatus::Interrupted,
            };
            self.settle_remote_row(storage, row, status, duration_ms);
        }
        if let_go {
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
    /// where its Remote stopped under it (ADR 0029). Answers whether any did.
    fn settle_rows_unheard(&mut self, storage: &StorageSink, subagent: SessionId) -> bool {
        let Some(link) = self.remote_subagents.links.get_mut(&subagent) else {
            return false;
        };
        if link.is_working() || link.meta.open_rows.is_empty() {
            return false;
        }
        let rows = std::mem::take(&mut link.meta.open_rows);
        let reading = link.meta.reading.clone();
        let (name, remote_name) = (link.meta.name.clone(), link.remote_name.clone());
        let (outcome, status) = match reading.status {
            BrokeredSubagentStatus::Completed => {
                (SubagentReportOutcome::Completed, ActivityStatus::Completed)
            }
            BrokeredSubagentStatus::Stopped => {
                (SubagentReportOutcome::Stopped, ActivityStatus::Interrupted)
            }
            _ => (SubagentReportOutcome::Failed, ActivityStatus::Failed),
        };
        let completed = outcome == SubagentReportOutcome::Completed;
        for row in rows {
            let duration_ms = reading.duration_ms.filter(|_| completed);
            self.settle_remote_row(storage, row, status, duration_ms);
            let report = SubagentReport::new(
                subagent,
                name.clone(),
                outcome,
                duration_ms,
                reading.message.as_deref().filter(|_| completed),
                reading.error.as_deref(),
            )
            .on_remote(remote_name.clone());
            self.hold_report(row.holder, report);
        }
        true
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
    fn remote_moved(&mut self, storage: &StorageSink, parent: SessionId) {
        if self.sessions.contains_key(&parent) && !self.is_deferred(parent) {
            self.reconcile_liveness(storage, parent);
            self.reconcile_interventions(storage, parent);
            self.announce_subagent_tree(parent);
        }
        self.remote_subagents.changed();
    }

    /// The working intervals of the remote brokered Subagents spawned by any
    /// of `subtree`, and the earliest moment any of them, or any Session
    /// beneath them there, began Monitoring — passing over each this Server
    /// let go of.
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
            .filter(|link| subtree.contains(&link.parent) && link.meta.let_go.is_none())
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

    /// How many of the remote brokered Subagents spawned by any of `subtree`,
    /// and of the Sessions beneath them there, work or are Monitoring, passing
    /// over each this Server let go of.
    pub(super) fn running_remote_subagents(&self, subtree: &[SessionId]) -> usize {
        self.remote_subagents
            .links
            .values()
            .filter(|link| subtree.contains(&link.parent) && link.meta.let_go.is_none())
            .map(|link| {
                usize::from(link.is_working() || link.meta.reading.monitoring_since.is_some())
                    + link
                        .descendants
                        .iter()
                        .filter(|entry| entry.is_working() || entry.is_monitoring())
                        .count()
            })
            .sum()
    }

    /// What waits on the user in the trees the remote brokered Subagents
    /// beneath `current` head on their Remotes — each Remote answering now,
    /// and each Subagent still this Server's to answer for — as `current`
    /// reads it: each by the Session asking, and the Subagent directly
    /// beneath `current` it stands in or beneath.
    pub(super) fn remote_interventions(
        &self,
        current: SessionId,
        subtree: &[SessionId],
    ) -> Vec<SubagentInterventions> {
        let mut reading = Vec::new();
        for link in self.remote_subagents.links.values() {
            if link.unanswered || link.meta.let_go.is_some() || !subtree.contains(&link.parent) {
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
fn work_ending(ending: RemoteWorkEnding) -> Option<WorkEnding> {
    Some(match ending {
        RemoteWorkEnding::WatchesWokeNoOne => WorkEnding::WatchesWokeNoOne,
        RemoteWorkEnding::WatchesSettledWithinAnotherTurn => {
            WorkEnding::WatchesSettledWithinAnotherTurn
        }
        RemoteWorkEnding::SubagentsWakeNoOne => WorkEnding::SubagentsWakeNoOne,
        RemoteWorkEnding::SubagentsReportedWithinAnotherTurn => {
            WorkEnding::SubagentsReportedWithinAnotherTurn
        }
        RemoteWorkEnding::MoveWakesNoOne => WorkEnding::MoveWakesNoOne,
        RemoteWorkEnding::MoveTakenWithinAnotherTurn => WorkEnding::MoveTakenWithinAnotherTurn,
        RemoteWorkEnding::Unknown => return None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CreateSessionRequest, ExecutionDirectory, InitialPrompt, PromptId};
    use crate::sessions::StoreOutcome;
    use crate::storage::{StorageRepository, StorageWriter};

    /// What is recorded of a remote brokered Subagent of `parent` whose
    /// Remote last said it stands as `status`, `open` rows standing for its
    /// stretches.
    fn recorded(
        parent: SessionId,
        status: BrokeredSubagentStatus,
        owes_more: bool,
        open: usize,
    ) -> RemoteSubagentRow {
        let meta = RemoteMeta {
            name: "Researcher".to_owned(),
            provider: None,
            reading: RemoteReading {
                progress: None,
                status,
                duration_ms: None,
                message: None,
                error: None,
                still_running: BrokeredStillRunning::default(),
                owes_more,
                model: None,
                title: "Map the seams".to_owned(),
                worked_ms: None,
                working_since: None,
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                queued_delegations: 0,
                workspace_path: PathBuf::from("studio"),
                workspace_icon: None,
            },
            open_rows: (0..open)
                .map(|_| OpenRow {
                    turn_id: TurnId::new(),
                    holder: parent,
                    activity_id: ActivityId::new(),
                    opened_at: SessionTimestamp(1),
                })
                .collect(),
            last_delegator: Some(parent),
            told: None,
            let_go: None,
        };
        RemoteSubagentRow {
            session_id: SessionId::new(),
            parent_session_id: parent,
            remote_name: "studio".to_owned(),
            fingerprint: "SHA256:studio".to_owned(),
            spawn_order: 0,
            cached_meta_json: serde_json::to_string(&meta).unwrap(),
            last_seq: 7,
            pending_delete: false,
            pending_stop: true,
            created_at: SessionTimestamp(1),
        }
    }

    /// A store holding one top-level Session: the store's writer, the
    /// store, the Session, and the directories they hold.
    async fn one_session() -> (
        StorageWriter,
        SessionStore,
        SessionId,
        [tempfile::TempDir; 2],
    ) {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (writer, storage) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let StoreOutcome::Created(created) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Plan the work".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("a fresh Prompt creates a Session");
        };
        (writer, store, created.session.id, [data_dir, workspace])
    }

    #[tokio::test]
    async fn a_remote_spawn_holds_its_slot_under_the_cap_from_the_moment_it_is_counted() {
        let (_writer, store, caller, _directories) = one_session().await;
        let cap = BrokerSettings::default().max_concurrent_subagents;
        let spawns = (0..cap).map(|_| SessionId::new()).collect::<Vec<_>>();
        for spawn in &spawns {
            store
                .remote_spawn_terms(caller, *spawn)
                .expect("a spawn under the cap is asked");
        }

        let refused = store.remote_spawn_terms(caller, SessionId::new());
        assert!(
            matches!(
                refused,
                Err(BrokeredSpawnError::Capped(BrokeredSpawnCap::Concurrency { working, .. }))
                    if working == cap
            ),
            "a spawn beside as many still unanswered as the cap allows is refused: {refused:?}"
        );

        store.release_remote_spawn(spawns[0]);
        store
            .remote_spawn_terms(caller, SessionId::new())
            .expect("a spawn let go of frees its slot");
    }

    /// `row` as recorded once this Server let go of its work as `status`
    /// says, owing its Remote a stop where `stop_owed`.
    fn let_go_of(
        mut row: RemoteSubagentRow,
        status: BrokeredSubagentStatus,
        stop_owed: bool,
    ) -> RemoteSubagentRow {
        let mut meta = serde_json::from_str::<RemoteMeta>(&row.cached_meta_json).unwrap();
        meta.open_rows.clear();
        meta.let_go = Some(status);
        row.cached_meta_json = serde_json::to_string(&meta).unwrap();
        row.pending_stop = stop_owed;
        row
    }

    #[tokio::test]
    async fn only_a_reading_asked_for_after_a_delegation_queued_says_its_remote_dropped_it() {
        let (_writer, store, parent, _directories) = one_session().await;
        let row = recorded(parent, BrokeredSubagentStatus::Completed, false, 0);
        let subagent = row.session_id;
        let idle = serde_json::from_str::<RemoteMeta>(&row.cached_meta_json)
            .unwrap()
            .reading;
        store.take_up_remote_subagents(vec![row]);
        let opening = |seq: u64| BrokeredSubagentSnapshotEvent {
            seq,
            reading: idle.clone(),
            tree: serde_json::from_value(serde_json::json!({
                "revision": 1,
                "top_level": {
                    "session_id": subagent,
                    "title": "Map the seams",
                    "workspace_path": "studio",
                },
                "subagents": [],
            }))
            .unwrap(),
            interventions: Vec::new(),
            buffered_events: Vec::new(),
        };
        let queued_still = |store: &SessionStore| {
            store
                .remote_subagent_reading(subagent)
                .is_some_and(|reading| reading.owes_more)
        };

        // A stream is asked for, and a Delegation is queued there and
        // answered so before that stream opens or a reading told before the
        // Delegation arrives.
        let asked_before = store.remote_reading_asked(subagent);
        store.queue_remote_delegation(parent, subagent, ActId::new(), "Next".to_owned(), None);
        store.take_up_remote_event(
            subagent,
            8,
            BrokeredSubagentEvent::ReadingChanged {
                reading: idle.clone(),
            },
        );
        assert!(
            queued_still(&store),
            "a reading told along a stream drops nothing queued"
        );
        assert!(
            store.remote_queue_in_doubt(subagent),
            "but leaves it in doubt, for a fresh reading to settle"
        );
        store.take_up_remote_snapshot(subagent, asked_before, opening(9));
        assert!(
            queued_still(&store),
            "nor does the opening of a stream asked for before it was queued"
        );

        let asked_after = store.remote_reading_asked(subagent);
        store.take_up_remote_reading(subagent, asked_after, idle.clone());
        assert!(
            !queued_still(&store),
            "a reading asked for after it was queued, saying nothing is queued or working \
             there, says its Remote dropped it"
        );
        assert!(!store.remote_queue_in_doubt(subagent));

        store.queue_remote_delegation(parent, subagent, ActId::new(), "Then".to_owned(), None);
        let asked_after = store.remote_reading_asked(subagent);
        store.take_up_remote_snapshot(subagent, asked_after, opening(10));
        assert!(
            !queued_still(&store),
            "as does the opening of a stream asked for after it was queued"
        );
    }

    /// However a deletion there is heard of — told along a stream, or told
    /// again in the snapshot one opens with — nothing is ended by it here, nor
    /// any reason given: whoever hears of it asks why, and says.
    #[tokio::test]
    async fn a_deletion_ends_nothing_here_until_whoever_heard_of_it_says_why() {
        let (_writer, store, parent, _directories) = one_session().await;
        let deleted = || BrokeredSubagentEvent::TreeChanged {
            update: crate::protocol::SubagentTreeUpdate {
                revision: crate::protocol::SubagentTreeRevision(7),
                change: SubagentTreeChange::TreeDeleted,
            },
        };
        for replayed in [false, true] {
            let row = recorded(parent, BrokeredSubagentStatus::Working, true, 0);
            let subagent = row.session_id;
            let reading = serde_json::from_str::<RemoteMeta>(&row.cached_meta_json)
                .unwrap()
                .reading;
            store.take_up_remote_subagents(vec![row]);
            let hear = || {
                if !replayed {
                    return store.take_up_remote_event(subagent, 8, deleted());
                }
                let asked = store.remote_reading_asked(subagent);
                let opening = BrokeredSubagentSnapshotEvent {
                    seq: 9,
                    reading: reading.clone(),
                    tree: serde_json::from_value(serde_json::json!({
                        "revision": 7,
                        "top_level": {
                            "session_id": subagent,
                            "title": "Map the seams",
                            "workspace_path": "studio",
                        },
                        "subagents": [],
                    }))
                    .unwrap(),
                    interventions: Vec::new(),
                    buffered_events: vec![crate::protocol::SequencedBrokeredEvent {
                        seq: 8,
                        event: deleted(),
                    }],
                };
                store.take_up_remote_snapshot(subagent, asked, opening)
            };
            assert_eq!(hear(), Heard::Deleted, "replayed: {replayed}");
            assert!(
                store.remote_target(subagent).is_some(),
                "it is held until it is known why, replayed: {replayed}"
            );
            assert_eq!(hear(), Heard::Deleted, "and is heard of until then");
            for ending in [RemoteEnding::PairingEnded, RemoteEnding::Gone] {
                let ended = store.end_remote_subagents(&[subagent], ending);
                let first = ending == RemoteEnding::PairingEnded;
                assert_eq!(
                    ended.len(),
                    usize::from(first),
                    "it ends once, for one reason"
                );
            }
            assert_eq!(hear(), Heard::Nothing);
        }
    }

    #[tokio::test]
    async fn the_stop_a_restart_owes_is_owed_past_the_next_restart_and_an_interrupts_is_not() {
        let (_writer, store, parent, _directories) = one_session().await;
        let working = || recorded(parent, BrokeredSubagentStatus::Working, true, 0);
        let restart_owed = let_go_of(working(), BrokeredSubagentStatus::Failed, true);
        let restart_answered = let_go_of(working(), BrokeredSubagentStatus::Failed, false);
        let interrupt_owed = let_go_of(working(), BrokeredSubagentStatus::Stopped, true);

        let taken = store.take_up_remote_subagents(vec![
            restart_owed.clone(),
            restart_answered.clone(),
            interrupt_owed.clone(),
        ]);

        assert_eq!(
            store
                .remote_stops_owed()
                .iter()
                .map(|target| target.session_id)
                .collect::<Vec<_>>(),
            [restart_owed.session_id],
            "only the stop an earlier restart owed and its Remote never answered is owed still"
        );
        assert_eq!(
            taken.to_follow,
            [restart_owed.session_id],
            "and its Subagent is followed, to tell its Remote the stop once it answers"
        );
        assert_eq!(
            taken.rerecorded,
            [interrupt_owed.session_id],
            "the stop an interrupt owed is recorded owed no longer"
        );
    }

    #[tokio::test]
    async fn taking_up_recorded_remote_subagents_reaps_the_parentless_and_lets_go_of_failed_work() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (_writer, storage) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let StoreOutcome::Created(parent) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Plan the work".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("a fresh Prompt creates a Session");
        };
        let parent = parent.session.id;
        let parentless = recorded(
            SessionId::new(),
            BrokeredSubagentStatus::Completed,
            false,
            0,
        );
        let working = recorded(parent, BrokeredSubagentStatus::Working, true, 1);
        let watching = recorded(parent, BrokeredSubagentStatus::Completed, true, 0);
        let settled = recorded(parent, BrokeredSubagentStatus::Completed, false, 0);

        let taken = store.take_up_remote_subagents(vec![
            parentless.clone(),
            working.clone(),
            watching.clone(),
            settled.clone(),
        ]);

        assert_eq!(
            taken
                .orphans
                .iter()
                .map(|row| (row.session_id, row.pending_delete))
                .collect::<Vec<_>>(),
            [(parentless.session_id, true)],
            "a Subagent whose parent is gone is owed a deletion"
        );
        assert_eq!(
            store
                .remote_stops_owed()
                .iter()
                .map(|target| target.session_id)
                .collect::<Vec<_>>(),
            [working.session_id],
            "the Remote of work the restart failed is owed a stop; \
             no stop an interrupt owed is owed past a restart"
        );
        assert_eq!(
            taken.to_follow,
            [working.session_id, watching.session_id],
            "a Subagent owed a stop is followed, to be told it, as is a settled one \
             that owes more; one settled owing nothing is not"
        );
        let reading = store.remote_subagent_reading(working.session_id).unwrap();
        assert!(
            !reading.owes_more,
            "work the restart failed owes nothing more"
        );
        assert!(taken.rerecorded.contains(&working.session_id));
        assert!(taken.rerecorded.contains(&parentless.session_id));
    }
}
