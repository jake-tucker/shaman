//! Authoritative in-memory Session ownership for one shared server instance.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::anyhow;
use tokio::sync::{broadcast, mpsc, watch};

use crate::protocol::{
    ActivityId, AgentSelection, AgentSelectionOperationId, ExecutionDirectory, PromptId,
    PromptOrder, ProviderId, Session, SessionCatalogChange, SessionCatalogSnapshot,
    SessionCatalogUpdate, SessionId, SessionListItem, SessionSnapshot, SessionSummary,
    SessionTimestamp, SessionUpdate, SettingsSnapshot, TurnId, ViewSessionOperationId, Workspace,
    WorkspaceId,
};
use crate::provider::{ProviderResumeState, ProviderWatchId, Report};
use crate::storage::{
    DeferredSessions, RestoredSessions, StorageSink, StoredResumeState, StoredSubagentIdentity,
    StoredWorkspace, UnreadableStoredSession,
};

mod actor_owner;
mod brokered;
mod brokered_events;
mod inactivity;
pub(crate) use brokered_events::BrokeredEventsFeed;
pub(crate) use forge_stand::{ForgeStand, MovedRemotes, PinnedRemote, spelled_repository};
pub(crate) use inactivity::SupervisionReading;
mod catalog;
mod checkouts;
pub(crate) use checkouts::CheckoutActivity;
mod compaction_fill;
mod compactions;
mod cost_coverage;
pub(crate) use compactions::CompactSessionError;
mod eviction;
pub(crate) use eviction::{
    ProviderActors, Released, SESSION_EVICTION_INTERVAL, SESSION_IDLE_EVICTION,
};
pub(crate) use hydration::{InUse, OwnerInUse};
#[cfg(test)]
mod eviction_tests;
mod file_diffs;
mod followed_work;
mod forge_stand;
mod hydration;
mod issue_links;
pub(crate) use issue_links::IssueLinkError;
mod links;
pub(crate) use links::{HoldsNoLinks, MOST_LINKS};
mod message_pictures;
mod outline;
mod output;
mod peer_owned;
pub(crate) use peer_owned::{
    ActClaim, ActReservation, MAX_PEER_DELEGATORS_PER_SUBAGENT, PeerAct, PeerAnswer,
    PeerDelegatorRefusal, PeerSpawn, PeerSpawnRefusal,
};
mod owed_output;
mod posture;
pub(crate) use posture::{
    PastCeiling, PeerBeginning, PeerCeilings, PeerSelection, ProviderKinds, SidekickLimit,
    UsersAlone, runs_unrestricted,
};
pub(crate) use pull_request_links::PullRequestLinkError;
pub(crate) use pull_request_watches::{
    AgentClosing, ServerWatchNotice, WatchFinding, WatchOutcome, WatchRefused, WatchedTarget,
};
#[cfg(test)]
mod posture_ceiling_tests;
#[cfg(test)]
mod posture_tests;
mod projection;
mod prompt_cache;
mod pull_request_links;
mod pull_request_watches;
mod server_watches;
pub(crate) use prompt_cache::{
    CacheDeclarations, CacheOutput, CacheRefresh, LapseRateRequest, LapseRateSource, RatesAnswer,
    RatesFor, ReportedLapse,
};
pub(crate) use server_watches::{WorkflowAnswer, WorkflowWatch};
mod prompts;
mod queued_delegations;
mod remote_reports;
pub(crate) use remote_reports::{Pairing, RemoteContribution, RemoteOwing, RemoteRaise};
mod remote_sessions;
mod remote_subagents;
#[cfg(test)]
pub(crate) use remote_subagents::Inherited;
pub(crate) use remote_subagents::{
    Heard, Persist, RemoteDeletions, RemoteEnding, RemoteSpawned, RemoteSubagentReading,
    RemoteTarget,
};
mod reports;
pub(crate) use reports::ReportContinuation;
mod restoration;
#[cfg(test)]
pub(crate) mod restoration_tests;
mod saves;
mod scheduled_compaction;
pub(crate) use prompt_cache::millis;
#[cfg(test)]
pub(crate) use scheduled_compaction::ScheduledCompactionSkip;
pub(crate) use scheduled_compaction::{
    IdleStretch, ScheduledCompactionRule, ScheduledCompactionRuleSource,
};
mod preview_progress;
mod selection;
mod session_moves;
pub(crate) use session_moves::{
    MoveAftermath, MoveSessionError, PendingMoveSettled, WaitingPromptBound,
};
mod settled;
mod settlement;
mod sidekick_reports;
mod sidekicks;
pub(crate) use sidekick_reports::{settled_report, settled_report_past_budget};
mod subagent_reports;
mod subagent_tree;
mod subagent_waits;
mod subagents;
mod title;
mod usage_metrics;
pub(crate) use usage_metrics::{InsightsRefusal, UsageMetricsRefusal};
#[cfg(test)]
mod insights_tests;
#[cfg(test)]
mod usage_metrics_tests;
mod viewed;
mod waiting_steers;
#[cfg(test)]
mod waiting_steers_tests;
mod watches;
mod workspace_description;
mod workspace_icon;
mod workspaces;
pub(crate) use workspaces::{Rerooting, Sighting};

pub(crate) use brokered::{
    BrokeredLocation, BrokeredReadError, BrokeredResumeError, BrokeredSpawn, BrokeredSpawnCap,
    BrokeredSpawnError, BrokeredSubagentReading, DelegatingAgent, SpawnedBrokeredSubagent,
};
pub(crate) use output::{
    command_output_changes, message_content_changes, reasoning_content_changes,
    tool_call_output_changes,
};
pub(crate) use posture::{ApprovalPostureMutationError, ApprovalPostureUpdate};
pub(crate) use prompts::{
    AdmitPromptError, CreateSessionError, DeliveredTurn, DeliveredTurnStatus, PromotionCandidate,
    PromptAdmissionDisposition, PromptMutationError, SteerSupport, earliest_pending_prompt,
    effective_delivery,
};
pub(crate) use queued_delegations::{DelegationSupervision, QueuedResume};
pub(crate) use selection::AgentSelectionMutationError;
pub(crate) use settled::SettleSessionError;
pub(crate) use settlement::{
    InterruptSessionError, InterruptTarget, OpenInterventions, ProviderTurnOutcome,
    TrailingCommandOutput,
};
pub(crate) use subagent_reports::StillRunning;
pub(crate) use subagents::{DeliveredDelegation, StoredSubagent, opening_subagent_row};
pub(crate) use title::{
    Derivation, ProposalRefusal, SetIconError, SetTitleError, TitleDerivationGuard, requests_so_far,
};
pub(crate) use viewed::ViewSessionError;
pub(crate) use workspace_description::SetWorkspaceDescriptionError;
pub(crate) use workspace_icon::SetWorkspaceIconError;

use catalog::SessionCatalogPublisher;
use prompts::PromptOwner;

const SESSION_UPDATE_CAPACITY: usize = 256;

/// How many answered per-process idempotency operations (`view` and
/// `agent_selection`) are kept store-wide, oldest evicted first (ADR-0022).
const KEPT_ANSWERED_OPERATIONS: usize = 4_096;

/// Target minimum capacity kept when shrinking non-empty collections,
/// preventing small active tables from churning allocations while letting
/// large sparse or tombstoned tables release excess buckets.
const SPARSE_RECLAIM_MIN_CAPACITY: usize = 32;

fn sparse_floor(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        len.saturating_mul(4).max(SPARSE_RECLAIM_MIN_CAPACITY)
    }
}

/// Reclaims excess heap capacity from an empty, sparse, or heavily tombstoned
/// `HashMap`. Delegates to [`HashMap::shrink_to`] so hashbrown compares
/// against its true allocated bucket count rather than tombstone-deflated
/// `capacity()`, dropping empty tables back to zero allocation and keeping a
/// floor of `max(SPARSE_RECLAIM_MIN_CAPACITY, len * 4)` for non-empty ones.
fn shrink_sparse_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    map.shrink_to(sparse_floor(map.len()));
}

/// Reclaims excess heap capacity from an empty, sparse, or heavily tombstoned
/// `HashSet` using the same policy as [`shrink_sparse_map`].
fn shrink_sparse_set<T: Eq + std::hash::Hash>(set: &mut HashSet<T>) {
    set.shrink_to(sparse_floor(set.len()));
}

/// Reclaims excess heap capacity from an empty or sparse `VecDeque` using the
/// same floor as [`shrink_sparse_map`].
fn shrink_sparse_deque<T>(deque: &mut VecDeque<T>) {
    deque.shrink_to(sparse_floor(deque.len()));
}

/// Bounded FIFO map of recent answered operations, preventing unbounded
/// growth over server uptime and keeping idle session records free of
/// per-record operation maps.
struct AnsweredOperations<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
    limit: usize,
}

impl<K, V> Default for AnsweredOperations<K, V> {
    fn default() -> Self {
        Self::with_limit(KEPT_ANSWERED_OPERATIONS)
    }
}

impl<K, V> AnsweredOperations<K, V> {
    fn with_limit(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            limit,
        }
    }
}

impl<K: Eq + std::hash::Hash + Copy, V> AnsweredOperations<K, V> {
    fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.limit == 0 {
            return;
        }
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = value;
            return;
        }
        while self.entries.len() >= self.limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, value);
        self.order.push_back(key);
    }

    fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|key, _| keep(key));
        if self.entries.len() != before {
            self.order.retain(|key| self.entries.contains_key(key));
        }
    }

    fn shrink_sparse(&mut self) {
        shrink_sparse_map(&mut self.entries);
        shrink_sparse_deque(&mut self.order);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn reserve_for_test(&mut self, additional: usize) {
        self.entries.reserve(additional);
        self.order.reserve(additional);
    }

    #[cfg(test)]
    fn capacity_for_test(&self) -> (usize, usize) {
        (self.entries.capacity(), self.order.capacity())
    }
}

