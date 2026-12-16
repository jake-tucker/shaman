//! Remote brokered Subagents, as two Servers say them to each other
//! (ADR-0095): what the Server of a delegating Session asks of a Remote to
//! spawn a brokered Subagent there, send it more work, keep its inherited
//! Approval Posture current and follow it, and what that Remote answers. The
//! Subagent lives on the Remote as a Session of its own whose
//! [`RemoteParent`](crate::RemoteParent) names the Peer that owns it, and
//! only that Peer is answered on these routes.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    ActId, ActivityId, AgentSelection, ApprovalPosture, ExecutionDirectory, ModelId,
    QuestionnaireId, SessionId, SessionTimestamp, SubagentInterventions, SubagentTreeSnapshot,
    SubagentTreeUpdate, TurnId, Waiting, is_zero,
};

/// Where a Peer asks a Serving Server to spawn a brokered Subagent.
pub const BROKERED_SUBAGENTS_PATH: &str = "/v1/brokered-subagents";

/// Where the owning Peer reads how a remote brokered Subagent stands.
pub const BROKERED_READING_PATH: &str = "/v1/sessions/{session_id}/brokered-reading";

/// Where the owning Peer sends a remote brokered Subagent more work.
pub const BROKERED_DELEGATIONS_PATH: &str = "/v1/sessions/{session_id}/delegations";

/// Where the owning Peer keeps a remote brokered Subagent's inherited
/// Approval Posture current.
pub const REMOTE_PARENT_POSTURE_PATH: &str = "/v1/sessions/{session_id}/remote-parent-posture";

/// Where the owning Peer follows a remote brokered Subagent.
pub const BROKERED_EVENTS_PATH: &str = "/v1/sessions/{session_id}/brokered-events";

/// The event a `brokered-events` stream opens with.
pub const BROKERED_SUBAGENT_SNAPSHOT_EVENT: &str = "brokered_subagent_snapshot";

/// The event each change on a `brokered-events` stream after its snapshot
/// travels as.
pub const BROKERED_SUBAGENT_EVENT: &str = "brokered_subagent_event";

/// The Approval Posture a brokered Subagent inherits from the Session that
/// spawned it, as that Session's Server says it (ADR-0036): its effective
/// value and whether it was pinned, without how far that Server's own
/// delivery of it has got.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InheritedApprovalPosture {
    pub value: ApprovalPosture,
    pub pinned: bool,
}

/// How far the Agents above a remote brokered Subagent may change things on a
/// Forge through the Broker (ADR-0112), as their own Server reads it of the
/// whole tree: what the Subagent's Server holds it to beside its own Setting
/// and posture, the stricter of the two each time.
///
/// Said whole or not at all. A side older than it says nothing of it, which
/// reads as the least there is, part by part: nothing may be changed, and no
/// repository is one the tree may change. Reading works as it did.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpawnerForgeReach {
    /// Whether any of them may change nothing, by its posture.
    #[serde(default = "withheld")]
    pub read_only: bool,
    /// Whether every one of them may read GitHub: none may that is work for
    /// a Peer its own Server lets read nothing of GitHub (ADR-0114). Said
    /// only where it is not so.
    #[serde(default = "readable", skip_serializing_if = "is_readable")]
    pub reads: bool,
    /// What `broker.forgeWrites` holds them to, the strictest of every Server
    /// above.
    #[serde(default = "least_writes")]
    pub writes: crate::BrokerForgeWrites,
    /// The repositories the tree may change, as its top-level Session was
    /// pinned to them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<PinnedForgeRepository>,
}

const fn withheld() -> bool {
    true
}

const fn readable() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_readable(reads: &bool) -> bool {
    *reads
}

const fn least_writes() -> crate::BrokerForgeWrites {
    crate::BrokerForgeWrites::ReadOnly
}

impl Default for SpawnerForgeReach {
    fn default() -> Self {
        Self {
            read_only: withheld(),
            reads: readable(),
            writes: least_writes(),
            repositories: Vec::new(),
        }
    }
}

/// A repository on a Forge Host that a Session's Agents may change.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PinnedForgeRepository {
    pub host: String,
    /// `owner/name`, lower-cased.
    pub repository: String,
}

