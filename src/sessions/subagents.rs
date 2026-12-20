//! Opening a Subagent's child Session — the one Session creation a Prompt does
//! not drive, whichever route spawned the Subagent — beginning each later Turn
//! a resume of the Subagent begins in it, each opened by the Delegation that
//! began it, adding each Delegation that steers a Turn still working, and
//! finding the Session a resume continues by the identity its Provider stored
//! with it at the spawn.

use std::collections::{HashMap, HashSet};

use anyhow::anyhow;
use tokio::sync::broadcast;

use crate::ansi::NormalizedText;
use crate::protocol::{
    Activity, ActivityId, ActivityStatus, AgentSelection, Delegator, Message, MessageId,
    MessageRole, MessageStatus, ModelAvailability, PromptOrder, ProviderId, RemoteParent, Session,
    SessionApprovalPosture, SessionChange, SessionId, SessionRevision, SessionSnapshot,
    SessionStandingInputs, SessionStatus, SessionSummary, TranscriptItem, Turn, TurnId, TurnStatus,
};
use crate::provider::ProviderSubagentId;
use crate::storage::{StorageSink, StoredSubagentIdentity};

use super::{
    SESSION_UPDATE_CAPACITY, SessionRecord, SessionStore, SessionStoreState,
    projection::active_turn_id,
    settlement::{OpenInterventions, TrailingCommandOutput, settle_in_flight_changes},
};

/// The child Session a spawn opened, named by what orchestration needs to
/// route the Subagent's stream: the Session itself, and the prompt-less Turn
/// its attributed events land in.
pub(crate) struct SpawnedSubagentSession {
    pub(crate) session_id: SessionId,
    pub(crate) turn_id: TurnId,
}

/// A Delegation delivered to a Subagent after its spawn — the one opening a
/// resume's Turn, or a steer into the Turn it works in: what the delegating
/// Agent asked, already normalized and capped the way an Agent Message's
/// content is, and the Session whose Agent sent it — the Subagent's parent,
/// or a sibling Subagent's.
pub(crate) struct DeliveredDelegation {
    pub(crate) delegating_session: SessionId,
    pub(crate) text: NormalizedText,
}

/// A Subagent the store holds by the identity its Provider gave it: its own
/// Session, the Session that spawned it — its place in the tree — and the
/// name its spawn's row carries, which every later row of it repeats.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoredSubagent {
    pub(crate) subagent_id: ProviderSubagentId,
    pub(crate) session_id: SessionId,
    pub(crate) spawner: SessionId,
    pub(crate) name: String,
}

impl SessionStore {
    /// Creates the child Session a Subagent runs in: parented to its spawner,
    /// titled from the spawn description — never an Errand — and opened with
    /// the one prompt-less Turn its attributed events land in. The spawn's
    /// Delegation, where the Provider reported its text, opens that Turn as a
    /// Message from the spawner's Agent, ahead of anything the Subagent does.
    /// The Provider's own identity for the Subagent is stored with it, so a
    /// resume naming it after a restart still finds this Session (ADR 0031).
    /// The child joins no listing and rides no catalog stream, so nothing is
    /// announced; it is reachable only through the row its spawner's
    /// Transcript shows.
    pub(crate) fn create_subagent(
        &self,
        parent_id: SessionId,
        identity: StoredSubagentIdentity,
        name: &str,
        description: &str,
        delegation: Option<NormalizedText>,
    ) -> anyhow::Result<SpawnedSubagentSession> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let parent = state
            .sessions
            .get(&parent_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        let approval_posture = parent.snapshot.session.approval_posture.clone();
        Ok(state.open_child_session(
            &self.storage,
            parent_id,
            ChildSession {
                title: subagent_title(name, description),
                selection: None,
                approval_posture,
                delegation,
                route: SubagentRoute::Native(identity),
                location: None,
            },
        ))
    }