/// The Server's Sessions, their histories and everything derived from them,
/// behind one lock.
///
/// What runs under that lock. Besides the store's own work, it calls these
/// seams with the lock held, each of which must not block, do synchronous
/// I/O, or call into the store, and answers from what it holds in memory:
///
/// - the prices a Lapse Penalty is forecast at, as
///   [`prompt_cache::LapseRateSource::prices_now`] finds them to hand, which
///   polls [`crate::provider::ProviderRuntime::prompt_rates`] once;
/// - how a Selection a Provider reports is named
///   ([`selection::SelectionNames`]);
/// - what each Provider declares of its Prompt Cache
///   ([`prompt_cache::CacheDeclarations`]);
/// - the rule a scheduled Compaction is judged by
///   ([`scheduled_compaction::ScheduledCompactionRuleSource`]), which reads the
///   Settings and the runtimes' declarations;
/// - how far each Peer's work may run on its own ([`PeerCeilings`]).
///
/// Lock order: never call into the store with the Server Settings borrowed.
/// The store reads the Settings under its own lock — a hydrated history's
/// posture, the rule a scheduled Compaction is judged by — so a caller
/// holding a borrow while it waits for the lock, with a Settings write
/// queued between the two, deadlocks the Server. Clone what is needed out of
/// the Settings first. The store itself never holds a Settings borrow across
/// a commit, since a commit may read the Settings again, and two reads with
/// a write waiting between them deadlock as surely.
#[derive(Clone)]
pub(crate) struct SessionStore {
    state: Arc<Mutex<SessionStoreState>>,
    storage: StorageSink,
    hydration: Arc<tokio::sync::Mutex<()>>,
    /// The Server Settings a history catches up with when it is hydrated: a
    /// stored unpinned Approval Posture was shaped by the Settings of the
    /// process that wrote it, and this process may have opened with others.
    settings: watch::Receiver<SettingsSnapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StoreOutcome<T> {
    Created(T),
    Existing(T),
}

/// A Worktree whose branch may have moved.
#[derive(Debug)]
pub(crate) enum CheckoutMove {
    /// Its reading moved, to this.
    Read(crate::protocol::CheckoutSummary),
    /// A Turn settled in it, which may have moved its branch, or pushed it,
    /// without its reading saying so.
    TurnSettled(crate::protocol::CheckoutAssociation),
}

struct SessionStoreState {
    supervision: inactivity::Supervision,
    sessions: HashMap<SessionId, Box<SessionRecord>>,
    unreadable_sessions: HashMap<SessionId, UnreadableStoredSession>,
    prompts: HashMap<PromptId, PromptOwner>,
    last_timestamp: Option<SessionTimestamp>,
    catalog: SessionCatalogPublisher,
    /// Every Subagent tree a client is subscribed to, and what each was last
    /// heard to say.
    subagent_trees: subagent_tree::SubagentTreePublisher,
    /// What each Remote kept in view last said of the Sessions owed
    /// there.
    remote_readings: remote_sessions::RemoteReadings,
    /// What Sidekicks are owed Reports of at each Remote.
    remote_reports: remote_reports::RemoteReports,
    /// Server-owned unpublished visual preview store, notified synchronously
    /// when a Turn settles or a Session is deleted so unpublished previews are
    /// discarded immediately.
    visual_previews: Option<crate::visual_preview::VisualPreviewService>,
    /// Where a Sidekick's Session is known to be, once the server has said:
    /// none until then, so nothing is a Sidekick's.
    sidekick_workspace: Option<crate::sidekick::SidekickWorkspace>,
    /// The rows recording the Subagents each Session not yet read spawned,
    /// read alone for a tree that draws it, so the tree is drawn without
    /// reading that Session's history (ADR 0022). Dropped once the history is
    /// read, which holds the same rows.
    stored_subagent_rows: HashMap<SessionId, Vec<crate::protocol::Activity>>,
    /// The current reading of every Worktree observation presently watches,
    /// deduplicated by checkout id. It holds Worktrees no Session works in
    /// alongside the ones Sessions reference, and is empty whenever no catalog
    /// subscriber is expressing interest, so a reading is only ever one taken
    /// during that interest.
    observed_checkouts: HashMap<crate::protocol::CheckoutId, crate::protocol::CheckoutSummary>,
    /// Generation of the latest reading taken under source control's mutation
    /// guard for each Worktree. Observation reads without that guard, so a
    /// reading it began before the latest of them is dropped rather than
    /// written over what the guarded one recorded.
    guarded_checkout_recordings:
        HashMap<crate::protocol::CheckoutId, checkouts::GuardedCheckoutRecording>,
    /// Monotonic counter issuing generations for `guarded_checkout_recordings`,
    /// so pruning a stale entry can never let a later guarded mutation reuse an
    /// older generation number.
    next_guarded_checkout_recording: u64,
    deferred: Option<DeferredSessions>,
    /// How many acts upon each Session are under way, which keep its tree in
    /// memory (see [`hydration::InUse`]).
    in_use: HashMap<SessionId, usize>,
    /// The Sessions whose undelivered Prompt a stored Worktree preparation can
    /// still deliver, so restoring their history leaves that Prompt standing
    /// where it withdraws every other one nothing is left to deliver.
    resumable_preparations: HashSet<SessionId>,
    /// Orders live Approval Posture application without exposing bookkeeping
    /// in the public snapshot. Provider actors do not survive restoration, so
    /// restored Sessions begin a fresh local generation sequence.
    posture_generations: HashMap<SessionId, u64>,
    /// The posture each Session owning a Provider actor last had a Turn
    /// begun under, or its Provider last said it took: what work of it still
    /// going runs under, whatever the Session is to hold from its next Turn.
    /// Held in memory alone, as actors are.
    running_postures: HashMap<SessionId, crate::protocol::ApprovalPosture>,
    /// How far each Peer's work may run on its own here, which every Peer's
    /// act and every remote brokered Subagent is held to (ADR-0107). Asked
    /// afresh each time, as a Peer's Grant is edited while the Server runs.
    peer_ceilings: Option<Arc<dyn PeerCeilings>>,
    /// Whom each Session deleted by this process had heard.
    heard_by_deleted: posture::HeardByDeleted,
    /// What kind each Provider the Server hosts now declares itself, which
    /// says what posture its Settings give it (see
    /// [`SessionStoreState::setting_posture`]). Asked afresh each time, so
    /// a Provider attached or edited while the Server runs is read as the
    /// kind it is now. A store given none reads the kind from the ID.
    provider_kinds: Option<Arc<dyn posture::ProviderKinds>>,
    /// How many times each Session has been renamed since this process began,
    /// so a derivation answering after a rename stands down even where the
    /// user wrote the very Title it was derived from. Held in memory alone: a
    /// derivation never outlives the process that began it.
    title_renames: HashMap<SessionId, u64>,
    /// The Workspace Registry: an entry for every Workspace this server has
    /// known, seeded from the durable `workspaces` table at startup, made
    /// wherever a Workspace is first seen (see
    /// [`SessionStore::enter_workspace`]), and kept current by
    /// [`SessionStore::commit_workspace_icon`],
    /// [`SessionStore::commit_workspace_description`], and their user-facing
    /// counterparts. It is what the Server's Workspace listing reads (see
    /// [`SessionStore::listed_workspaces`]), and what every `Workspace` copy
    /// this store hands out is authoritatively read against for its Icon and
    /// Description (see [`dress_workspace`]), whether resolved fresh at
    /// Session creation, regrouped by discovery, or restored from a Session's
    /// own stored metadata.
    workspaces: HashMap<WorkspaceId, StoredWorkspace>,
    /// When each Registry entry was last seen, by the count of sightings
    /// [`SessionStore::enter_workspace`] keeps, so a reading of the disk
    /// begun before one is never taken over it (see
    /// [`SessionStore::forget_gone`]).
    sightings: workspaces::Sightings,
    /// Why each entry cannot be opened, as the reading of its directory that
    /// answered last found it (see [`SessionStore::remember_standing`]),
    /// kept from one reading to the next and dropped with the entry. An
    /// entry not yet read, or last found readable, is not here.
    standings: HashMap<WorkspaceId, crate::protocol::WorkspaceUnavailability>,
    /// The repository most recently read for each registry entry during this
    /// run (from root discovery, cloning, workspace description, or a session),
    /// kept in memory and dropped with the entry so listings carry repository
    /// metadata without starting checkout observation on unworked repositories.
    repositories: HashMap<WorkspaceId, crate::protocol::Repository>,
    /// Counts each change of what the Workspace listing reads of this
    /// store (see [`SessionStore::registry_changes`]).
    registry_changes: crate::change_count::ChangeCount,
    /// The Workspaces the listing stood first, by which held work most
    /// recently, as a change of the Session catalog last found them (see
    /// [`SessionStoreState::worked_order`]), so a change that moves them
    /// counts as a move of the listing and one that leaves them does not.
    worked_order: Vec<WorkspaceId>,
    /// The Sessions whose Provider actor says the Provider is about to wake
    /// their Agent with a result a Move stopping its process would lose.
    continuations_awaited: std::collections::HashSet<SessionId>,
    /// What a Move a Session's own Agent asked for still owes that Agent, by
    /// the Session; see [`session_moves::AgentMove`]. Never stored: a Server
    /// starting settles the Moves a stop left pending and wakes no one.
    agent_moves: HashMap<SessionId, session_moves::AgentMove>,
    /// Where the store says a Report is waiting for a Session, once
    /// Provider orchestration has asked to hear of it: the Session the Report
    /// is for, whose Agent the orchestrator then delivers it to (see
    /// [`SessionStore::announce_held_reports_to`]).
    report_notices: Option<mpsc::UnboundedSender<SessionId>>,
    /// Where the store tells of every Worktree whose branch may have moved,
    /// once a listener asked to hear of it: what keeps a branch's pull
    /// request read again as its ref moves (see
    /// [`SessionStore::hear_checkout_moves`]).
    checkout_moves: Option<mpsc::UnboundedSender<CheckoutMove>>,
    /// Told of what the polling of pull requests is to act on at once, where
    /// the Server polls them (see [`SessionStore::hear_server_watches`]).
    server_watch_notices: Option<mpsc::UnboundedSender<ServerWatchNotice>>,
    /// Where the store finds the prices a Lapse Penalty is forecast at, once
    /// Provider orchestration has said it answers them (see
    /// [`SessionStore::forecast_lapse_penalties_through`]).
    lapse_rate_source: Option<Arc<dyn prompt_cache::LapseRateSource>>,
    /// The Cache Lifetime each Provider declares, where the Server hosting
    /// the store said.
    cache_declarations: Option<prompt_cache::DeclaredCaches>,
    /// How a Selection a Provider says a Turn ran under is rewritten into the
    /// form the user's own choice of it takes, where the Server hosting the
    /// store said (see [`SessionStore::name_effective_selections_by`]).
    effective_selection_names: Option<selection::SelectionNames>,
    /// Each Session's idle stretch armed for a scheduled Compaction, and
    /// whether it has been judged. Held in memory alone (ADR 0102).
    scheduled_compactions: scheduled_compaction::ArmedStretches,
    /// Where the rule a scheduled Compaction is judged by is found, once
    /// Provider orchestration has said (see
    /// [`SessionStore::judge_scheduled_compactions_by`]).
    scheduled_compaction_rules:
        Option<Arc<dyn scheduled_compaction::ScheduledCompactionRuleSource>>,
    /// The Sessions whose running actor last said it owes them work of its
    /// own that would begin a Turn, which skips a scheduled Compaction
    /// falling due then. Held in memory alone, as actors are.
    actors_owing_work: HashSet<SessionId>,
    /// Where each Agent Message that stops being written goes to have its
    /// pictures read (ADR-0086).
    stopped_messages: message_pictures::StoppedMessages,
    /// The Sessions on Peers that delegate to remote brokered Subagents
    /// here, as each Peer named them (ADR-0095). Held in memory alone.
    peer_delegators: peer_owned::PeerDelegators,
    /// The `brokered-events` stream of each remote brokered Subagent a Peer
    /// owns here that has told or been followed. Held in memory alone.
    brokered_event_logs: HashMap<SessionId, brokered_events::BrokeredEventLog>,
    /// Every Peer's request of a remote brokered Subagent here being
    /// answered, or answered and kept for its retries. Held in memory alone.
    inbound_work: tokio::sync::watch::Sender<Vec<crate::protocol::InboundWork>>,
    peer_acts: peer_owned::PeerActs,
    /// The brokered Subagents this Server's Sessions spawned on Remotes, and
    /// what their Remotes last said of each (ADR-0095).
    remote_subagents: remote_subagents::RemoteSubagents,
    /// Recent answered `view` operations kept store-wide for retry idempotency,
    /// bounded by [`KEPT_ANSWERED_OPERATIONS`] (ADR-0022).
    viewed_operations: AnsweredOperations<(SessionId, ViewSessionOperationId), ()>,
    /// Recent answered `agent_selection` operations kept store-wide for retry
    /// idempotency and conflict detection, bounded by
    /// [`KEPT_ANSWERED_OPERATIONS`] (ADR-0022).
    selection_operations:
        AnsweredOperations<(SessionId, AgentSelectionOperationId), AgentSelection>,
    /// What the Agents of each top-level Session here may change on a Forge,
    /// and of every Subagent beneath it: the remotes its Repository had before
    /// its first Turn (ADR-0112). Stored as each is pinned, and never moved.
    forge_pins: HashMap<SessionId, Vec<PinnedRemote>>,
    /// What the user is told of where each Session's remotes lead.
    remote_notices: HashMap<SessionId, forge_stand::RemoteNotices>,
}

impl SessionStoreState {
    /// Reclaims high-water-mark bucket/slot capacity across session-, request-,
    /// and checkout-keyed store collections that have drained or become sparse
    /// after bursts of hydration, checkout observation, deletions, or
    /// evictions. Workspace-registry maps (`workspaces`, `standings`,
    /// `repositories`) scale with the user's configured workspaces and are left
    /// untouched.
    pub(super) fn shrink_sparse_maps(&mut self) {
        self.supervision.shrink_sparse();
        shrink_sparse_map(&mut self.sessions);
        shrink_sparse_map(&mut self.unreadable_sessions);
        shrink_sparse_map(&mut self.prompts);
        self.subagent_trees.shrink_sparse();
        shrink_sparse_map(&mut self.stored_subagent_rows);
        shrink_sparse_map(&mut self.observed_checkouts);
        shrink_sparse_map(&mut self.guarded_checkout_recordings);
        if let Some(deferred) = &mut self.deferred {
            shrink_sparse_set(&mut deferred.sessions);
            shrink_sparse_map(&mut deferred.parents);
            shrink_sparse_set(&mut deferred.child_ids);
        }
        shrink_sparse_map(&mut self.in_use);
        shrink_sparse_set(&mut self.resumable_preparations);
        shrink_sparse_map(&mut self.posture_generations);
        shrink_sparse_map(&mut self.running_postures);
        shrink_sparse_map(&mut self.title_renames);
        shrink_sparse_set(&mut self.continuations_awaited);
        shrink_sparse_map(&mut self.agent_moves);
        self.scheduled_compactions.shrink_sparse();
        shrink_sparse_set(&mut self.actors_owing_work);
        shrink_sparse_map(&mut self.peer_delegators);
        shrink_sparse_map(&mut self.brokered_event_logs);
        self.peer_acts.shrink_sparse();
        self.remote_subagents.shrink_sparse();
        self.viewed_operations.shrink_sparse();
        self.selection_operations.shrink_sparse();
        shrink_sparse_map(&mut self.forge_pins);
        shrink_sparse_map(&mut self.remote_notices);
    }
}

/// A Session's recorded Context Breakdown as held in memory: unloaded until
/// first read from storage (and reset to `Unloaded` when the tree is evicted,
/// matching restart semantics), held while recorded in this process, or
/// explicitly absent for a fresh Session or one whose Model changed.
#[derive(Clone, Debug, Default)]
enum HeldContextBreakdown {
    #[default]
    Unloaded,
    Recorded(crate::protocol::ContextBreakdown),
    Absent,
}

/// A broadcast channel allocated on first subscription and released at the
/// next send or eviction sweep after the last subscriber leaves, so deferred
/// or unwatched sessions and streams do not keep a
/// [`SESSION_UPDATE_CAPACITY`]-slot ring buffer pinned in memory.
pub(super) struct LazyBroadcast<T> {
    channel: Option<broadcast::Sender<T>>,
}

impl<T> Default for LazyBroadcast<T> {
    fn default() -> Self {
        Self { channel: None }
    }
}

impl<T: Clone> LazyBroadcast<T> {
    pub(super) fn subscribe(&mut self) -> broadcast::Receiver<T> {
        self.channel
            .get_or_insert_with(|| broadcast::channel(SESSION_UPDATE_CAPACITY).0)
            .subscribe()
    }