/// What `POST /v1/brokered-subagents` asks: a brokered Subagent to spawn on
/// the Serving Server, beneath a Session of the Peer asking.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpawnBrokeredSubagentRequest {
    /// The Subagent's Session, as the Peer chose it ahead of asking, so a
    /// retry of the same spawn finds the one already made.
    pub session_id: SessionId,
    /// The Session on the Peer whose Turn spawns it.
    pub parent_session_id: SessionId,
    /// The top-level Session heading that Session's tree on the Peer.
    pub root_session_id: SessionId,
    /// The name of the Agent delegating, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegator_name: Option<String>,
    /// How many Sessions stand above the Subagent in its tree on the Peer.
    pub ancestor_depth: u32,
    /// The deepest tree the Peer allows.
    pub origin_max_depth: u32,
    /// How many brokered Subagents the Peer allows to work at once in one
    /// tree.
    pub origin_max_concurrent: u32,
    pub selection: AgentSelection,
    /// Which kind of agent it is, as its row will name it.
    pub name: String,
    /// What it is asked to do, in a line.
    pub description: String,
    /// What it is asked to do, whole: its first Turn's input.
    pub delegation: String,
    /// Where it works, in the Serving Server's own path syntax: absolute, or
    /// beginning with `~`.
    pub directory: String,
    /// The Managed Worktree of `directory`'s Repository it works in, by the
    /// name the delegating Agent gave it, made, reused or recovered there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The Approval Posture the Subagent inherits, where its spawner has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_posture: Option<InheritedApprovalPosture>,
    /// How far the Sessions above it may change things on a Forge (added at
    /// protocol 145).
    #[serde(default)]
    pub spawner_forge: SpawnerForgeReach,
}

/// What `POST /v1/brokered-subagents` answers: the Subagent spawned, its
/// first Turn, and where it works.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpawnBrokeredSubagentResponse {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    /// The Managed Worktree it works in, where the spawn named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<SpawnedWorktree>,
    /// The presented root of the Workspace it works in.
    pub workspace_path: PathBuf,
    /// The Icon Catalog name of that Workspace's Icon, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_icon: Option<String>,
    pub execution_directory: ExecutionDirectory,
}

/// The Managed Worktree a brokered Subagent was spawned into.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpawnedWorktree {
    /// The name the spawn gave it.
    pub name: String,
    /// Its root.
    pub directory: PathBuf,
    /// The branch checked out there.
    pub branch: String,
    pub outcome: WorktreeOutcome,
    /// What its Repository would have had run as it was made and was not, its
    /// `post-checkout` hook above all, each in words: the Agent that asked for
    /// it is held to a sandbox or to asking, and could have written it (added
    /// at protocol 145).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_run: Vec<String>,
}

/// What a spawn found for the Managed Worktree it named.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WorktreeOutcome {
    /// Nothing held the name, so a new Managed Worktree was made.
    Created,
    /// A Worktree stood there already, and is reused as it stands.
    Reused,
    /// Its branch survived without it, and it was recovered there.
    Recovered,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// How a remote brokered Subagent's work stands.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum BrokeredSubagentStatus {
    Working,
    Completed,
    Failed,
    Stopped,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What of a remote brokered Subagent's work runs on.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokeredStillRunning {
    /// Subagents it delegated to that are still working.
    #[serde(default)]
    pub subagents: usize,
    /// Its Watches still live.
    #[serde(default)]
    pub watches: usize,
    /// Delegations queued for its current work to end.
    #[serde(default)]
    pub queued_delegations: usize,
    /// Whether a Continuation of its work is owed.
    #[serde(default)]
    pub continuation: bool,
}

/// Evidence from an open turn, limited to the owning peer (ADR-0126).
/// Timestamps stay fixed across repeated readings and reconnects.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokeredProgress {
    pub turn_id: TurnId,
    pub started_at: SessionTimestamp,
    pub last_output_at: Option<SessionTimestamp>,
    pub waiting: bool,
    pub activity: Option<String>,
    pub command: Option<String>,
    pub command_started_at: Option<SessionTimestamp>,
    pub output: Option<String>,
}