    /// Begins the next Turn in a Subagent's existing Session, for a resume:
    /// the counterpart of [`Self::create_subagent`], which opened its first.
    /// The Session holds the agent's whole conversation, so the resumed work
    /// is a Turn of its own there rather than a Subagent of its own, and the
    /// Session keeps the Title its spawn gave it. Like the spawn's, the Turn
    /// begins without a Prompt, and without an Agent until the Provider
    /// reports the Model running this stretch. The resume's Delegation, where
    /// the Provider reported its text, opens the Turn in the same commit, so
    /// it stands ahead of anything the resumed Subagent does.
    ///
    /// A Turn still open in the Session — a Continuation the Subagent's own
    /// work began — Settles first, as worked: a Delegation delivered to begin
    /// a Turn settles such a Continuation rather than steering it, as a
    /// Prompt does (CONTEXT.md: Continuation). Both land in one commit, so no
    /// reader sees the Session between them.
    pub(crate) fn begin_subagent_turn(
        &self,
        session_id: SessionId,
        delegation: Option<DeliveredDelegation>,
    ) -> anyhow::Result<TurnId> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .begin_subagent_turn(&self.storage, session_id, delegation)
    }

    /// Adds a steer to the Turn a Subagent is working in (ADR 0032): the
    /// Delegation stands as a Message from the delegating Agent after
    /// everything the Subagent did before it received it, and begins no Turn.
    /// The Delegation that began the Turn, where the Provider reported it only
    /// after the spawn or resume that began it, is added the same way, and so
    /// stands at the Turn's head, nothing having landed before it. A Turn
    /// that has Settled accepts no further Delegation, since a steer is only
    /// ever delivered into work still going.
    pub(crate) fn deliver_delegation(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        delegation: DeliveredDelegation,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        if !record.snapshot.session.is_subagent() {
            return Err(anyhow!(
                "Only a Subagent's Session is steered by a Delegation"
            ));
        }
        if active_turn_id(&record.snapshot)? != Some(turn_id) {
            return Err(anyhow!(
                "A steer is delivered only into the Turn still working"
            ));
        }
        let message = delegation_message(
            turn_id,
            state.delegator_of(delegation.delegating_session),
            delegation.text,
        );
        state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::MessageAdded { message }],
        )?;
        Ok(())
    }

    /// Every Subagent riding the Provider actor `owner` owns whose Session the
    /// store holds by an identity `provider` minted, nearest the top first.
    /// This is what a Provider connection that resumes its conversation —
    /// after a restart above all — relearns its Subagents from: the identities
    /// are the connection's own, and the connection belongs to the Session
    /// that owns its actor, so no identity here can resolve into another tree,
    /// nor below a Subagent with an actor of its own, whose connection minted
    /// the identities beneath it.
    pub(crate) fn stored_subagents(
        &self,
        owner: SessionId,
        provider: &ProviderId,
    ) -> Vec<StoredSubagent> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .identified_subagents(owner, provider)
            .into_iter()
            .map(|subagent| StoredSubagent {
                subagent_id: subagent.subagent_id.clone(),
                session_id: subagent.session_id,
                spawner: subagent.spawner,
                // The name the spawn's row carries in the spawner's Transcript.
                name: delegator(&state.sessions, subagent.session_id)
                    .name
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// Whether a native Subagent riding the Provider actor `owner` owns is at
    /// work, at any depth.
    pub(crate) fn has_native_subagent_at_work(&self, owner: SessionId) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .actor_subtree(owner)
            .into_iter()
            .skip(1)
            .filter_map(|riding| state.sessions.get(&riding))
            .any(|record| record.snapshot.session.status != SessionStatus::Idle)
    }

    /// The Session of the native Subagent that `owner`'s Provider connection
    /// knows by `subagent_id`, `owner` being the Session a Broker token names:
    /// a Subagent riding the Provider actor `owner` owns, at any depth, held
    /// by that identity as `owner`'s own Provider minted it. An identity is
    /// its connection's alone, so none resolves into another tree, nor
    /// beneath a Subagent with an actor of its own; one the connection named
    /// twice finds the Subagent a resume after a restart would (see
    /// [`Self::stored_subagents`]). `None` for an identity nothing riding the
    /// actor carries — `owner` itself is known by none — and for an `owner`
    /// that selected no Provider, as a native Subagent's Session never does.
    pub(crate) fn native_subagent_riding(
        &self,
        owner: SessionId,
        subagent_id: &ProviderSubagentId,
    ) -> Option<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let provider = &state
            .sessions
            .get(&owner)?
            .snapshot
            .session
            .agent_selection
            .as_ref()?
            .provider;
        state
            .identified_subagents(owner, provider)
            .into_iter()
            .find(|subagent| subagent.subagent_id == subagent_id)
            .map(|subagent| subagent.session_id)
    }
}

