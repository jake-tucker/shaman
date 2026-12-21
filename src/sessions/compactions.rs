//! The Turn a Compaction request begins (ADR 0041).
//!
//! Only an idle Session takes the request, and idle is Shaman's own reading
//! rather than the Provider's: a Provider asked to compact mid-Turn may abort
//! the Turn, or report success and lose the Compaction. So the reading and the
//! Turn it opens are one act under the store lock, and any Prompt admitted
//! after it finds the Session Working. The Provider can still begin a turn of
//! its own — a Watch waking its Agent — before it is asked to compact. Then
//! the request gives way: its Turn fails saying so, and the native turn takes
//! the Continuation it would have begun.
//!
//! The Turn takes no steer, so a Prompt admitted while it runs is held behind
//! it, owed the next Turn. Behind a manual Compaction its writer expects that
//! Turn to begin on a compacted context: the Prompt begins it once the
//! Compaction completes, and is withdrawn as the Turn settles any other way
//! (ADR 0024). Behind a scheduled one its writer expected nothing of the
//! context, so the Prompt begins the next Turn whether the Compaction
//! completes or fails, unless an interrupt reaches it first (ADR 0073). Either
//! kind's held Prompt is withdrawn, too, when Shaman stops with nothing left to
//! deliver it, as any Prompt still owed a Turn is; its text is then recovered
//! only by a client still holding it.

use crate::protocol::{
    AgentIdentity, AgentSelection, CompactionRequest, ManualCompactionRefusal, PromptId,
    PromptWithdrawal, SessionChange, SessionId, SessionSnapshot, Turn, TurnId, TurnStatus,
};

use super::{
    OpenInterventions, SessionRecord, SessionStore, TrailingCommandOutput,
    posture::{Asker, PastCeiling},
    projection::{active_turn_id, undelivered_turn_starts},
    settlement::fail_turn_changes,
    subagent_tree::needs_intervention,
};

/// Why a Session refused to begin a Turn for a Compaction request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompactSessionError {
    SessionNotFound,
    /// The Session is a Subagent's, whose context its Provider alone decides
    /// to compact.
    SubagentSession,
    /// The Session's Provider compacts only when it chooses to.
    Unsupported,
    /// The request carried instructions for the summary, and the Session's
    /// Provider takes none.
    InstructionsUnsupported,
    /// The Session owes its reader an Intervention, its own or one of a
    /// Subagent below it.
    PendingIntervention,
    /// The Session is Working: running a Turn, owing one to a Prompt it
    /// admitted, or waiting on Subagents still at work below it.
    WorkingSession,
    /// The Session runs past the asking Peer's ceiling.
    PastCeiling(PastCeiling),
}

impl From<ManualCompactionRefusal> for CompactSessionError {
    fn from(refusal: ManualCompactionRefusal) -> Self {
        match refusal {
            ManualCompactionRefusal::Unsupported => Self::Unsupported,
            ManualCompactionRefusal::InstructionsUnsupported => Self::InstructionsUnsupported,
        }
    }
}