    pub(super) fn has_subscribers(&self) -> bool {
        self.channel
            .as_ref()
            .is_some_and(|channel| channel.receiver_count() > 0)
    }

    pub(super) fn send(&mut self, value: T) {
        self.send_with(|| value);
    }

    pub(super) fn send_with(&mut self, build: impl FnOnce() -> T) {
        self.drop_if_unsubscribed();
        if let Some(channel) = &self.channel {
            let _ = channel.send(build());
        }
    }

    pub(super) fn drop_if_unsubscribed(&mut self) {
        if !self.has_subscribers() {
            self.channel = None;
        }
    }

    #[cfg(test)]
    pub(super) fn is_allocated(&self) -> bool {
        self.channel.is_some()
    }
}

type SessionUpdates = LazyBroadcast<SessionUpdate>;

/// The fields of [`SessionSummary`] that [`SessionSnapshot`] does not already
/// carry, kept beside the snapshot so a record never stores a second copy of
/// [`Session`], [`Workspace`], title, or linked items.
#[derive(Clone, Debug)]
struct SummaryMetadata {
    checkout_state: Option<Arc<crate::protocol::CheckoutSummary>>,
    settled_at: Option<SessionTimestamp>,
    standing_inputs: crate::protocol::SessionStandingInputs,
    total_usage: Option<crate::protocol::UsageTotal>,
    created_at: SessionTimestamp,
    updated_at: SessionTimestamp,
}

impl SummaryMetadata {
    fn from_summary(summary: SessionSummary) -> Self {
        Self {
            checkout_state: summary.checkout_state.map(Arc::new),
            settled_at: summary.settled_at,
            standing_inputs: summary.standing_inputs,
            total_usage: summary.total_usage,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
        }
    }
}

/// Live-only and hydrated runtime bookkeeping for a Session, kept behind an
/// `Option<Box<...>>` on [`SessionRecord`] so deferred sessions allocate none
/// of these maps, queues, or staging structs while waiting in storage; once
/// allocated, only awaited prompt-cache pricing or brokered-tree interrupt
/// marks keep the box alive across eviction.
#[derive(Default)]
struct SessionLiveState {
    context_fill_order: Option<(TurnId, u64)>,
    context_breakdown_order: Option<(TurnId, u64)>,
    context_breakdown: HeldContextBreakdown,
    /// What the Turn at work has written of the Session's Prompt Cache, held
    /// until it settles. Never stored: no Turn outlives its process.
    prompt_cache_write: Option<prompt_cache::StagedWrite>,
    /// What each Provider declares for the Turns the revision being committed
    /// settles with nothing staged — its Cache Lifetime, and whether the
    /// Turn's selection routes each call — read just before it lands.
    unstaged_declarations: Vec<(TurnId, crate::provider::CacheLifetime, bool)>,
    /// The prices the Session's Lapse Penalty is forecast at. Never stored,
    /// nor is the penalty.
    lapse_rates: Option<prompt_cache::LapseRates>,
    /// The diffs of the Session's File Changes held in memory, by their
    /// Activities, whose summaries say of them only what a closed row needs
    /// (ADR-0085): each from when it is recorded until its File Change has
    /// settled and a save that writes it has landed, and none once the
    /// Session is evicted. Storage answers for the rest.
    file_diffs: HashMap<ActivityId, crate::storage::HeldDiffs>,
    steer_targets: HashMap<PromptId, TurnId>,
    /// The steers a Turn that completed left waiting, which begin and steer
    /// the next Turn (ADR 0087): the first is owed that Turn's start among
    /// [`Self::turn_start_admissions`], and the rest are bound to the Turn it
    /// begins as it is delivered. Held only between the two.
    carried_steers: Option<waiting_steers::CarriedSteers>,
    /// When each queued Prompt promoted to steer became one, taken from the
    /// admission order's own count at its promotion: a steer's place among
    /// a Turn's steers is when it became a steer, its admission as one or
    /// its promotion (#837, ADR 0087), which the Prompt's own admission
    /// order, kept as it was, does not say.
    steered_since: HashMap<PromptId, PromptOrder>,
    /// Every Prompt admitted to begin a Turn of its own, against the moment
    /// it was admitted — the moment its Session began Working, before any
    /// Provider was reached (ADR 0024). An entry outlives its Prompt's
    /// delivery so the Working interval it opened can be closed against the
    /// Turn that Prompt began, leaving no gap between admission and Turn; it
    /// also keeps a queued admission owed its own Turn even when its command
    /// reaches the actor after the Continuation it was admitted during has
    /// settled.
    turn_start_admissions: HashMap<PromptId, SessionTimestamp>,
    selection_retry_prompt: Option<PromptId>,
    resume_states: HashMap<ProviderId, ProviderResumeState>,
    /// The Provider's own identity for the Subagent this Session is, on a
    /// Subagent's child Session alone.
    subagent_identity: Option<StoredSubagentIdentity>,
    /// The Watches this Session's Agent left running, by the Provider's own
    /// identity for each. They are never stored: every Watch dies with the
    /// Provider process that runs it, so a Session read back from storage has
    /// none, and the Monitoring derived from them starts over with it.
    watches: HashMap<ProviderWatchId, watches::LiveWatch>,
    /// The `wait_subagents` calls attributed to this Session that are waiting
    /// now, in the order they began, from which the Session's
    /// [`SessionSnapshot::waiting_on_subagents`] is read. Never stored: no
    /// call outlives the process answering it.
    subagent_waits: Vec<subagent_waits::OpenWait>,
    visual_preview_progress: Vec<preview_progress::OpenPreviewProgress>,
    /// When an interrupt last reached the work this Session's own Provider
    /// actor runs — its Turn, or the Subagents outliving one, whether the
    /// interrupt was this Session's or carried down from one above — which
    /// stands down whatever output its Provider still owed the brokered
    /// Subagents its Agents delegated to, as it stands down what the actor
    /// owed native ones (see
    /// [`SessionStoreState::owes_continuation_to_brokered_subagents`]). It
    /// also says whether an interrupt reached a scheduled Compaction's Turn
    /// before it completed, which withdraws the Prompts held behind it
    /// however the Turn then settles. Never stored: no Provider connection
    /// survives a stop to owe anything, nor any Turn to hold a Prompt.
    work_interrupted_at: Option<SessionTimestamp>,
    /// The Turn of this brokered Subagent's Session that an interrupt of a
    /// Session above it last found working, so that, settled as stopped, it
    /// reads as stopped from above rather than on its own — by the user, or
    /// by an Agent's `stop_subagent`. A Subagent Report tells the delegating
    /// Agent of a stop on its own and of none from above (CONTEXT.md:
    /// Subagent Report), so this is read as the Turn settles, through
    /// [`SessionStoreState::stopped_by_ancestor`]. Never stored: no Turn a
    /// restart finds open settles as stopped.
    stopped_by_ancestor: Option<TurnId>,
    /// The Reports waiting for this Session's Agent, oldest first: Subagent
    /// Reports built as the brokered Subagents it delegated to settled, and —
    /// for a Sidekick — Sidekick Reports of the Sessions it set to work, not
    /// yet handed to its Provider, because none is running to take them or
    /// because the orchestrator has yet to reach it. They wait for the head of
    /// the Session's next Turn, or for a Continuation one wakes (ADR 0035).
    /// Never stored: a restart loses what was held, and only the repair of a
    /// brokered Subagent's stretch the stop left open is reported afresh.
    held_reports: VecDeque<Report>,
    /// The pull requests the Session's own Agent is merging or closing, or
    /// has just (see [`pull_request_watches::Closing`]). Never stored: a
    /// restart finds each ended, and wakes the Agent no worse than to say so.
    pull_request_closings: Vec<pull_request_watches::Closing>,
    /// The work Sidekicks set going in this Session that they are owed
    /// Sidekick Reports of, piece by piece, once a Turn has taken it up:
    /// each Turn that took a Prompt one sent or that an Answer one gave went
    /// on in, each such Turn's branch of Subagents working on after it
    /// settled, and the Continuations those Subagents may wake once they
    /// have, and the Watches its work left running here, or the wake the
    /// last of them has yet to bring (see
    /// [`SessionStoreState::follow_sidekick_reports`]). Never
    /// stored: a restart loses what was owed, as it loses what was held.
    sidekick_work: followed_work::HeldWork<SessionId>,
    /// The Prompts Sidekicks sent this Session that no Turn has taken yet,
    /// each owed from its admission until a Turn takes it, when the Turn
    /// joins [`Self::sidekick_work`]. Never stored, as that is not.
    sidekick_prompts: Vec<sidekick_reports::SentPrompt>,
    /// The work Delegations set going in this Session — a brokered
    /// Subagent's — that their delegating Agents are owed Subagent Reports
    /// of, piece by piece: each Turn a Delegation began, and past its
    /// settling what it left going here (see
    /// [`SessionStoreState::follow_delegated_work`]). Never stored, as that
    /// is not.
    delegated_work: followed_work::HeldWork<subagent_reports::DelegatingSession>,
    /// The Delegations queued behind this brokered Subagent's work, to begin
    /// as resumes of their own once it settles, and those dropped that their
    /// Agents are yet to be told of (see [`queued_delegations`]). Never
    /// stored: a restart drops what was queued.
    queued_delegations: queued_delegations::DelegationQueue,
}

impl SessionLiveState {
    fn is_empty(&self) -> bool {
        let Self {
            context_fill_order,
            context_breakdown_order,
            context_breakdown,
            prompt_cache_write,
            unstaged_declarations,
            lapse_rates,
            file_diffs,
            steer_targets,
            carried_steers,
            steered_since,
            turn_start_admissions,
            selection_retry_prompt,
            resume_states,
            subagent_identity,
            watches,
            subagent_waits,
            visual_preview_progress,
            work_interrupted_at,
            stopped_by_ancestor,
            held_reports,
            pull_request_closings,
            sidekick_work,
            sidekick_prompts,
            delegated_work,
            queued_delegations,
        } = self;
        context_fill_order.is_none()
            && context_breakdown_order.is_none()
            && matches!(context_breakdown, HeldContextBreakdown::Unloaded)
            && prompt_cache_write.is_none()
            && unstaged_declarations.is_empty()
            && lapse_rates.is_none()
            && file_diffs.is_empty()
            && steer_targets.is_empty()
            && carried_steers.is_none()
            && steered_since.is_empty()
            && turn_start_admissions.is_empty()
            && selection_retry_prompt.is_none()
            && resume_states.is_empty()
            && subagent_identity.is_none()
            && watches.is_empty()
            && subagent_waits.is_empty()
            && visual_preview_progress.is_empty()
            && work_interrupted_at.is_none()
            && stopped_by_ancestor.is_none()
            && held_reports.is_empty()
            && pull_request_closings.is_empty()
            && sidekick_work.is_default()
            && sidekick_prompts.is_empty()
            && delegated_work.is_default()
            && !queued_delegations.holds_anything()
    }