/// A native Subagent the store holds by the identity its Provider gave it,
/// read where the store holds it: its own Session, the Session that spawned
/// it, and that identity.
struct IdentifiedSubagent<'a> {
    session_id: SessionId,
    spawner: SessionId,
    subagent_id: &'a ProviderSubagentId,
}

impl SessionStoreState {
    /// Every Subagent riding the Provider actor `owner` owns whose Session the
    /// store holds by an identity `provider` minted: nearest the top first,
    /// and each Session's children in spawn order, so an identity a Provider
    /// ever named twice is met first where it was first carried. The walk
    /// passes into no Subagent with an actor of its own, whose Provider
    /// connection — not `owner`'s — minted the identities beneath it.
    fn identified_subagents(
        &self,
        owner: SessionId,
        provider: &ProviderId,
    ) -> Vec<IdentifiedSubagent<'_>> {
        let mut tree = vec![owner];
        let mut identified = Vec::new();
        let mut visit = 0;
        while visit < tree.len() {
            let spawner = tree[visit];
            visit += 1;
            let mut children = self
                .sessions
                .iter()
                .filter(|(_, record)| {
                    record.snapshot.session.parent == Some(spawner) && !record.owns_provider_actor()
                })
                .map(|(child_id, record)| (*child_id, record))
                .collect::<Vec<_>>();
            children.sort_by_key(|(child_id, record)| {
                (record.summary.created_at, child_id.to_string())
            });
            for (child_id, record) in children {
                tree.push(child_id);
                if let Some(identity) = record
                    .subagent_identity
                    .as_ref()
                    .filter(|identity| identity.provider == *provider)
                {
                    identified.push(IdentifiedSubagent {
                        session_id: child_id,
                        spawner,
                        subagent_id: &identity.subagent_id,
                    });
                }
            }
        }
        identified
    }
}

/// Which route spawned a Subagent (CONTEXT.md: Subagent), with what that
/// route fixes about its Session for good.
pub(super) enum SubagentRoute {
    /// Its spawner's own Provider spawned it, over the spawner's Provider
    /// actor, and named it by this identity.
    Native(StoredSubagentIdentity),
    /// Shaman spawned it through the Broker, on a Provider actor of its own
    /// (ADR 0035). The Session id is its identity.
    Brokered,
}

/// What opening a Subagent's child Session takes beyond its spawner.
pub(super) struct ChildSession {
    pub(super) title: String,
    /// The Agent Selection it runs under, where its spawn chose one: a
    /// brokered Subagent's. A native Subagent's Model is known only once its
    /// Provider confirms one, so its Session selects nothing.
    pub(super) selection: Option<AgentSelection>,
    pub(super) approval_posture: Option<SessionApprovalPosture>,
    pub(super) delegation: Option<NormalizedText>,
    pub(super) route: SubagentRoute,
    /// Where it begins, where not where its parent works: a brokered
    /// Subagent's, in the Worktree its delegating Agent named for it.
    pub(super) location: Option<super::brokered::BrokeredLocation>,
}

/// What a Subagent's Session is opened beneath: a Session held here, or —
/// for a remote brokered Subagent a Peer spawned here — the Session on that
/// Peer it names (ADR-0095).
pub(super) enum SpawnedUnder {
    Local(SessionId),
    Peer(RemoteParent),
}