impl SessionStore {
    /// Begins the Turn a Compaction request opens in `session_id`, whose only
    /// content will be the Compaction its Provider reports, and answers its
    /// identity. The Session must be a top-level one owing its reader no
    /// Intervention and Working at nothing, which is read and acted on under
    /// the one lock, so the Turn it opens is what any later admission finds.
    /// Work arriving for the Session takes it off the shelf, as a Prompt does.
    ///
    /// The Turn runs under the Session's own Agent Selection, as a Prompt's
    /// would. The Provider's identity for its Agent is the one the Session's
    /// earlier Turns ran under, since a Session keeps its Provider (ADR
    /// 0005); a Session no Turn has yet bound runs it unbound.
    ///
    /// `peer` is the fingerprint of the Peer asking, where one does: the Turn
    /// is work, on instructions of the Peer's own, so it is refused where the
    /// Session runs past the Peer's ceiling, as a Prompt is (ADR-0107).
    pub(crate) fn begin_requested_compaction(
        &self,
        session_id: SessionId,
        peer: Option<&str>,
    ) -> Result<TurnId, CompactSessionError> {
        let asker = Asker::of(peer, None);
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or(CompactSessionError::SessionNotFound)?;
        if record.snapshot.session.is_subagent() {
            return Err(CompactSessionError::SubagentSession);
        }
        if owes_an_intervention(record) {
            return Err(CompactSessionError::PendingIntervention);
        }
        if is_working(&record.snapshot) {
            return Err(CompactSessionError::WorkingSession);
        }
        state
            .refuse_work_past_ceiling(session_id, asker, &self.settings)
            .map_err(CompactSessionError::PastCeiling)?;
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        let turn = Turn::requested_compaction(
            requested_agent(&record.snapshot),
            CompactionRequest::Manual,
        );
        let turn_id = turn.id;
        let reactivation = record.reactivate(session_id);
        state.note_heard(session_id, peer);
        state
            .commit(
                &self.storage,
                session_id,
                vec![SessionChange::TurnAdded { turn }],
            )
            .expect("opening a Turn on an idle Session preserves its invariants");
        if let Some(change) = reactivation {
            state.publish_catalog_change(change);
        }
        Ok(turn_id)
    }

    /// Records that the Provider compacts in `turn_id`, the Turn a
    /// Compaction request opened in `session_id`, under `selection` rather
    /// than the one the Turn was opened under: a Provider that cannot apply a
    /// Selection to a compaction runs it under the one it has in force, which
    /// the Turn is then recorded and priced under. The Session's own
    /// Selection, which its next Prompt runs under, stays as the user left
    /// it, and nothing is said of the difference in a Turn whose only content
    /// is its Compaction.
    pub(crate) fn compact_under(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        selection: AgentSelection,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        // Named as every Selection a Turn ran under is, so a Prompt Cache
        // its call writes is compared with the user's choice like any other.
        let selection = match &state.effective_selection_names {
            Some(names) => names(selection),
            None => selection,
        };
        let Some(record) = state.sessions.get(&session_id) else {
            return Ok(());
        };
        let Some(agent) = record
            .snapshot
            .turns
            .iter()
            .find(|turn| turn.id == turn_id && turn.begun_for_compaction())
            .and_then(|turn| turn.agent.clone())
            .filter(|agent| agent.selection != selection)
        else {
            return Ok(());
        };
        state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::TurnAgentChanged {
                turn_id,
                agent: AgentIdentity {
                    agent: agent.agent,
                    selection,
                },
            }],
        )?;
        Ok(())
    }

    /// Fails the Turn a Compaction request opened in `session_id` whose
    /// Provider has not yet been asked to compact, because the Provider began
    /// a turn of its own first — a Watch waking its Agent, say. Writing
    /// `/compact` into a loop already running would compact under work it
    /// cuts off, so the request gives way, saying why in `message`, and the
    /// Turn it failed is answered for the caller to drop its request. A
    /// Session with no such Turn open answers nothing.
    ///
    /// Only the Provider actor that has not yet asked for the Compaction may
    /// call this: once it has, the Turn is that Compaction's, at work.
    pub(crate) fn withdraw_unasked_compaction(
        &self,
        session_id: SessionId,
        message: String,
    ) -> anyhow::Result<Option<TurnId>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get(&session_id) else {
            return Ok(None);
        };
        let Some(turn_id) = active_turn_id(&record.snapshot)?.filter(|turn_id| {
            record
                .snapshot
                .turns
                .iter()
                .any(|turn| turn.id == *turn_id && turn.begun_for_compaction())
        }) else {
            return Ok(None);
        };
        let mut changes = fail_turn_changes(
            &record.snapshot,
            turn_id,
            TrailingCommandOutput::new(),
            message,
            None,
            OpenInterventions::TurnEnded,
        );
        changes.extend(record.held_prompt_withdrawals(
            turn_id,
            TurnStatus::Failed,
            OpenInterventions::TurnEnded,
        ));
        state.commit(&self.storage, session_id, changes)?;
        Ok(Some(turn_id))
    }
}