    /// Releases storage-backed and actor-scoped runtime state when this
    /// Session's tree is evicted. Every field is destructured exhaustively so
    /// adding a new field forces an explicit eviction decision:
    /// - `file_diffs`, `resume_states`, `subagent_identity`: durable in
    ///   storage and reloaded on hydration.
    /// - `context_breakdown`: unloaded back to `Unloaded` (matching restart
    ///   semantics; a failed best-effort write is not held past eviction).
    /// - `context_fill_order`, `context_breakdown_order`: actor-scoped turn
    ///   sequence counters; all actors for an evicted tree have stopped.
    /// - `steered_since`: only orders pending steers; evicted sessions have
    ///   none.
    /// - `lapse_rates`: retained only while no pricing answer is held yet
    ///   (`RatesAnswer::Awaited`) so answers arriving while deferred apply on
    ///   the next hydration; already-resolved rates are dropped and re-forecast
    ///   on hydration.
    /// - `work_interrupted_at`, `stopped_by_ancestor`: cleared when the tree
    ///   contains no brokered subagent; retained when a brokered subagent is
    ///   present so `owes_continuation_to_brokered_subagents` does not misread
    ///   an interrupted subagent stretch after rehydration.
    /// - Remaining active-work fields are empty whenever a tree is eligible
    ///   for eviction.
    fn release_on_eviction(&mut self, has_brokered_subagent: bool) {
        let Self {
            context_fill_order,
            context_breakdown_order,
            context_breakdown,
            prompt_cache_write: _,
            unstaged_declarations: _,
            lapse_rates,
            file_diffs,
            steer_targets: _,
            carried_steers: _,
            steered_since,
            turn_start_admissions: _,
            selection_retry_prompt: _,
            resume_states,
            subagent_identity,
            watches: _,
            subagent_waits: _,
            visual_preview_progress: _,
            work_interrupted_at,
            stopped_by_ancestor,
            held_reports: _,
            pull_request_closings: _,
            sidekick_work: _,
            sidekick_prompts: _,
            delegated_work: _,
            queued_delegations: _,
        } = self;
        *context_fill_order = None;
        *context_breakdown_order = None;
        *context_breakdown = HeldContextBreakdown::Unloaded;
        *file_diffs = HashMap::new();
        *steered_since = HashMap::new();
        *resume_states = HashMap::new();
        *subagent_identity = None;
        if lapse_rates
            .as_ref()
            .is_some_and(|rates| !rates.is_awaited())
        {
            *lapse_rates = None;
        }
        if !has_brokered_subagent {
            *work_interrupted_at = None;
            *stopped_by_ancestor = None;
        }
    }
}

struct SessionRecord {
    snapshot: SessionSnapshot,
    summary: SummaryMetadata,
    updates: SessionUpdates,
    live: Option<Box<SessionLiveState>>,
    next_prompt_order: PromptOrder,
    /// Whether this is a brokered Subagent's Session: one Shaman spawned through
    /// the Broker, on a Provider the delegating Agent chose, rather than one
    /// the delegating Agent's own Provider spawned. A brokered Subagent's
    /// conversation runs on a Provider actor of its own instead of riding the
    /// actor of its nearest ancestor that owns one, as a native Subagent's
    /// does (ADR 0035). Fixed at the spawn and stored with the Session, so the
    /// next process routes its Provider work the way this one did. A
    /// top-level Session owns its actor by having no parent, so this says
    /// nothing of one: ask [`SessionRecord::owns_provider_actor`] instead.
    brokered: bool,
    /// What the Session's Agent is owed of the issues it was started from, at
    /// the head of its first Turn alone; stored with the Session, so a
    /// restart before that Turn begins still owes it.
    issue_context: Option<Box<crate::provider::IssueContext>>,
    /// Where this Session's Agent last worked, while the Session has Moved
    /// since and its Agent is still owed the note saying so: the head of its
    /// next Turn's input carries it (see [`SessionStore::take_turn_head`]).
    /// Stored with the Session, so a restart before that Turn still owes it.
    /// Two Moves before that Turn owe one note, from here to where the
    /// Session stands then; a Move back here owes none.
    moved_from: Option<Box<ExecutionDirectory>>,
    /// The Peers whose words this Session has taken, by their fingerprints: a
    /// Prompt, its place in the queue, an Answer or what a Compaction was to
    /// keep. What was said stays in the conversation, so this is never taken
    /// back and is stored with the Session. A Sidekick sends no Prompt past
    /// the ceiling of any of them (see
    /// [`SessionStoreState::refuse_work_past_ceiling`]).
    heard_peers: std::collections::BTreeSet<String>,
    /// What the Session's Agent is owed of the pull request it was begun on,
    /// at the head of its first Turn alone; stored with the Session, so a
    /// restart before that Turn begins still owes it.
    pull_request_context: Option<Box<crate::provider::PullRequestContext>>,
    /// The Watch of each pull request the Session links that has or had one
    /// (ADR-0111): run by the Server, and stored with those links. Never
    /// among [`SessionLiveState::watches`], which are the Provider's and die
    /// with it.
    server_watches: crate::storage::StoredServerWatches,
    /// What this Session owes storage: which of its rows moved since its
    /// last save, and the acts of Sidekicks on it that land in the same
    /// transaction as the changes they follow. A save is encoded from this
    /// record's own history, the one copy of it the Server holds.
    unsaved: crate::storage::Unsaved,
    /// When anything last used this Session: a commit to it, its history
    /// being read in, an access entering the hydration boundary, or a sweep
    /// finding something holding it. A tree is evicted only once every
    /// Session of it has gone unused for the idle period.
    used_at: std::time::Instant,
}

impl SessionRecord {
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            checkout_state: self.summary.checkout_state.as_deref().cloned(),
            session: self.snapshot.session.clone(),
            title: self.snapshot.title.clone(),
            title_pending: self.snapshot.title_pending,
            icon: self.snapshot.icon.clone(),
            settled_at: self.summary.settled_at,
            standing_inputs: self.summary.standing_inputs.clone(),
            total_usage: self.summary.total_usage,
            own_cost: self.snapshot.own_cost,
            linked_pull_requests: self.snapshot.linked_pull_requests.clone(),
            created_at: self.summary.created_at,
            updated_at: self.summary.updated_at,
            linked_issues: self.snapshot.linked_issues.clone(),
        }
    }

    fn unreadable_summary(&self) -> crate::protocol::UnreadableSessionSummary {
        crate::protocol::UnreadableSessionSummary {
            id: self.snapshot.session.id,
            title: self.snapshot.title.clone(),
            created_at: self.summary.created_at,
            updated_at: self.summary.updated_at,
            workspace: Some(self.snapshot.session.workspace.clone()),
        }
    }

    fn live(&self) -> Option<&SessionLiveState> {
        self.live.as_deref()
    }

    fn live_mut(&mut self) -> &mut SessionLiveState {
        self.live.get_or_insert_with(Default::default)
    }

    fn compact_live(&mut self) {
        if self.live.as_deref().is_some_and(SessionLiveState::is_empty) {
            self.live = None;
        }
    }

    fn turn_start_admissions(&self) -> &HashMap<PromptId, SessionTimestamp> {
        static EMPTY: std::sync::LazyLock<HashMap<PromptId, SessionTimestamp>> =
            std::sync::LazyLock::new(HashMap::new);
        self.live()
            .map_or(&*EMPTY, |live| &live.turn_start_admissions)
    }

    fn context_breakdown(&self) -> &HeldContextBreakdown {
        const UNLOADED: HeldContextBreakdown = HeldContextBreakdown::Unloaded;
        self.live()
            .map_or(&UNLOADED, |live| &live.context_breakdown)
    }
}