/// The row a stretch of a native Subagent's work stands as in the Turn that
/// delegated it, as the stretch opens — a spawn's or a resume's: working,
/// leading into the Subagent's own Session, and saying no Model until its
/// Provider confirms one and no duration until the stretch settles.
pub(crate) fn opening_subagent_row(
    turn_id: TurnId,
    name: String,
    description: String,
    session_id: SessionId,
) -> Activity {
    opening_row(turn_id, name, description, session_id, false, None)
}

/// The row a stretch of a brokered Subagent's work opens as: a native one's
/// in every way but the route it names, which is what lets a client offer its
/// stop whatever the delegating Agent's Provider allows (ADR 0035).
///
/// `workspace_path` names the Workspace the Subagent works in where that is
/// not where its delegating Agent works as the row stands.
pub(super) fn opening_brokered_subagent_row(
    turn_id: TurnId,
    name: String,
    description: String,
    session_id: SessionId,
    workspace_path: Option<std::path::PathBuf>,
) -> Activity {
    opening_row(turn_id, name, description, session_id, true, workspace_path)
}

fn opening_row(
    turn_id: TurnId,
    name: String,
    description: String,
    session_id: SessionId,
    brokered: bool,
    workspace_path: Option<std::path::PathBuf>,
) -> Activity {
    Activity::Subagent {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Active,
        name,
        description,
        model: None,
        session_id,
        brokered,
        duration_ms: None,
        delegated_at: None,
        origin: None,
        origin_fingerprint: None,
        workspace_path,
    }
}

/// A Session's stretches of work, oldest first: its Turns, less each
/// Continuation begun only to hold a Subagent's row — for a spawn or a resume
/// delegated after the Turn its delegating Agent worked in had settled (ADR
/// 0033, 0035). Such a Continuation is begun by no Prompt, settled at once,
/// and holds nothing but that row: its Agent did no work in it, so
/// whatever reads how a Subagent's work stands — its Marker and time in the
/// Subagent tree, what `read_subagent` answers — passes over it, as anything
/// that reports a stretch settling must.
pub(super) fn stretches_of_work(snapshot: &SessionSnapshot) -> Vec<&Turn> {
    let holding = snapshot
        .activities
        .iter()
        .filter(|activity| matches!(activity, Activity::Subagent { .. }))
        .filter_map(Activity::turn_id)
        .collect::<HashSet<_>>();
    if holding.is_empty() {
        return snapshot.turns.iter().collect();
    }
    let worked = snapshot
        .messages
        .iter()
        .map(|message| message.turn_id)
        .chain(
            snapshot
                .activities
                .iter()
                .filter(|activity| !matches!(activity, Activity::Subagent { .. }))
                .filter_map(Activity::turn_id),
        )
        .collect::<HashSet<_>>();
    snapshot
        .turns
        .iter()
        .filter(|turn| {
            let only_holds_rows = turn.is_continuation()
                && turn.status.is_terminal()
                && holding.contains(&turn.id)
                && !worked.contains(&turn.id);
            !only_holds_rows
        })
        .collect()
}

/// A Subagent's Title: what its spawn described it doing, or its name where
/// the spawn described nothing.
pub(super) fn subagent_title(name: &str, description: &str) -> String {
    match description.trim() {
        "" => name.trim().to_owned(),
        described => described.to_owned(),
    }
}