/// What `GET /v1/sessions/{session_id}/brokered-reading` answers: how a
/// remote brokered Subagent stands, what it last wrote, and what its entry in
/// its spawner's tree says of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokeredSubagentReading {
    /// Absent for older peers and when no turn is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Box<BrokeredProgress>>,
    pub status: BrokeredSubagentStatus,
    /// How long its latest stretch of work took, where it settled and that
    /// is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The final Message of its latest stretch, where it wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What its latest stretch failed with, where it failed and said why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub still_running: BrokeredStillRunning,
    /// Whether another Report of its work is owed.
    #[serde(default)]
    pub owes_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelId>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_since: Option<SessionTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitoring_since: Option<SessionTimestamp>,
    #[serde(default)]
    pub needs_intervention: bool,
    #[serde(default, skip_serializing_if = "Waiting::is_empty")]
    pub waiting: Waiting,
    /// Delegations queued for its current work to end, as its tree entry
    /// says it: the same count as `still_running`'s.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queued_delegations: usize,
    /// The presented root of the Workspace it works in.
    pub workspace_path: PathBuf,
    /// The Icon Catalog name of that Workspace's Icon, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_icon: Option<String>,
}

/// How a Delegation sent a brokered Subagent at work reaches it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum BrokeredDelegationDelivery {
    /// Into the work it is doing now, where its Provider takes a steer.
    #[default]
    Steer,
    /// After the work it is doing now ends, as a Turn of its own.
    Queue,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What `POST /v1/sessions/{session_id}/delegations` asks: more work for a
/// remote brokered Subagent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SendBrokeredDelegationRequest {
    /// The Delegation, as the Peer named it ahead of asking, so a retry of
    /// the same one is not delivered twice.
    pub act_id: ActId,
    /// The Session on the Peer delegating.
    pub delegator_session_id: SessionId,
    /// The name of the Agent delegating, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegator_name: Option<String>,
    pub message: String,
    /// How many brokered Subagents the Peer allows to work at once in one
    /// tree, as it stands now.
    pub origin_max_concurrent: u32,
    #[serde(default)]
    pub delivery: BrokeredDelegationDelivery,
    /// The Approval Posture the Subagent inherits now, where its spawner has
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_posture: Option<InheritedApprovalPosture>,
    /// How far the Sessions above it may change things on a Forge now (added
    /// at protocol 145).
    #[serde(default)]
    pub spawner_forge: SpawnerForgeReach,
}

/// How a Delegation reached a remote brokered Subagent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum BrokeredDelegationOutcome {
    /// Into the work it was doing.
    Steered,
    /// As a new Turn, it being idle.
    Resumed,
    /// Queued for the work it is doing to end.
    Queued,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What `POST /v1/sessions/{session_id}/delegations` answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SendBrokeredDelegationResponse {
    pub delivered: BrokeredDelegationOutcome,
    /// The Turn the Delegation went into, and `None` where it was queued:
    /// [`BrokeredSubagentEvent::DelegationStarted`] names that Turn once it
    /// begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
}

/// What `PUT /v1/sessions/{session_id}/remote-parent-posture` asks: the
/// Approval Posture a remote brokered Subagent inherits now, which its
/// Serving Server applies to it and everything beneath it there.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateRemoteParentPostureRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_posture: Option<InheritedApprovalPosture>,
    /// How far the Sessions above it may change things on a Forge now (added
    /// at protocol 145).
    #[serde(default)]
    pub spawner_forge: SpawnerForgeReach,
}

/// What `GET /v1/sessions/{session_id}/brokered-events` asks: the events
/// after `after_seq` to replay, where the follower heard any before.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokeredEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

/// What a `brokered-events` stream opens with: how the remote brokered
/// Subagent stands, its tree there, what waits on the user in it, and the
/// events past the follower's `after_seq` it still holds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BrokeredSubagentSnapshotEvent {
    /// The sequence number of the latest event so far.
    pub seq: u64,
    pub reading: BrokeredSubagentReading,
    /// The tree the Subagent heads on its Serving Server.
    pub tree: SubagentTreeSnapshot,
    #[serde(default)]
    pub interventions: Vec<SubagentInterventions>,
    #[serde(default)]
    pub buffered_events: Vec<SequencedBrokeredEvent>,
}

/// One event of a `brokered-events` stream, and its place in it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SequencedBrokeredEvent {
    /// The event's identity on its Subagent's stream: each event is stamped
    /// once, later than every one before it, and an event replayed past a
    /// follower's `after_seq` carries the number it was first told with. A
    /// follower takes each `seq` once and passes over one it holds already,
    /// whatever `turn_id` it names, since several events — a Report standing
    /// alone for dropped Delegations, or one saying nothing more is owed of
    /// the work — name the Turn an earlier Report already told of. Numbers
    /// rise across a restart of the Serving Server, which keeps nothing it
    /// told before it.
    pub seq: u64,
    pub event: BrokeredSubagentEvent,
}