pub(crate) struct SessionFeed {
    pub(crate) snapshot: SessionSnapshot,
    pub(crate) updates: broadcast::Receiver<SessionUpdate>,
}

pub(crate) struct SessionCatalogFeed {
    pub(crate) snapshot: SessionCatalogSnapshot,
    pub(crate) updates: broadcast::Receiver<SessionCatalogUpdate>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeleteSessionError {
    SessionNotFound,
    /// The Session is a Subagent's, whose deletion is its parent's alone:
    /// deleting it directly would leave the parent's Transcript row naming a
    /// Session that no longer exists.
    SubagentSession,
    /// Work is still running in the Session or one of its Subagents. The
    /// whole subtree must survive together until that work finishes.
    WorkingSession,
    Storage(String),
}

pub(crate) struct DeletedSession {
    /// The Repositories whose orphaned Managed Worktrees may now be
    /// Reclaimed: each one a Session of the deleted subtree worked in, the
    /// deleted Session's first. A Session outside supported source control
    /// has no Repository pass to run after deletion.
    pub(crate) repositories: Vec<crate::protocol::Repository>,
    /// Where any Move left pending in the deleted subtree was bound, which
    /// nothing is bound for on its account any longer.
    pub(crate) abandoned: Vec<crate::protocol::ExecutionDirectory>,
    /// Every Session whose Provider actor held a conversation the deletion
    /// took, the deleted Session first: each actor has nothing left to serve
    /// and is closed.
    pub(crate) actor_owners: Vec<SessionId>,
    /// The brokered Subagents the deleted Sessions spawned on Remotes, each
    /// owed a deletion there (ADR-0095).
    pub(crate) remote_subagents: RemoteDeletions,
}

/// Dresses one copy of a Workspace in what the `workspaces` table holds for
/// it — its Icon and its Description, or neither where it holds no row —
/// whatever that copy carried before: the table is authoritative, and every
/// copy this store hands out is read against it. The Sidekick Workspace,
/// where `sidekick` names it, is the one Workspace with an Icon to wear where
/// the table holds none: its standing default ([`shaman_icons::SIDEKICK_ICON`]).
fn dress_workspace(
    workspaces: &HashMap<WorkspaceId, StoredWorkspace>,
    sidekick: Option<&crate::sidekick::SidekickWorkspace>,
    workspace: &mut Workspace,
) {
    let stored = workspaces.get(&workspace.id);
    workspace.icon = stored.and_then(|stored| stored.icon.clone()).or_else(|| {
        sidekick
            .is_some_and(|sidekick| sidekick.holds(workspace))
            .then(|| shaman_icons::SIDEKICK_ICON.to_owned())
    });
    workspace.description = stored.and_then(|stored| stored.description.clone());
}

impl SessionStore {
    /// [`Self::new_with_cache_declarations`] with no Provider declaring a Cache
    /// Lifetime, for a test that hosts none.
    #[cfg(test)]
    pub(crate) fn new(
        restored: RestoredSessions,
        storage: StorageSink,
        resumable_preparations: Vec<SessionId>,
        workspaces: HashMap<WorkspaceId, StoredWorkspace>,
    ) -> Self {
        Self::new_with_cache_declarations(
            restored,
            storage,
            resumable_preparations,
            workspaces,
            None,
        )
    }