impl SessionStoreState {
    /// Begins the next Turn in a Subagent's existing Session for a resume,
    /// under the store lock the caller holds: see
    /// [`SessionStore::begin_subagent_turn`].
    pub(super) fn begin_subagent_turn(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        delegation: Option<DeliveredDelegation>,
    ) -> anyhow::Result<TurnId> {
        let record = self
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        if !record.snapshot.session.is_subagent() {
            return Err(anyhow!(
                "Only a Subagent's Session begins a Turn on a resume"
            ));
        }
        let mut changes = Vec::new();
        if let Some(open) = active_turn_id(&record.snapshot)? {
            changes.extend(settle_in_flight_changes(
                &record.snapshot,
                open,
                TurnStatus::Completed,
                TrailingCommandOutput::new(),
                OpenInterventions::TurnEnded,
            ));
            changes.push(SessionChange::TurnStatusChanged {
                turn_id: open,
                status: TurnStatus::Completed,
                settled_at: None,
            });
        }
        // Carry the Agent that ran the Subagent's latest Turn so the Session's
        // Model, Context Fill, and recorded Context Breakdown stand across the
        // resume; a later TurnAgentChanged / SubagentAgentChanged still clears
        // them if the Turn actually runs under a different Model.
        let turn = Turn::unprompted(
            record
                .snapshot
                .turns
                .last()
                .and_then(|turn| turn.agent.clone()),
        );
        let turn_id = turn.id;
        changes.push(SessionChange::TurnAdded { turn });
        if let Some(delegation) = delegation {
            changes.push(SessionChange::MessageAdded {
                message: delegation_message(
                    turn_id,
                    self.delegator_of(delegation.delegating_session),
                    delegation.text,
                ),
            });
        }
        self.commit(storage, session_id, changes)?;
        Ok(turn_id)
    }

    /// Opens a Subagent's child Session under `parent_id`, which the caller
    /// has found held: parented to it, in its Execution Directory, Workspace
    /// and checkout, and opened with the one prompt-less Turn the Subagent's
    /// first stretch of work runs in — headed by the spawn's Delegation, where
    /// there is one, as a Message from the parent's Agent. The child joins no
    /// listing and rides no catalog stream, so nothing is announced; it is
    /// reachable only through the row its spawner's Transcript shows, which
    /// the caller adds.
    pub(super) fn open_child_session(
        &mut self,
        storage: &StorageSink,
        parent_id: SessionId,
        child: ChildSession,
    ) -> SpawnedSubagentSession {
        self.open_subagent_session(
            storage,
            SessionId::new(),
            SpawnedUnder::Local(parent_id),
            child,
        )
    }