impl SessionRecord {
    /// The withdrawal of every Prompt held behind `turn_id`, owed to its
    /// settling as `status` with `interventions` saying whether the process
    /// that ran it is still there. Only an active Turn a Compaction request
    /// began holds any: it takes no steer, so each Prompt admitted to begin a
    /// Turn while it runs waits behind it — and those are the only Prompts it
    /// can owe a Turn, since the request was taken only while it owed none.
    /// Those it does not withdraw begin the next Turn; those it does are
    /// withdrawn in the same commit (ADR 0024), so the Session stops Working
    /// with the Turn. Each says why it was withdrawn, so its writer takes the
    /// text back however little of the hold it saw.
    ///
    /// A held-prompt rule reads `interventions` because the Provider actor
    /// that would deliver a held Prompt is the process an Abandoned settling
    /// says is gone: a Prompt it leaves held has nothing left to begin its
    /// Turn.
    pub(super) fn held_prompt_withdrawals(
        &self,
        turn_id: TurnId,
        status: TurnStatus,
        interventions: OpenInterventions,
    ) -> Vec<SessionChange> {
        let Some((holding, request)) =
            holding(&self.snapshot).filter(|(turn, _)| turn.id == turn_id)
        else {
            return Vec::new();
        };
        if !self.withdraws_held_prompts(holding, request, status, interventions) {
            return Vec::new();
        }
        let empty_admissions = std::collections::HashMap::new();
        let admissions = self
            .live()
            .map_or(&empty_admissions, |live| &live.turn_start_admissions);
        undelivered_turn_starts(&self.snapshot, admissions)
            .map(|prompt| held_prompt_withdrawal(prompt.id, turn_id))
            .collect()
    }

    /// Whether `holding`, the active Turn `request` began, withdraws the
    /// Prompts held behind it as it settles as `status`.
    ///
    /// None is withdrawn from a Turn that completed, an interrupt that landed
    /// after its Compaction completed included: the context is compacted,
    /// which is all a held Prompt waited for. Behind a manual Compaction any
    /// other settling withdraws them, so none reaches a context its writer
    /// expected compacted (ADR 0041). Behind a scheduled one nobody expected
    /// anything of the context, so they begin the next Turn however it
    /// settles (ADR 0073), unless an interrupt reached the Turn before its
    /// Compaction completed — whether or not it was in time to stop the
    /// Compaction, since someone who pressed interrupt should not watch Shaman
    /// begin a Turn with a Prompt held behind it — or the process that would
    /// deliver them is gone with the Turn, leaving nothing to.
    fn withdraws_held_prompts(
        &self,
        holding: &Turn,
        request: CompactionRequest,
        status: TurnStatus,
        interventions: OpenInterventions,
    ) -> bool {
        if status == TurnStatus::Completed {
            return false;
        }
        match request {
            CompactionRequest::Manual => true,
            CompactionRequest::Scheduled => {
                status == TurnStatus::Interrupted
                    || interventions == OpenInterventions::Abandoned
                    || self
                        .live()
                        .and_then(|live| live.work_interrupted_at)
                        .zip(holding.started_at)
                        .is_some_and(|(interrupted, started)| interrupted > started)
            }
            CompactionRequest::Unknown => false,
        }
    }
}

/// The active Turn a Compaction request began, which holds every Prompt
/// admitted to begin a Turn while it runs.
pub(super) fn holding_turn(snapshot: &SessionSnapshot) -> Option<TurnId> {
    holding(snapshot).map(|(turn, _)| turn.id)
}

/// The active Turn a Compaction request began, which holds every Prompt
/// admitted to begin a Turn while it runs, and the request that began it,
/// which decides what the Prompts held behind it are owed.
fn holding(snapshot: &SessionSnapshot) -> Option<(&Turn, CompactionRequest)> {
    snapshot.turns.iter().find_map(|turn| {
        turn.compaction_requested
            .filter(|_| turn.status == TurnStatus::Active)
            .map(|request| (turn, request))
    })
}

/// The withdrawal of `prompt_id`, held behind `turn_id`, whose Compaction
/// will not complete.
pub(super) fn held_prompt_withdrawal(prompt_id: PromptId, turn_id: TurnId) -> SessionChange {
    SessionChange::PromptWithdrawn {
        prompt_id,
        withdrawal: PromptWithdrawal::CompactionUnfinished { turn_id },
    }
}