    /// `resumable_preparations` names the Sessions a stored Worktree
    /// preparation can still bring to their first Turn; their Prompts are the
    /// one kind restoration leaves standing (ADR 0024).
    ///
    /// `workspaces` is the `workspaces` table's whole reading at startup.
    /// The Sidekick Workspace is not known yet, so its Sessions are dressed
    /// again once [`SessionStore::with_sidekicks`] names it.
    /// It is applied over every restored Session's own copy of its Workspace
    /// here, once, rather than trusted from `StoredSessionMetadata`: that copy
    /// is exactly as stale as whatever the Session last committed, while the
    /// table is authoritative, so it must win regardless of which is newer.
    /// Later, on-demand history hydration ([`SessionStore::hydrate`]) already
    /// preserves grouping learned without opening that history over whatever a
    /// freshly decoded row says, which is what carries this correction
    /// forward.
    ///
    /// `cache_declarations` says which Cache Lifetime each Provider declares,
    /// which a Turn whose output nothing staged settles by: one a stop left
    /// open, settled here or as its history is read in. With none, such a Turn
    /// settles as a Provider declaring no lifetime's would.
    pub(crate) fn new_with_cache_declarations(
        restored: RestoredSessions,
        storage: StorageSink,
        resumable_preparations: Vec<SessionId>,
        workspaces: HashMap<WorkspaceId, StoredWorkspace>,
        cache_declarations: Option<prompt_cache::DeclaredCaches>,
    ) -> Self {
        let started = std::time::Instant::now();
        let RestoredSessions {
            readable: persisted_sessions,
            unreadable,
            deferred,
            forge_pins,
        } = restored;
        // Every stored moment the store itself minted, so the clock resumes
        // past all of them. A Settle is minted without a commit, so it can
        // stand later than any `updated_at` and would otherwise be the one
        // moment a restored clock could hand out twice.
        let last_timestamp = persisted_sessions
            .iter()
            .flat_map(|persisted| {
                [
                    Some(persisted.summary.updated_at),
                    persisted.summary.settled_at,
                    persisted.summary.standing_inputs.viewed_at,
                ]
            })
            .flatten()
            .chain(
                unreadable
                    .iter()
                    .map(|unreadable| unreadable.summary.updated_at),
            )
            .max();
        let catalog = SessionCatalogPublisher::new();
        let mut sessions = HashMap::new();
        let mut prompts = HashMap::new();
        for mut persisted in persisted_sessions {
            dress_workspace(&workspaces, None, &mut persisted.snapshot.session.workspace);
            sessions.insert(
                persisted.snapshot.session.id,
                // Only hydration hands the writer a Session read back from
                // storage, so only it notes what recovery moved.
                Box::new(hydration::restored_record(persisted, &mut prompts).0),
            );
        }
        let unreadable_sessions = unreadable
            .into_iter()
            .map(|mut unreadable| {
                if let Some(workspace) = &mut unreadable.summary.workspace {
                    dress_workspace(&workspaces, None, workspace);
                }
                (unreadable.summary.id, unreadable)
            })
            .collect();
        let mut state = SessionStoreState {
            supervision: Default::default(),
            sessions,
            unreadable_sessions,
            prompts,
            last_timestamp,
            catalog,
            subagent_trees: Default::default(),
            remote_readings: Default::default(),
            remote_reports: Default::default(),
            visual_previews: None,
            sidekick_workspace: None,
            stored_subagent_rows: HashMap::new(),
            observed_checkouts: HashMap::new(),
            guarded_checkout_recordings: HashMap::new(),
            next_guarded_checkout_recording: 0,
            deferred,
            in_use: HashMap::new(),
            resumable_preparations: resumable_preparations.into_iter().collect(),
            posture_generations: HashMap::new(),
            running_postures: HashMap::new(),
            peer_ceilings: None,
            heard_by_deleted: Default::default(),
            provider_kinds: None,
            title_renames: HashMap::new(),
            workspaces,
            sightings: Default::default(),
            standings: HashMap::new(),
            repositories: HashMap::new(),
            registry_changes: Default::default(),
            worked_order: Vec::new(),
            report_notices: None,
            checkout_moves: None,
            server_watch_notices: None,
            lapse_rate_source: None,
            cache_declarations,
            effective_selection_names: None,
            continuations_awaited: Default::default(),
            agent_moves: Default::default(),
            scheduled_compactions: Default::default(),
            scheduled_compaction_rules: None,
            actors_owing_work: Default::default(),
            stopped_messages: Default::default(),
            peer_delegators: Default::default(),
            brokered_event_logs: Default::default(),
            inbound_work: tokio::sync::watch::channel(Vec::new()).0,
            peer_acts: Default::default(),
            remote_subagents: Default::default(),
            viewed_operations: Default::default(),
            selection_operations: Default::default(),
            forge_pins,
            remote_notices: Default::default(),
        };
        state.worked_order = state.worked_order();
        // A history still waiting in storage has nothing a save could be
        // encoded from; hydration says what storage holds once it is read.
        if let Some(deferred) = &state.deferred {
            for session_id in &deferred.sessions {
                if let Some(record) = state.sessions.get_mut(session_id) {
                    record.unsaved = crate::storage::Unsaved::unheld();
                }
            }
        }
        // Durable Turns reconstruct Working and Usage before any Session can
        // be listed or opened, without committing synthetic changes.
        let projection_started = std::time::Instant::now();
        state.restore_projections();
        state.restore_server_watches();
        // A history read eagerly rather than on access is withdrawn here
        // instead; a deferred one waits for the hydration that reads it.
        let readable = state.sessions.keys().copied().collect::<Vec<_>>();
        state.withdraw_stranded_prompts(&storage, readable.clone());
        // A Turn read still open was run by a process this history outlived;
        // the same goes for one a deferred hydration reads later.
        state.settle_stopped_turns(&storage, readable);
        tracing::debug!(
            sessions = state.sessions.len(),
            projection_ms = projection_started.elapsed().as_secs_f64() * 1000.0,
            restoration_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Session restoration completed"
        );
        let (_detached, settings) = watch::channel(SettingsSnapshot::default());
        let state = Arc::new(Mutex::new(state));
        // The writer reads what each Session owes from here, the one copy of
        // its history the Server holds.
        storage.hold(Arc::new(saves::HeldStore(state.clone())));
        Self {
            state,
            storage,
            hydration: Arc::new(tokio::sync::Mutex::new(())),
            settings,
        }
    }

    /// What moves on with every change of the Server's Settings.
    pub(crate) fn settings_changes(&self) -> watch::Receiver<SettingsSnapshot> {
        self.settings.clone()
    }

    /// Attaches the Server's unpublished visual preview service so unpublished
    /// previews are discarded synchronously on Turn settlement and Session
    /// deletion.
    pub(crate) fn set_visual_previews(
        &self,
        previews: crate::visual_preview::VisualPreviewService,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.visual_previews = Some(previews);
    }

    /// The active Turn ID for `session_id`, if any Turn is currently open.
    pub(crate) fn active_turn_id(&self, session_id: SessionId) -> Option<TurnId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state.sessions.get(&session_id)?;
        projection::active_turn_id(&record.snapshot).ok().flatten()
    }

