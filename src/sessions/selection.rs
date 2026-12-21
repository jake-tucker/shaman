//! Agent Selection: the authoritative choice, the Provider's effective one, and
//! the rejection that puts a Session back in the user's hands.

use std::sync::Arc;

use anyhow::anyhow;

use crate::protocol::{
    Activity, ActivityId, AgentId, AgentIdentity, AgentSelection, ModelAvailability,
    ModelOptionValue, Prompt, PromptDelivery, PromptId, PromptStatus, SessionChange, SessionId,
    SessionUpdate, TurnId, TurnStatus, UpdateAgentSelectionRequest,
};

use super::{
    SessionRecord, SessionStore,
    posture::{Asker, PastCeiling, PeerSelection},
    prompts::{PromptAuthorHash, PromptOrigin, PromptOwner, PromptPayloadHash},
    settlement::{OpenInterventions, TrailingCommandOutput, settle_in_flight_changes},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AgentSelectionMutationError {
    SessionNotFound,
    OperationConflict,
    ProviderConflict,
    /// The Selection, or the Prompt it would have run again, is past the
    /// asking Peer's ceiling.
    PastCeiling(PastCeiling),
    /// The selection could not be recorded in the Session, for the reason
    /// given, so it was not applied.
    Unrecorded(String),
}

/// Rewrites a Selection a Provider reports into the form the user's own
/// choice of it takes: one naming its Model's default Routing Tier names
/// none, as the user choosing that tier does.
///
/// It is called with the Session store's lock held, under the terms
/// [`SessionStore`] states; it may read what it holds in memory behind locks
/// of its own, as the Model Catalog's cached Models are.
pub(crate) type SelectionNames = Arc<dyn Fn(AgentSelection) -> AgentSelection + Send + Sync>;

pub(crate) struct AgentSelectionMutation {
    pub(crate) selection: AgentSelection,
    pub(crate) retry_prompt_id: Option<PromptId>,
}

impl SessionStore {
    /// Rewrites each Selection a Provider says a Turn ran under through
    /// `names` from here on, into the form the user's own choice of it takes:
    /// the Selection a Turn ran under and the one the Session stands under
    /// are compared whole, as the Prompt Cache's judgement compares them, so
    /// one choice reached two ways must read the same.
    pub(crate) fn name_effective_selections_by(&self, names: SelectionNames) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .effective_selection_names = Some(names);
    }

    pub(crate) fn reconcile_effective_agent_selection(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        agent_id: AgentId,
        selection: AgentSelection,
        why: Option<String>,
    ) -> anyhow::Result<Option<SessionUpdate>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let selection = match &state.effective_selection_names {
            Some(names) => names(selection),
            None => selection,
        };
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        let turn = record
            .snapshot
            .turns
            .iter()
            .find(|turn| turn.id == turn_id)
            .ok_or_else(|| anyhow!("Effective Agent Selection referenced an unknown Turn"))?;
        if turn.status != TurnStatus::Active {
            return Err(anyhow!(
                "Effective Agent Selection referenced a terminal Turn"
            ));
        }
        let requested = turn
            .agent
            .as_ref()
            .ok_or_else(|| anyhow!("Effective Agent Selection referenced an unbound Turn"))?;
        if requested.agent != agent_id || requested.selection.provider != selection.provider {
            return Err(anyhow!(
                "Effective Agent Selection changed the Provider identity of an active Turn"
            ));
        }
        if requested.selection == selection {
            return Ok(None);
        }
        let update_authoritative =
            record.snapshot.session.agent_selection.as_ref() == Some(&requested.selection);
        let effective_agent = AgentIdentity {
            agent: agent_id,
            selection: selection.clone(),
        };
        let mut changes = Vec::new();
        if update_authoritative {
            changes.push(SessionChange::AgentSelectionChanged {
                selection: selection.clone(),
            });
        }
        changes.push(SessionChange::TurnAgentChanged {
            turn_id,
            agent: effective_agent,
        });
        changes.extend(match why {
            Some(why) => vec![status_row(turn_id, why)],
            None => difference_told(turn_id, &requested.selection, &selection),
        });
        let update = state.commit(&self.storage, session_id, changes)?;
        Ok(Some(update))
    }

    pub(crate) fn initialize_agent_selection(
        &self,
        session_id: SessionId,
        selection: AgentSelection,
    ) -> anyhow::Result<Option<SessionUpdate>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?
            .snapshot
            .session
            .agent_selection
            .is_some()
        {
            return Ok(None);
        }
        let update = state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::AgentSelectionChanged { selection }],
        )?;
        Ok(Some(update))
    }

    /// Has `session_id` run under the Selection `request` names, answering
    /// the Prompt its Provider refused the last one for, where one still
    /// waits to be run again. `asked` is what a Peer asks for, where one
    /// does: it is refused a Mode past its ceiling, and running a waiting
    /// Prompt again as it would be sending that Prompt (ADR-0107).
    pub(crate) fn apply_agent_selection_command(
        &self,
        session_id: SessionId,
        request: UpdateAgentSelectionRequest,
        asked: Option<PeerSelection<'_>>,
    ) -> Result<AgentSelectionMutation, AgentSelectionMutationError> {
        let asker = Asker::of(asked.map(|asked| asked.peer), None);
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or(AgentSelectionMutationError::SessionNotFound)?;
        if let Some(previous) = record
            .live()
            .and_then(|live| live.selection_operations.get(&request.operation_id))
        {
            return if previous == &request.selection {
                Ok(AgentSelectionMutation {
                    selection: previous.clone(),
                    retry_prompt_id: None,
                })
            } else {
                Err(AgentSelectionMutationError::OperationConflict)
            };
        }
        if record
            .snapshot
            .session
            .agent_selection
            .as_ref()
            .is_some_and(|current| current.provider != request.selection.provider)
        {
            return Err(AgentSelectionMutationError::ProviderConflict);
        }
        if let Some(asked) = asked {
            state
                .refuse_mode_past_ceiling(asked)
                .and_then(|()| match record.pending_selection_retry_prompt() {
                    Some(_) => state.refuse_work_past_ceiling(session_id, asker, &self.settings),
                    None => Ok(()),
                })
                .map_err(AgentSelectionMutationError::PastCeiling)?;
        }
        let selection_changed =
            record.snapshot.session.agent_selection.as_ref() != Some(&request.selection);
        let availability_changed =
            record.snapshot.session.agent_selection_availability != ModelAvailability::Available;
        if selection_changed || availability_changed {
            let mut changes = Vec::with_capacity(2);
            if selection_changed {
                changes.push(SessionChange::AgentSelectionChanged {
                    selection: request.selection.clone(),
                });
            }
            if availability_changed {
                changes.push(SessionChange::AgentSelectionAvailabilityChanged {
                    availability: ModelAvailability::Available,
                });
            }
            // Refused rather than unwound under the lock, as a Prompt's
            // admission is.
            if let Err(error) = state.commit(&self.storage, session_id, changes) {
                return Err(AgentSelectionMutationError::Unrecorded(format!(
                    "{error:#}"
                )));
            }
        }
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        record
            .live_mut()
            .selection_operations
            .insert(request.operation_id, request.selection.clone());
        Ok(AgentSelectionMutation {
            selection: request.selection,
            retry_prompt_id: record.pending_selection_retry_prompt(),
        })
    }

    pub(crate) fn reject_agent_selection(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        trailing_output: TrailingCommandOutput,
        message: String,
    ) -> anyhow::Result<SessionUpdate> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let (prompt, mark_unavailable, admission_order, mut changes) = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            let turn = record
                .snapshot
                .turns
                .iter()
                .find(|turn| turn.id == turn_id)
                .ok_or_else(|| anyhow!("Selection rejection referenced an unknown Turn"))?;
            if turn.status != TurnStatus::Active {
                return Err(anyhow!("Selection rejection referenced a terminal Turn"));
            }
            let prompt_id = turn
                .prompt_id
                .ok_or_else(|| anyhow!("Selection rejection referenced a Turn without a Prompt"))?;
            let prompt = record
                .snapshot
                .prompts
                .iter()
                .find(|prompt| prompt.id == prompt_id)
                .expect("every Prompt-begun Turn retains its originating Prompt");
            let mark_unavailable = turn.agent.as_ref().is_some_and(|agent| {
                record.snapshot.session.agent_selection.as_ref() == Some(&agent.selection)
            });
            let mut changes = settle_in_flight_changes(
                &record.snapshot,
                turn_id,
                TurnStatus::Failed,
                trailing_output,
                OpenInterventions::TurnEnded,
            );
            // A steer the rejected Turn never took goes back to whoever wrote
            // it, as from any Turn that failed under it (ADR 0087).
            changes.extend(record.withdraw_waiting_steers(turn_id));
            (
                prompt.clone(),
                mark_unavailable,
                record.next_prompt_order,
                changes,
            )
        };
        let restored = Prompt {
            id: PromptId::new(),
            text: prompt.text,
            references: prompt.references,
            skill_invocations: prompt.skill_invocations,
            attachments: prompt.attachments,
            delivery: PromptDelivery::Queue,
            admission_order,
            status: PromptStatus::Pending,
            withdrawal: None,
            taken: None,
            author: prompt.author,
            refused_in: None,
        };
        changes.extend([
            SessionChange::ActivityAdded {
                activity: Activity::Error {
                    id: ActivityId::new(),
                    turn_id,
                    text: message,
                },
            },
            SessionChange::TurnStatusChanged {
                turn_id,
                status: TurnStatus::Failed,
                settled_at: None,
            },
        ]);
        if mark_unavailable {
            changes.push(SessionChange::AgentSelectionAvailabilityChanged {
                availability: ModelAvailability::Unavailable,
            });
        }
        changes.push(SessionChange::PromptAdded {
            prompt: restored.clone(),
        });
        let update = state.commit(&self.storage, session_id, changes)?;
        state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock")
            .live_mut()
            .selection_retry_prompt = Some(restored.id);
        state.prompts.insert(
            restored.id,
            PromptOwner {
                session_id,
                payload: PromptPayloadHash::of(
                    &restored.text,
                    &restored.references,
                    &restored.skill_invocations,
                    &restored.attachments,
                ),
                author: restored.author.as_ref().map(PromptAuthorHash::of),
                origin: PromptOrigin::Admission(restored.delivery),
                admitted_here: true,
            },
        );
        Ok(update)
    }
}