/// How the stretch of work a remote Subagent Report tells of settled.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SubagentReportOutcome {
    Completed,
    Failed,
    Stopped,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Which stretch of the work a Delegation set going a remote Subagent Report
/// tells of.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SubagentStretch {
    /// The Turn the Delegation began.
    Delegated,
    /// A Continuation of the work it set going.
    Continuation,
    /// No stretch at all: Delegations the delegating Agent queued behind its
    /// work that were dropped before any began, which a Report standing
    /// alone tells, so the Agent waiting on them is not left waiting.
    Unbegun,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What of the work a Delegation set going a settled stretch left running.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LeftRunning {
    /// What each Watch still live is doing, in its Provider's own words.
    #[serde(default)]
    pub watches: Vec<String>,
    /// The names of the Subagents it delegated to that are still working.
    #[serde(default)]
    pub subagents: Vec<String>,
    /// Whether it asked for a Move of its own Session.
    #[serde(default)]
    pub moving: bool,
    /// How many Delegations wait queued to begin next.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queued_delegations: usize,
}

/// How the last of the work an Agent set going ended, leaving nothing more
/// owed of it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WorkEnding {
    WatchesWokeNoOne,
    WatchesSettledWithinAnotherTurn,
    SubagentsWakeNoOne,
    SubagentsReportedWithinAnotherTurn,
    MoveWakesNoOne,
    MoveTakenWithinAnotherTurn,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// One change to a remote brokered Subagent its owning Peer follows.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokeredSubagentEvent {
    /// The tree it heads on its Serving Server changed.
    TreeChanged { update: SubagentTreeUpdate },
    /// How it stands changed, carried whole.
    ReadingChanged { reading: BrokeredSubagentReading },
    /// What waits on the user in its tree changed, carried whole.
    InterventionsChanged {
        interventions: Vec<SubagentInterventions>,
    },
    /// A queued Delegation began its Turn.
    DelegationStarted { act_id: ActId, turn_id: TurnId },
    /// A stretch of its work settled: the Turn `turn_id` names, or — for a
    /// Report standing alone for Delegations dropped before any began
    /// ([`SubagentStretch::Unbegun`]) — no stretch at all, `turn_id` naming
    /// the Subagent's latest Turn as the Report was raised.
    SubagentReport {
        turn_id: TurnId,
        outcome: SubagentReportOutcome,
        stretch: SubagentStretch,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excerpt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default)]
        left_running: LeftRunning,
        #[serde(default, skip_serializing_if = "is_zero")]
        dropped_queued_delegations: usize,
    },
    /// Nothing more is owed of the work its stretches left running,
    /// `turn_id` naming its latest Turn as that was found.
    SubagentWorkEnded { turn_id: TurnId, ending: WorkEnding },
    /// A Questionnaire was asked somewhere in its tree there.
    QuestionnaireOwed {
        activity_id: ActivityId,
        /// The Questionnaire asked, which an Answer to it names; absent from
        /// a Serving Server that does not say it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        questionnaire_id: Option<QuestionnaireId>,
        asking_session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asking_name: Option<String>,
        question_summary: String,
    },
    /// An event of a kind this build was built without, from a Server newer
    /// than it (ADR-0078), passed over. No Server sends one of its own.
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_delegation_answers_without_a_turn() {
        let answer: SendBrokeredDelegationResponse =
            serde_json::from_str(r#"{"delivered":"queued"}"#).expect("a queued answer reads");
        assert_eq!(answer.delivered, BrokeredDelegationOutcome::Queued);
        assert_eq!(answer.turn_id, None);
    }

    #[test]
    fn a_delegation_asked_without_a_delivery_steers() {
        let asked: SendBrokeredDelegationRequest = serde_json::from_value(serde_json::json!({
            "act_id": ActId::new(),
            "delegator_session_id": SessionId::new(),
            "message": "carry on",
            "origin_max_concurrent": 10,
        }))
        .expect("a delegation reads");
        assert_eq!(asked.delivery, BrokeredDelegationDelivery::Steer);
    }

    #[test]
    fn an_event_of_a_kind_this_build_does_not_know_is_passed_over() {
        let event: BrokeredSubagentEvent =
            serde_json::from_str(r#"{"type":"something_newer","detail":1}"#)
                .expect("an unknown event reads");
        assert_eq!(event, BrokeredSubagentEvent::Unknown);
    }
}