    /// Returns whether an unpublished preview started for `(session_id, turn_id)`
    /// is still eligible to be retained: the Session still exists, and if the
    /// preview began during an active Turn, that same Turn is still open.
    pub(crate) fn preview_still_live(
        &self,
        session_id: SessionId,
        started_turn: Option<TurnId>,
    ) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get(&session_id) else {
            return false;
        };
        match started_turn {
            Some(expected) => {
                projection::active_turn_id(&record.snapshot).ok().flatten() == Some(expected)
            }
            None => true,
        }
    }

    /// Whether `session_id` is currently a live Session held by this Server
    /// (whether hydrated or deferred, and immediately `false` once deleted).
    pub(crate) fn has_session(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .contains_key(&session_id)
    }

    #[cfg(test)]
    pub(super) fn has_allocated_update_channel(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .is_some_and(|record| record.updates.is_allocated())
    }

    #[cfg(test)]
    pub(super) fn has_allocated_live_state(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .is_some_and(|record| record.live.is_some())
    }

    #[cfg(test)]
    pub(super) fn checkout_state_arc(
        &self,
        session_id: SessionId,
    ) -> Option<Arc<crate::protocol::CheckoutSummary>> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .and_then(|record| record.summary.checkout_state.clone())
    }

    #[cfg(test)]
    pub(super) fn subagent_tree_channel_count(&self) -> usize {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .subagent_trees
            .channel_count()
    }

    #[cfg(test)]
    pub(super) fn has_indexed_prompt(&self, prompt_id: PromptId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .prompts
            .contains_key(&prompt_id)
    }

    #[cfg(test)]
    pub(super) fn has_allocated_brokered_event_channel(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .brokered_event_logs
            .get(&session_id)
            .is_some_and(brokered_events::BrokeredEventLog::has_allocated_channel)
    }

    /// Ensures `session_id` (and any unsaved ancestor Sessions) have landed in
    /// durable storage so session-owned rows with foreign keys to `sessions(id)`
    /// — such as published visuals — can commit synchronously before returning.
    pub(crate) async fn ensure_persisted(
        &self,
        session_id: SessionId,
        repository: &crate::storage::StorageRepository,
    ) -> anyhow::Result<()> {
        let saves = {
            let mut state = self
                .state
                .lock()
                .expect("Session store lock is not poisoned");
            if !state.sessions.contains_key(&session_id) {
                anyhow::bail!("session {session_id} does not exist");
            }
            let mut chain = Vec::new();
            let mut cursor = Some(session_id);
            while let Some(id) = cursor {
                if chain.contains(&id) {
                    break;
                }
                chain.push(id);
                cursor = state
                    .sessions
                    .get(&id)
                    .and_then(|record| record.snapshot.session.parent);
            }
            chain.reverse();

            let mut saves = Vec::new();
            for id in chain {
                if let Some(record) = state.sessions.get_mut(&id)
                    && record.unsaved.owes_save()
                    && let Some(save) = record.take_save()?
                {
                    saves.push(save);
                }
            }
            saves
        };

        if saves.is_empty() && repository.session_exists(session_id).await? {
            return Ok(());
        }
        let storage = self.storage.clone();
        let _landed = tokio::task::spawn_blocking(move || storage.save(saves))
            .await
            .map_err(|error| anyhow::anyhow!("flush session to storage: {error}"))??;
        if !repository.session_exists(session_id).await? {
            anyhow::bail!("session {session_id} could not be persisted to storage");
        }
        Ok(())
    }

    /// Follows the live Server Settings rather than the built-in defaults a
    /// store starts with, so every history hydrated from here on reconciles
    /// against what the server is actually running under. The server always
    /// chains this; only tests, which run under the defaults, omit it.
    pub(crate) fn with_settings(mut self, settings: watch::Receiver<SettingsSnapshot>) -> Self {
        self.settings = settings;
        self
    }

    /// Reads each Provider's kind from `kinds`, so a Provider is given the
    /// posture of the kind it is hosted as rather than the one its ID may
    /// name: a Provider hosted as Native under an ID an ACP Provider could
    /// take is no ACP Provider (ADR-0091). The server always chains this,
    /// over its Provider registry; a test that hosts no Provider omits it.
    pub(crate) fn with_provider_kinds(self, kinds: Arc<dyn posture::ProviderKinds>) -> Self {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .provider_kinds = Some(kinds);
        self
    }

    pub(crate) fn subscribe(&self, session_id: SessionId) -> Option<SessionFeed> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        state.mark_used(session_id);
        let record = state.sessions.get_mut(&session_id)?;
        Some(SessionFeed {
            snapshot: record.snapshot.clone(),
            updates: record.updates.subscribe(),
        })
    }

    pub(crate) fn subscribe_catalog(
        &self,
        workspace_paths: crate::protocol::WorkspacePaths,
    ) -> SessionCatalogFeed {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut session_ids = state
            .sessions
            .iter()
            // A Subagent's child Session rides no catalog: every client lists
            // what the catalog holds, and a child joins no listing.
            .filter(|(_, record)| !record.snapshot.session.is_subagent())
            .map(|(session_id, _)| *session_id)
            .chain(
                state
                    .unreadable_sessions
                    .keys()
                    .filter(|id| !state.is_stored_child(**id))
                    .copied(),
            )
            .collect::<Vec<_>>();
        session_ids.sort_unstable_by_key(ToString::to_string);
        // Every observed Worktree, not only the ones a Session references, so a
        // client joining or rejoining takes the whole set at once.
        let mut checkout_states = state
            .observed_checkouts
            .values()
            .cloned()
            .collect::<Vec<_>>();
        checkout_states
            .sort_unstable_by(|left, right| left.association.id.cmp(&right.association.id));
        let (revision, updates) = state.catalog.subscribe();
        SessionCatalogFeed {
            snapshot: SessionCatalogSnapshot {
                workspace_paths,
                revision,
                session_ids,
                checkout_states,
            },
            updates,
        }
    }

    pub(crate) fn snapshot(&self, session_id: SessionId) -> Option<SessionSnapshot> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        state
            .sessions
            .get(&session_id)
            .map(|record| record.snapshot.clone())
    }

    /// The Session itself, without the Transcript its snapshot carries.
    pub(crate) fn session(&self, session_id: SessionId) -> Option<Session> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .map(|record| record.snapshot.session.clone())
    }

    /// A Session's snapshot beside the summary its listing carries, read at
    /// one moment, for a reader wanting both what a Session holds and what
    /// its listing says of it. `None` where [`Self::snapshot`] is.
    pub(crate) fn snapshot_and_summary(
        &self,
        session_id: SessionId,
    ) -> Option<(SessionSnapshot, SessionSummary)> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return None;
        }
        state
            .sessions
            .get(&session_id)
            .map(|record| (record.snapshot.clone(), record.summary()))
    }

    pub(crate) fn knows_prompt(&self, prompt_id: PromptId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .prompts
            .contains_key(&prompt_id)
    }

    /// Whether this store holds the Session.
    pub(crate) fn holds(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .contains_key(&session_id)
    }

    pub(crate) fn execution_directory(&self, session_id: SessionId) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .map(|record| record.snapshot.session.execution_directory.path.clone())
    }

    /// The Provider the Session was selected with, or `None` while no Agent
    /// Selection has reached it yet. ADR-0005 fixes this per Session: the
    /// orchestrator routes by it, and selection mutations may not change it.
    pub(crate) fn provider(&self, session_id: SessionId) -> Option<ProviderId> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .and_then(|record| record.snapshot.session.agent_selection.as_ref())
            .map(|selection| selection.provider.clone())
    }

    /// Whether any Session held on `provider` is Working, as a deletion
    /// reads it: what a Provider's removal waits for, so it never cuts a
    /// Turn short under its user.
    pub(crate) fn works_on_provider(&self, provider: &ProviderId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .works_on_provider(provider)
    }

    /// How many Sessions held on `provider` are Working.
    pub(crate) fn working_on_provider(&self, provider: &ProviderId) -> usize {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .working_on_provider(provider)
    }

    /// Runs `act` where no Session held on `provider` is Working, under the
    /// store's lock, so no Prompt is admitted to one until it has: nothing,
    /// where one is. `act` must not call back into the store.
    pub(crate) fn while_none_works_on<T>(
        &self,
        provider: &ProviderId,
        act: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        (!state.works_on_provider(provider)).then(act)
    }

    pub(crate) fn resume_state(
        &self,
        session_id: SessionId,
        provider: &ProviderId,
    ) -> Option<ProviderResumeState> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .and_then(|record| record.live()?.resume_states.get(provider))
            .cloned()
    }

    /// Saves a Session's Resume State durably before the Session holds it,
    /// after whatever else the Session owed storage, since the state's row
    /// names the Session's. The store's lock is held throughout, so no save
    /// of the Session taken meanwhile can land ahead of the one taken here.
    pub(crate) fn save_resume_state(
        &self,
        session_id: SessionId,
        provider: ProviderId,
        resume_state: ProviderResumeState,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let save = state
            .sessions
            .get_mut(&session_id)
            .map(|record| record.take_save())
            .transpose()?
            .flatten();
        self.storage.save_resume_state(
            save,
            StoredResumeState {
                session_id,
                provider: provider.clone(),
                resume_state: resume_state.clone(),
            },
        )?;
        state
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?
            .live_mut()
            .resume_states
            .insert(provider, resume_state);
        Ok(())
    }

    pub(crate) fn delete(
        &self,
        session_id: SessionId,
    ) -> Result<DeletedSession, DeleteSessionError> {
        self.delete_tree(session_id, None)
    }

    /// Deletes the remote brokered Subagent `session_id` the Peer `peer`
    /// owns here, and everything beneath it, for that Peer (ADR-0095): as
    /// the user deletes a top-level Session, but whatever still works in it,
    /// since its Peer no longer wants it — its parent there deleted, or its
    /// Pairing ended — and whoever deletes it closes the actors working there
    /// with it. Refused for any Session that Peer does not own here.
    pub(crate) fn delete_owned_by_peer(
        &self,
        session_id: SessionId,
        peer: &str,
    ) -> Result<DeletedSession, DeleteSessionError> {
        self.delete_tree(session_id, Some(peer))
    }

    /// [`Self::delete`], or for the Peer `peer`, where given,
    /// [`Self::delete_owned_by_peer`].
    fn delete_tree(
        &self,
        session_id: SessionId,
        peer: Option<&str>,
    ) -> Result<DeletedSession, DeleteSessionError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(peer) = peer
            && state.owning_peer(session_id).as_deref() != Some(peer)
        {
            return Err(if state.sessions.contains_key(&session_id) {
                DeleteSessionError::SubagentSession
            } else {
                DeleteSessionError::SessionNotFound
            });
        }
        match state.sessions.get(&session_id) {
            None if !state.unreadable_sessions.contains_key(&session_id) => {
                return Err(DeleteSessionError::SessionNotFound);
            }
            Some(record) if record.snapshot.session.is_subagent() && peer.is_none() => {
                return Err(DeleteSessionError::SubagentSession);
            }
            // Its owning Peer deletes a Subagent it spawned here, read or not.
            _ if peer.is_none() && state.is_stored_child(session_id) => {
                return Err(DeleteSessionError::SubagentSession);
            }
            _ => {}
        }
        let repository = state
            .sessions
            .get(&session_id)
            .and_then(|record| {
                record
                    .snapshot
                    .session
                    .workspace
                    .repository
                    .as_deref()
                    .cloned()
            })
            .or_else(|| {
                state
                    .unreadable_sessions
                    .get(&session_id)
                    .and_then(|unreadable| unreadable.summary.workspace.as_ref())
                    .and_then(|workspace| workspace.repository.as_deref().cloned())
            });
        // A Session's Subagent subtree shares its deletion, walked deepest
        // first so a failure partway leaves no child severed from the parent
        // that is its only way in. Only the named Session is announced,
        // because its children were never announced to begin with.
        let mut doomed = vec![session_id];
        let mut walk = 0;
        while walk < doomed.len() {
            let parent = doomed[walk];
            doomed.extend(
                state
                    .sessions
                    .iter()
                    .filter(|(_, record)| record.snapshot.session.parent == Some(parent))
                    .map(|(child_id, _)| *child_id),
            );
            if let Some(deferred) = &state.deferred {
                let unreadable_children = deferred
                    .parents
                    .iter()
                    .filter(|(id, stored_parent)| {
                        **stored_parent == Some(parent)
                            && state.unreadable_sessions.contains_key(id)
                    })
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>();
                doomed.extend(unreadable_children);
            }
            walk += 1;
        }
        // Every Repository the subtree worked in, since a Subagent may work
        // in a Worktree of another than its parent's.
        let mut repositories = Vec::<crate::protocol::Repository>::new();
        for repository in repository
            .into_iter()
            .chain(doomed.iter().filter_map(|doomed_id| {
                state
                    .sessions
                    .get(doomed_id)?
                    .snapshot
                    .session
                    .workspace
                    .repository
                    .as_deref()
                    .cloned()
            }))
        {
            if !repositories.iter().any(|known| known.id == repository.id) {
                repositories.push(repository);
            }
        }
        if peer.is_none()
            && doomed.iter().any(|doomed_id| {
                state
                    .sessions
                    .get(doomed_id)
                    .is_some_and(|record| record.snapshot.session.working_since.is_some())
            })
        {
            return Err(DeleteSessionError::WorkingSession);
        }
        let abandoned = doomed
            .iter()
            .filter_map(|doomed_id| state.sessions.get(doomed_id))
            .filter_map(|record| record.snapshot.session.pending_move.as_ref())
            .map(|pending| pending.destination.clone())
            .collect();
        // Every Provider actor holding a conversation the deletion takes
        // closes with it: the deleted Session's own — a top-level Session
        // owns one even when its history was unreadable and the store holds
        // no record to ask — and that of every brokered Subagent beneath it,
        // each on an actor of its own (ADR 0035). A native Subagent's
        // conversation rides one of those, and an unreadable Session below
        // never ran on one.
        let actor_owners = std::iter::once(session_id)
            .chain(state.actor_owners_beneath(session_id))
            .collect();
        // Every Session's joins to its Attachments land first: another
        // Session's, so the deletion keeps an Attachment it has bound but not
        // yet saved, and the doomed Sessions' own, so the deletion reclaims
        // the Attachments only they bound.
        let taken = state.take_saves(None);
        let mut saves = taken.saves;
        if let Some(error) = taken.unencoded.into_iter().next() {
            // What was encoded still lands; the deletion waits for what was
            // not.
            let _ = self.storage.save(saves);
            return Err(DeleteSessionError::Storage(error.to_string()));
        }
        for doomed_id in doomed.iter().rev() {
            // Storage out of step with some other Session is told that
            // Session whole before anything is deleted; a Session written
            // whole is never out of step, so asking twice is enough.
            let mut asked = 0;
            loop {
                let deletion = self
                    .storage
                    .deleted(std::mem::take(&mut saves), *doomed_id)
                    .map_err(|error| DeleteSessionError::Storage(error.to_string()))?;
                let owed = match deletion {
                    crate::storage::Deletion::Deleted => break,
                    crate::storage::Deletion::OwedWhole(owed) if asked < 2 => owed,
                    crate::storage::Deletion::OwedWhole(_) => {
                        return Err(DeleteSessionError::Storage(
                            "storage is out of step with a Session that could not be written \
                             whole"
                                .to_owned(),
                        ));
                    }
                };
                asked += 1;
                for session_id in &owed {
                    if let Some(record) = state.sessions.get_mut(session_id) {
                        record.unsaved.rewrite_whole();
                    }
                }
                let taken = state.take_saves(Some(&owed.into_iter().collect()));
                if let Some(error) = taken.unencoded.into_iter().next() {
                    let _ = self.storage.save(taken.saves);
                    return Err(DeleteSessionError::Storage(error.to_string()));
                }
                saves = taken.saves;
            }
            if let Some(record) = state.sessions.remove(doomed_id) {
                state.heard_by_deleted.keep(*doomed_id, record.heard_peers);
            }
            if let Some(previews) = &state.visual_previews {
                previews.discard_for_session(*doomed_id);
                previews.delete_exports_for_session(*doomed_id);
            }
            state.scheduled_compactions.forget(*doomed_id);
            state.agent_moves.remove(doomed_id);
            state.posture_generations.remove(doomed_id);
            state.running_postures.remove(doomed_id);
            state.title_renames.remove(doomed_id);
            state.forge_pins.remove(doomed_id);
            state.remote_notices.remove(doomed_id);
            state.resumable_preparations.remove(doomed_id);
            state.continuations_awaited.remove(doomed_id);
            state.actors_owing_work.remove(doomed_id);
            state.unreadable_sessions.remove(doomed_id);
            if let Some(deferred) = &mut state.deferred {
                deferred.sessions.remove(doomed_id);
                deferred.parents.remove(doomed_id);
                deferred.child_ids.remove(doomed_id);
            }
        }
        state
            .prompts
            .retain(|_, owner| !doomed.contains(&owner.session_id));
        state
            .viewed_operations
            .retain(|(session_id, _)| !doomed.contains(session_id));
        state
            .selection_operations
            .retain(|(session_id, _)| !doomed.contains(session_id));
        for doomed_id in &doomed {
            state.stored_subagent_rows.remove(doomed_id);
        }
        state.forget_sidekicks(&doomed);
        state.supervision.forget(&doomed);
        state.forget_peer_owned(&doomed);
        state.forget_brokered_events(&doomed);
        let remote_subagents = state.forget_remote_subagents(&doomed);
        // A Peer's Subagent was never listed, so no listing hears it go.
        if peer.is_none() {
            state.publish_catalog_change(SessionCatalogChange::Deleted { session_id });
        }
        state.subagent_trees.invalidate(session_id);
        Ok(DeletedSession {
            repositories,
            abandoned,
            actor_owners,
            remote_subagents,
        })
    }

    pub(crate) fn list(
        &self,
        workspace: Option<&crate::protocol::WorkspaceId>,
    ) -> Vec<SessionListItem> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut summaries = state
            .sessions
            .values()
            // A Subagent's child Session joins no listing: it is reachable
            // only through the row in its parent's Transcript.
            .filter(|record| !record.snapshot.session.is_subagent())
            .filter(|record| {
                workspace
                    .as_ref()
                    .is_none_or(|path| record.snapshot.session.workspace.id == **path)
            })
            .map(|record| SessionListItem::Readable(Box::new(record.summary())))
            .chain(
                state
                    .unreadable_sessions
                    .values()
                    .filter(|unreadable| !state.is_stored_child(unreadable.summary.id))
                    .filter(|unreadable| {
                        workspace.as_ref().is_none_or(|path| {
                            unreadable
                                .summary
                                .workspace
                                .as_ref()
                                .is_none_or(|workspace| workspace.id == **path)
                        })
                    })
                    .map(|unreadable| unreadable.summary.clone())
                    .map(SessionListItem::Unreadable),
            )
            .collect::<Vec<_>>();
        summaries.sort_unstable_by_key(|summary| Reverse(summary.updated_at()));
        summaries
    }
}