impl SessionRecord {
    fn pending_selection_retry_prompt(&self) -> Option<PromptId> {
        let prompt_id = self.live()?.selection_retry_prompt?;
        self.snapshot
            .prompts
            .iter()
            .any(|prompt| prompt.id == prompt_id && prompt.status == PromptStatus::Pending)
            .then_some(prompt_id)
    }
}

fn status_row(turn_id: TurnId, text: String) -> SessionChange {
    SessionChange::ActivityAdded {
        activity: Activity::Status {
            id: ActivityId::new(),
            turn_id,
            text,
        },
    }
}

/// A Status row for each way the Selection a Provider ran differs from the one a Turn asked for.
fn difference_told(
    turn_id: TurnId,
    requested: &AgentSelection,
    effective: &AgentSelection,
) -> Vec<SessionChange> {
    let mut told = Vec::new();
    if requested.model != effective.model {
        told.push(format!(
            "Provider used Model `{}` instead of requested Model `{}`.",
            effective.model, requested.model
        ));
    }
    for option in &effective.options {
        let requested_value = requested
            .options
            .iter()
            .find(|candidate| candidate.id == option.id)
            .map(|candidate| &candidate.value);
        if requested_value == Some(&option.value) {
            continue;
        }
        let requested_value = requested_value
            .map(model_option_value_text)
            .unwrap_or_else(|| "no value".to_owned());
        told.push(format!(
            "Provider used Model Option `{}` value `{}` instead of requested value `{requested_value}`.",
            option.id,
            model_option_value_text(&option.value),
        ));
    }
    for omitted in requested.options.iter().filter(|requested| {
        !effective
            .options
            .iter()
            .any(|option| option.id == requested.id)
    }) {
        told.push(format!(
            "Provider omitted requested Model Option `{}` value `{}`.",
            omitted.id,
            model_option_value_text(&omitted.value),
        ));
    }
    told.into_iter()
        .map(|text| status_row(turn_id, text))
        .collect()
}

fn model_option_value_text(value: &ModelOptionValue) -> String {
    match value {
        ModelOptionValue::Select { choice } => choice.to_string(),
        ModelOptionValue::Toggle { enabled } => enabled.to_string(),
        ModelOptionValue::Unknown => "unknown".to_owned(),
    }
}