/// Whether the Session owes its reader a Decision or an Answer, its own or a
/// Subagent's below it — the readings its Standing counts as Needs
/// Intervention — or one below is answered and still being delivered: a
/// Compaction begun then would cut under an Answer on its way, as it would
/// under one still owed.
fn owes_an_intervention(record: &SessionRecord) -> bool {
    needs_intervention(record)
        || record
            .snapshot
            .subagent_interventions
            .iter()
            .any(crate::protocol::SubagentInterventions::is_open)
}

/// Whether the Session is Working at anything, below it included: its own
/// Turn, a Prompt owed one, or Subagents working on past the Turn that
/// spawned them.
fn is_working(snapshot: &SessionSnapshot) -> bool {
    snapshot.session.working_since.is_some()
        || active_turn_id(snapshot)
            .expect("stored Sessions preserve the one-active-Turn invariant")
            .is_some()
}

/// The Agent a Compaction request's Turn runs under: the Provider's identity
/// for it from the Session's latest bound Turn, under the Session's own Agent
/// Selection where it has one.
pub(super) fn requested_agent(snapshot: &SessionSnapshot) -> Option<AgentIdentity> {
    let previous = snapshot
        .turns
        .iter()
        .rev()
        .find_map(|turn| turn.agent.as_ref())?;
    Some(AgentIdentity {
        agent: previous.agent.clone(),
        selection: snapshot
            .session
            .agent_selection
            .clone()
            .unwrap_or_else(|| previous.selection.clone()),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::protocol::{
        AgentId, AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId,
        PromptId, ProviderId,
    };
    use crate::sessions::{DeliveredTurnStatus, ProviderTurnOutcome, SessionStore, StoreOutcome};
    use crate::storage::{StorageRepository, StorageWriter};

    fn selection(model: &str) -> AgentSelection {
        AgentSelection {
            provider: ProviderId::new("controlled"),
            model: ModelId::new(model),
            options: Vec::new(),
        }
    }

    /// A Compaction's Turn records the Selection its Provider compacted
    /// under in the form the user's choice of it takes, as every other
    /// Turn's is, so a Prompt Cache its call writes reads as written under
    /// the Session's own Selection where the two are one choice.
    #[tokio::test]
    async fn a_compaction_turns_selection_is_named_as_every_turns_is() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), sink, Vec::new(), Default::default());
        // As the Model Catalog names a Provider's default tier: no tier.
        store.name_effective_selections_by(Arc::new(|mut selection: AgentSelection| {
            if selection.model.as_str() == "gpt-fixture-default-tier" {
                selection.model = ModelId::new("gpt-fixture");
            }
            selection
        }));
        let StoreOutcome::Created(created) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: Some(selection("gpt-fixture")),
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Read the parser".to_owned(),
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
        let session_id = created.session.id;
        let first = store
            .deliver_prompt(
                session_id,
                created.prompts[0].id,
                Some(AgentId::new("coding")),
                DeliveredTurnStatus::Active,
            )
            .unwrap()
            .expect("the Prompt was still owed a Turn")
            .turn_id;
        store
            .finish_provider_turn(
                session_id,
                first,
                ProviderTurnOutcome::Completed {
                    trailing_output: Default::default(),
                },
            )
            .unwrap();

        let compaction = store
            .begin_requested_compaction(session_id, None)
            .expect("an idle Session takes a Compaction");
        store
            .compact_under(
                session_id,
                compaction,
                selection("gpt-fixture-default-tier"),
            )
            .unwrap();
        let turn = store
            .snapshot(session_id)
            .unwrap()
            .turns
            .into_iter()
            .find(|turn| turn.id == compaction)
            .expect("the Compaction's Turn");
        assert_eq!(
            turn.agent.map(|agent| agent.selection),
            Some(selection("gpt-fixture")),
            "named as the user's choice of it, which changes nothing"
        );
        writer.shutdown().await.unwrap();
    }
}