impl SessionStoreState {
    /// Whether any Session held on `provider` is Working.
    fn works_on_provider(&self, provider: &ProviderId) -> bool {
        self.working_on_provider(provider) > 0
    }

    fn working_on_provider(&self, provider: &ProviderId) -> usize {
        self.sessions
            .values()
            .filter(|record| {
                record.snapshot.session.working_since.is_some()
                    && record
                        .snapshot
                        .session
                        .agent_selection
                        .as_ref()
                        .is_some_and(|selection| selection.provider == *provider)
            })
            .count()
    }
}

impl SessionStoreState {
    fn publish_catalog_change(&mut self, change: SessionCatalogChange) {
        // A Workspace's Icon and Description ride the listing. A Worktree's
        // state moving moves nothing the listing is ordered by. A total
        // moving comes of an Activity that did move its Session's moment, but
        // the order is not read again for it, frequent as it is while a Turn
        // streams: a Workspace that streaming work moves ahead is listed so
        // at the next change that reads the order, as the work begins or
        // settles. Any other change may come of work that moved a Workspace
        // ahead of another among those the listing stands first — a Session
        // made, deleted, or working anew — so the order is read again, and
        // counts as a move only where it changed: work in a Workspace already
        // first moves nothing.
        let moved = match change {
            SessionCatalogChange::WorkspaceIconChanged { .. }
            | SessionCatalogChange::WorkspaceDescriptionChanged { .. } => true,
            SessionCatalogChange::UsageChanged { .. }
            | SessionCatalogChange::CheckoutStateChanged { .. }
            | SessionCatalogChange::BranchPullRequestChanged { .. }
            | SessionCatalogChange::LinkedIssuesChanged { .. }
            | SessionCatalogChange::LinkedPullRequestsChanged { .. } => false,
            _ => {
                let order = self.worked_order();
                let moved = order != self.worked_order;
                self.worked_order = order;
                moved
            }
        };
        if moved {
            self.registry_changed();
        }
        // A Worktree's reading moved, or a Turn that may have moved its
        // branch settled: observation may not have read it since, and reads
        // nothing at all while no client is there.
        let maybe_moved = match &change {
            SessionCatalogChange::CheckoutStateChanged {
                checkout_state: Some(reading),
                ..
            } => Some(CheckoutMove::Read(reading.clone())),
            SessionCatalogChange::StandingInputsChanged { session_id, inputs }
                if inputs
                    .latest_turn
                    .is_some_and(|turn| turn.status.is_terminal()) =>
            {
                self.sessions
                    .get(session_id)
                    .and_then(|record| record.snapshot.session.checkout.clone())
                    .map(CheckoutMove::TurnSettled)
            }
            _ => None,
        };
        if let SessionCatalogChange::StandingInputsChanged { session_id, inputs } = &change
            && inputs
                .latest_turn
                .is_some_and(|turn| turn.status.is_terminal())
        {
            self.follow_turn_settled(*session_id);
        }
        if let (Some(checkout), Some(moves)) = (maybe_moved, &self.checkout_moves)
            && moves.send(checkout).is_err()
        {
            self.checkout_moves = None;
        }
        self.catalog.publish(change);
    }

    /// Announces that what the Workspace listing reads of this store changed.
    fn registry_changed(&self) {
        self.registry_changes.changed();
    }

    fn next_timestamp(&mut self) -> SessionTimestamp {
        let current = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        let timestamp = SessionTimestamp(self.last_timestamp.map_or(current, |previous| {
            current.max(previous.0.saturating_add(1))
        }));
        self.last_timestamp = Some(timestamp);
        timestamp
    }

    /// `session_id` and each Session up the line that spawned it, nearest
    /// first, for as long as the store holds them: every walk up a tree reads
    /// the tree through this. The walk ends at a top-level Session, whose
    /// line ends there, or where the line reaches a Session the store does
    /// not hold — `session_id` itself included — as restoration's orphans do.
    /// A line that loops back on itself, as a restored cyclic component's
    /// does, ends once it has yielded as many Sessions as the store holds,
    /// which no line that ends can outrun, so the walk always ends without
    /// remembering where it has been. A caller that must tell a line that
    /// reached its top from one that broke off reads the parent of the last
    /// Session yielded.
    fn ancestors(&self, session_id: SessionId) -> Ancestors<'_> {
        Ancestors {
            sessions: &self.sessions,
            next: Some(session_id),
            remaining: self.sessions.len(),
        }
    }
}

/// The walk [`SessionStoreState::ancestors`] takes.
struct Ancestors<'a> {
    sessions: &'a HashMap<SessionId, Box<SessionRecord>>,
    next: Option<SessionId>,
    remaining: usize,
}

impl<'a> Iterator for Ancestors<'a> {
    type Item = (SessionId, &'a SessionRecord);

    fn next(&mut self) -> Option<Self::Item> {
        self.remaining = self.remaining.checked_sub(1)?;
        let session_id = self.next.take()?;
        let record = self.sessions.get(&session_id)?;
        self.next = record.snapshot.session.parent;
        Some((session_id, record))
    }
}