    /// Opens a Subagent's Session `session_id` beneath `under`: a Session
    /// held here, as [`Self::open_child_session`] opens one, or a Session on
    /// the Peer owning it, whose own Session here heads a tree of its own
    /// (ADR-0095). A peer-owned one works where its spawn named, since no
    /// parent of its works here.
    pub(super) fn open_subagent_session(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        under: SpawnedUnder,
        child: ChildSession,
    ) -> SpawnedSubagentSession {
        let turn_id = TurnId::new();
        let timestamp = self.next_timestamp();
        let (parent, remote_parent, delegator) = match under {
            SpawnedUnder::Local(parent_id) => {
                (Some(parent_id), None, delegator(&self.sessions, parent_id))
            }
            SpawnedUnder::Peer(remote_parent) => {
                let delegator = Delegator {
                    session_id: remote_parent.parent_session_id,
                    name: remote_parent.delegator_name.clone(),
                };
                (None, Some(remote_parent), delegator)
            }
        };
        let parent_session = parent.map(|parent_id| {
            &self
                .sessions
                .get(&parent_id)
                .expect("the caller found the parent held under the store lock")
                .snapshot
                .session
        });
        let delegation = child
            .delegation
            .map(|text| delegation_message(turn_id, delegator, text));
        let transcript = delegation
            .iter()
            .map(|message| TranscriptItem::Message {
                message_id: message.id,
            })
            .collect();
        // A Subagent works where its parent does, unless its spawn named
        // somewhere of its own.
        let (execution_directory, workspace, checkout) = match (child.location, parent_session) {
            (Some(location), _) => (
                location.execution_directory,
                location.workspace,
                location.checkout,
            ),
            (None, Some(parent_session)) => (
                parent_session.execution_directory.clone(),
                parent_session.workspace.clone(),
                parent_session.checkout.clone(),
            ),
            (None, None) => unreachable!("a peer-owned Subagent's spawn names where it works"),
        };
        let parent_availability = parent_session.map_or(ModelAvailability::Available, |parent| {
            parent.agent_selection_availability
        });
        let snapshot = SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: child.title.clone(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout,
                context_fill: None,
                prompt_cache: None,
                id: session_id,
                execution_directory,
                workspace,
                // A selection a brokered spawn chose was checked against the
                // Model Catalog as it spawned; a native Subagent's Session
                // selects nothing and reads as its parent's does.
                agent_selection_availability: if child.selection.is_some() {
                    ModelAvailability::Available
                } else {
                    parent_availability
                },
                agent_selection: child.selection,
                approval_posture: child.approval_posture,
                status: SessionStatus::Active,
                working_since: Some(timestamp),
                monitoring_since: None,
                parent,
                remote_parent,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: vec![Turn {
                id: turn_id,
                // Stamped here rather than by a commit, because the spawn is
                // the child's creation and no commit delivers its Turn.
                started_at: Some(timestamp),
                ..Turn::unprompted(None)
            }],
            messages: delegation.into_iter().collect(),
            activities: Vec::new(),
            transcript,
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: crate::protocol::SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            attachments: Vec::new(),
            queued_delegations: 0,
        };
        let summary = SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: snapshot.session.clone(),
            title: child.title,
            title_pending: false,
            // A child is titled from its spawn alone: no Errand derives it a
            // Title, so no Icon ever arrives beside one.
            icon: None,
            settled_at: None,
            standing_inputs: SessionStandingInputs::from_turns(&snapshot.turns),
            total_usage: snapshot.total_usage(),
            own_cost: snapshot.own_cost,
            created_at: timestamp,
            updated_at: timestamp,
        };
        let (subagent_identity, brokered) = match child.route {
            SubagentRoute::Native(identity) => (Some(identity), false),
            SubagentRoute::Brokered => (None, true),
        };
        let (updates, _) = broadcast::channel(SESSION_UPDATE_CAPACITY);
        self.sessions.insert(
            session_id,
            SessionRecord {
                context_fill_order: None,
                context_breakdown_order: None,
                context_breakdown: super::HeldContextBreakdown::Absent,
                prompt_cache_write: None,
                unstaged_declarations: Vec::new(),
                lapse_rates: None,
                snapshot,
                file_diffs: HashMap::new(),
                summary,
                updates,
                next_prompt_order: PromptOrder(1),
                steer_targets: HashMap::new(),
                carried_steers: None,
                steered_since: HashMap::new(),
                turn_start_admissions: Default::default(),
                selection_operations: HashMap::new(),
                viewed_operations: Default::default(),
                selection_retry_prompt: None,
                resume_states: HashMap::new(),
                subagent_identity,
                brokered,
                watches: HashMap::new(),
                subagent_waits: Vec::new(),
                visual_preview_progress: Vec::new(),
                work_interrupted_at: None,
                stopped_by_ancestor: None,
                held_reports: Default::default(),
                issue_context: None,
                moved_from: None,
                heard_peers: Default::default(),
                pull_request_context: None,
                server_watches: Default::default(),
                pull_request_closings: Vec::new(),
                // Storage has never held it, so its first save writes it
                // whole, with what its spawn fixed about it.
                unsaved: crate::storage::Unsaved::created(),
                used_at: std::time::Instant::now(),
                sidekick_work: Default::default(),
                sidekick_prompts: Vec::new(),
                delegated_work: Default::default(),
                queued_delegations: Default::default(),
            },
        );
        // A spawn constructs its first turn directly. Supervise even a
        // provider that produces no events at all after startup.
        if brokered {
            self.hold_delegations(session_id, &[]);
            self.observe_brokered_turn(session_id, &[], timestamp);
        }
        // The child begins working the moment it exists, which the listed
        // root's Working reading has to carry. Its total is derived on the
        // same terms, so both readings above it are answered from the same
        // subtree — a child that has consumed nothing yet moves neither.
        self.reconcile_liveness(storage, session_id);
        self.reconcile_usage(storage, session_id);
        SpawnedSubagentSession {
            session_id,
            turn_id,
        }
    }
}

/// Names the Agent of `session_id` the way a Delegation it sent names it: by
/// its Session, and — when that is a Subagent's — by the name the Subagent's
/// rows carry in its spawner's Transcript.
pub(super) fn delegator(
    sessions: &HashMap<SessionId, SessionRecord>,
    session_id: SessionId,
) -> Delegator {
    let name = sessions
        .get(&session_id)
        .and_then(|record| record.snapshot.session.parent)
        .and_then(|spawner| sessions.get(&spawner))
        .and_then(|spawner| {
            spawner
                .snapshot
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::Subagent {
                        session_id: child,
                        name,
                        ..
                    } if *child == session_id => Some(name.clone()),
                    _ => None,
                })
        });
    Delegator { session_id, name }
}

/// The Message a Delegation stands as in the Turn it opens or steers. It
/// arrives whole, so it is complete from the start.
pub(super) fn delegation_message(
    turn_id: TurnId,
    delegator: Delegator,
    text: NormalizedText,
) -> Message {
    Message {
        id: MessageId::new(),
        turn_id,
        role: MessageRole::Delegation(delegator),
        status: MessageStatus::Completed,
        content: text.content,
        model: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        pictures: Vec::new(),
        truncated: text.truncated,
        author: None,
    }
}

#[cfg(test)]
mod tests {
    use crate::protocol::{AgentSelection, ModelId, ProviderId, SessionId};
    use crate::provider::ProviderSubagentId;
    use crate::sessions::{SessionStore, restoration_tests::persisted};
    use crate::storage::{
        PersistedSession, RestoredSessions, StorageRepository, StorageWriter,
        StoredSubagentIdentity,
    };

    /// A store holding `readable` as the process that restored them would,
    /// with its writer so the test can stop it.
    async fn restored(
        directory: &std::path::Path,
        readable: Vec<PersistedSession>,
    ) -> (SessionStore, StorageWriter) {
        let repository = StorageRepository::open(directory).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(
            RestoredSessions {
                readable,
                ..Default::default()
            },
            sink,
            Vec::new(),
            Default::default(),
        );
        (store, writer)
    }

    /// A Session that owns a Provider actor on `provider` — a top-level
    /// Session with no `parent`, or a brokered Subagent's beneath one — as
    /// the Session a Broker token names always does.
    fn owning(
        workspace: &std::path::Path,
        parent: Option<SessionId>,
        provider: &str,
    ) -> PersistedSession {
        let mut session = PersistedSession {
            brokered: parent.is_some(),
            ..persisted(workspace, parent)
        };
        let selection = Some(AgentSelection {
            provider: ProviderId::new(provider),
            model: ModelId::new("model"),
            options: Vec::new(),
        });
        session.snapshot.session.agent_selection = selection.clone();
        session.summary.session.agent_selection = selection;
        session
    }

    /// A native Subagent's Session beneath `parent`, which `provider` knows
    /// by `thread`.
    fn native(
        workspace: &std::path::Path,
        parent: SessionId,
        provider: &str,
        thread: &str,
    ) -> PersistedSession {
        PersistedSession {
            subagent_identity: Some(StoredSubagentIdentity {
                provider: ProviderId::new(provider),
                subagent_id: ProviderSubagentId::new(thread),
            }),
            ..persisted(workspace, Some(parent))
        }
    }

    fn id(session: &PersistedSession) -> SessionId {
        session.snapshot.session.id
    }

    /// A Broker call's metadata may name the native Subagent making it, and
    /// is trusted only as far as the Provider connection the call's token
    /// was handed: to a native Subagent riding that connection, at any depth,
    /// by the identity that connection's Provider minted.
    #[tokio::test]
    async fn a_native_subagent_is_found_by_its_identity_only_on_the_connection_it_rides() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path();
        let top_level = owning(workspace, None, "codex");
        let child = native(workspace, id(&top_level), "codex", "child-thread");
        let grandchild = native(workspace, id(&child), "codex", "grandchild-thread");
        let foreign = native(workspace, id(&top_level), "claude", "foreign-thread");
        let brokered = owning(workspace, Some(id(&child)), "codex");
        let brokereds_child = native(workspace, id(&brokered), "codex", "brokered-child-thread");
        let stranger = owning(workspace, None, "codex");
        let strangers_child = native(workspace, id(&stranger), "codex", "stranger-thread");
        let (top_level_id, child_id, grandchild_id, brokered_id, brokereds_child_id) = (
            id(&top_level),
            id(&child),
            id(&grandchild),
            id(&brokered),
            id(&brokereds_child),
        );
        let (store, writer) = restored(
            workspace,
            vec![
                top_level,
                child,
                grandchild,
                foreign,
                brokered,
                brokereds_child,
                stranger,
                strangers_child,
            ],
        )
        .await;
        let riding = |owner: SessionId, thread: &str| {
            store.native_subagent_riding(owner, &ProviderSubagentId::new(thread))
        };

        assert_eq!(riding(top_level_id, "child-thread"), Some(child_id));
        assert_eq!(
            riding(top_level_id, "grandchild-thread"),
            Some(grandchild_id),
            "a native Subagent's own native Subagent rides the same connection"
        );
        assert_eq!(
            riding(brokered_id, "brokered-child-thread"),
            Some(brokereds_child_id),
            "a brokered Subagent's connection knows the native Subagents riding it"
        );
        for (thread, says) in [
            (
                "brokered-child-thread",
                "a native Subagent riding a brokered Subagent's own connection",
            ),
            ("stranger-thread", "another tree's native Subagent"),
            ("foreign-thread", "an identity another Provider minted"),
            ("never-spawned", "an identity nothing carries"),
        ] {
            assert_eq!(
                riding(top_level_id, thread),
                None,
                "the top-level Session's connection never names {says}"
            );
        }
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn resuming_a_subagent_preserves_context_fill_and_breakdown() {
        use crate::protocol::{
            AgentId, AgentIdentity, ContextBreakdown, ContextFill, ContextPart, ContextSource,
            Turn, TurnStatus,
        };

        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path();
        let parent = owning(workspace, None, "claude");
        let mut child = owning(workspace, Some(id(&parent)), "claude");
        let child_id = id(&child);
        let agent = AgentIdentity {
            agent: AgentId::new("claude"),
            selection: child.snapshot.session.agent_selection.clone().unwrap(),
        };
        let fill = ContextFill {
            occupied_tokens: 250_000,
            capacity_tokens: Some(1_000_000),
        };
        let mut previous = Turn::unprompted(Some(agent.clone()));
        let previous_turn_id = previous.id;
        previous.status = TurnStatus::Completed;
        child.snapshot.turns.push(previous);
        child.snapshot.session.context_fill = Some(fill);
        child.summary.session.context_fill = Some(fill);

        let (store, writer) = restored(workspace, vec![parent, child]).await;
        let breakdown = ContextBreakdown {
            fill,
            parts: vec![ContextPart {
                source: ContextSource::Messages,
                tokens: 250_000,
                items: Vec::new(),
            }],
            reserved_tokens: None,
            recorded: false,
        };
        store.record_context_breakdown(child_id, Some(previous_turn_id), breakdown.clone());

        let resumed_turn_id = store.begin_subagent_turn(child_id, None).unwrap();

        let snapshot = store.snapshot(child_id).unwrap();
        let resumed_turn = snapshot
            .turns
            .iter()
            .find(|turn| turn.id == resumed_turn_id)
            .expect("resumed Turn is recorded");
        assert_eq!(
            resumed_turn.agent.as_ref(),
            Some(&agent),
            "resumed Turn carries the Subagent's previous Agent"
        );
        assert_eq!(
            snapshot.session.context_fill,
            Some(fill),
            "resuming a Subagent on the same Model keeps its Context Fill"
        );
        assert_eq!(
            store.recorded_context_breakdown(child_id).await.unwrap(),
            Some(breakdown),
            "resuming a Subagent on the same Model keeps its recorded Context Breakdown"
        );

        writer.shutdown().await.unwrap();
    }
}
