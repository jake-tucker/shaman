//! The model's one entrance for what a reader asks of a Session and what the
//! Servers answer about it (ADR-0084): an event in — a command the reader
//! gave, an event of the open Session's stream, or a Server's answer to
//! something asked of it — and a transition out, which says what to ask of a
//! Server next, beside a report of what else the event came to for the
//! Client's own half.
//!
//! A Client hands every event here that it has no work of its own to do in
//! the middle of. One that does — the TUI, between a Session landing and the
//! settling of what it asked of that Session, and before a claim is let go —
//! reaches the same acts through the narrower entrances the model keeps
//! beside this one, in the order this one runs them:
//! [`ClientModel::session_event_releases_claim`] before
//! [`ClientModel::take_session_event`], then
//! [`ClientModel::reconcile_submissions`] and
//! [`ClientModel::reconcile_command_mode`].

use shaman_protocol::{
    AdmitPromptRequest, AgentSelection, AgentSelectionOperationId, CreateSessionRequest,
    PrepareCheckoutRequest, PromptDelivery, PromptId, SessionErrorCode, SessionReference,
    SessionSnapshot, UpdateAgentSelectionRequest,
};

use crate::{
    agent_selection::SelectionAsk,
    client::ClientModel,
    events::SessionEvent,
    keys::{InterruptReach, Interrupted, QueuedPromptStep},
    session::{SessionEventTaken, UpdateRefused},
    submission::{
        Creation, CreationTaken, LandingStand, PreparationAttempt, PreparationTaken, Prepared,
        ProvisionalSession, Submitted,
    },
};

#[cfg(test)]
mod tests;

/// What the model takes in.
#[derive(Clone, Debug)]
pub enum ModelEvent {
    /// A command the reader gave.
    Command(ModelCommand),
    /// An event of the open Session's stream, with what an interrupt the
    /// reader is confirming stands on as it lands.
    Session {
        event: SessionEvent,
        reach: InterruptReach,
    },
    /// `session` admitted the Prompt `prompt_id` this Client asked it to.
    PromptAdmitted {
        session: SessionReference,
        prompt_id: PromptId,
    },
    /// `session` refused the Prompt `prompt_id`, or could not be asked.
    PromptAdmissionFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    /// The Worktree the preparation `attempt` for `prompt_id` asked for, with
    /// the error its Server reported where it could not be made ready.
    CheckoutPrepared {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        prepared: Prepared,
        error: Option<String>,
    },
    /// The preparation `attempt` for `prompt_id` failed outright.
    CheckoutPreparationFailed {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        error: String,
    },
    /// The Session a creation this Client asked for made.
    SessionCreated {
        snapshot: Box<SessionSnapshot>,
        reach: InterruptReach,
    },
    /// The Server refused the Session `prompt_id` asked for.
    SessionCreationFailed {
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    },
    /// The Client's own Server confirmed the Landing's Agent Selection.
    LandingAgentSelectionConfirmed(AgentSelection),
    /// The Client's own Server refused the Landing's Agent Selection.
    LandingAgentSelectionConfirmationFailed(String),
    /// A Session's Server took the Agent Selection `operation_id` asked for.
    AgentSelectionUpdated {
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    },
    /// A Session's Server refused the Agent Selection `operation_id` asked
    /// for.
    AgentSelectionUpdateFailed {
        operation_id: AgentSelectionOperationId,
        error: String,
    },
}

/// What a reader asks of the composer and the Session in view.
#[derive(Clone, Debug)]
pub enum ModelCommand {
    /// Submit the draft in view, to be delivered as `delivery` where it goes
    /// to a Session, from a Landing standing as `landing` says. A Client has
    /// resolved the draft's Skills and carried out a command it spells first.
    Submit {
        delivery: PromptDelivery,
        landing: LandingStand,
    },
    /// Choose the Agent Selection the composer in view goes to.
    ChooseAgentSelection(AgentSelection),
    BeginLeader,
    CloseCommandMode,
    OpenQueuedPrompts,
    SelectQueuedPrompt(QueuedPromptStep),
    /// Make the selected queued Prompt a steer of the working Turn.
    PromoteSelectedPrompt,
    /// Take the selected queued Prompt back.
    CancelSelectedPrompt,
    /// The interrupt's first press.
    RequestInterrupt(InterruptReach),
    /// The interrupt's second press.
    ConfirmInterrupt(InterruptReach),
}

/// What the model asks of a Server.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ModelTransition {
    /// Nothing.
    #[default]
    Continue,
    AdmitPrompt {
        session: SessionReference,
        request: AdmitPromptRequest,
    },
    PrepareCheckout {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        request: PrepareCheckoutRequest,
    },
    CreateSession(CreateSessionRequest),
    PromotePrompt {
        session: SessionReference,
        prompt_id: PromptId,
    },
    CancelPrompt {
        session: SessionReference,
        prompt_id: PromptId,
    },
    InterruptSession {
        session: SessionReference,
    },
    /// Report a root Session as Viewed, its Turn having Settled while it is
    /// open.
    ViewSession(SessionReference),
    ConfirmLandingAgentSelection(AgentSelection),
    UpdateAgentSelection {
        session: SessionReference,
        request: UpdateAgentSelectionRequest,
    },
}

/// What submitting the draft in view came to, beside what it asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmissionOutcome {
    /// Nothing was asked; where the draft was refused the composer line says
    /// why.
    Nothing,
    /// Refused for a Skill the draft binds. `asks_again` where a Client may
    /// ask its Server to read the Skills again.
    SkillRefused { asks_again: bool },
    /// The Prompt goes to the open Session.
    Admitted,
    /// The Prompt claims a Provisional Session, afresh or again.
    Claimed { retried: bool },
}

/// What one event came to.
#[derive(Clone, Debug, Default)]
pub struct Applied {
    /// What to ask of a Server.
    pub transition: ModelTransition,
    /// The claim the event let go of, where it let one go.
    pub released: Option<ProvisionalSession>,
    /// What submitting came to, where the event was a submission.
    pub submitted: Option<SubmissionOutcome>,
    /// What an event of the open Session's stream, or the Session a creation
    /// made, came to as it landed.
    pub taken: Option<SessionEventTaken>,
}

impl Applied {
    fn asking(transition: ModelTransition) -> Self {
        Self {
            transition,
            ..Self::default()
        }
    }

    fn selection(ask: Option<SelectionAsk>) -> Self {
        Self::asking(match ask {
            None => ModelTransition::Continue,
            Some(SelectionAsk::ConfirmLanding(selection)) => {
                ModelTransition::ConfirmLandingAgentSelection(selection)
            }
            Some(SelectionAsk::Update { session, request }) => {
                ModelTransition::UpdateAgentSelection { session, request }
            }
        })
    }

    fn releasing(released: Option<ProvisionalSession>) -> Self {
        Self {
            released,
            ..Self::default()
        }
    }
}

impl From<Creation> for ModelTransition {
    fn from(creation: Creation) -> Self {
        match creation {
            Creation::PrepareCheckout {
                attempt,
                prompt_id,
                request,
            } => Self::PrepareCheckout {
                attempt,
                prompt_id,
                request,
            },
            Creation::CreateSession(request) => Self::CreateSession(request),
            Creation::Nowhere => Self::Continue,
        }
    }
}

impl ClientModel {
    /// Takes one event and says what it came to.
    pub fn apply(&mut self, event: ModelEvent) -> Result<Applied, UpdateRefused> {
        Ok(match event {
            ModelEvent::Command(command) => self.apply_command(command),
            ModelEvent::Session { event, reach } => {
                let released = self
                    .session_event_releases_claim(&event)
                    .then(|| self.submissions_claim())
                    .flatten();
                let taken = self.take_session_event(event)?;
                self.reconcile_submissions(&taken);
                if taken.landed {
                    self.reconcile_command_mode(reach);
                }
                Applied {
                    transition: taken
                        .viewed
                        .clone()
                        .filter(|_| taken.landed)
                        .map_or(ModelTransition::Continue, ModelTransition::ViewSession),
                    released,
                    submitted: None,
                    taken: Some(taken),
                }
            }
            ModelEvent::PromptAdmitted { session, prompt_id } => {
                self.take_admission(&session, prompt_id);
                Applied::default()
            }
            ModelEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => Applied::releasing(self.take_admission_failure(&session, prompt_id, error)),
            ModelEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                prepared,
                error,
            } => {
                if !self.awaits_preparation(attempt, prompt_id) {
                    return Ok(Applied::default());
                }
                match self.take_preparation(prompt_id, prepared, error) {
                    PreparationTaken::Create(request) => {
                        Applied::asking(ModelTransition::CreateSession(request))
                    }
                    PreparationTaken::Refused { released } => Applied::releasing(released),
                }
            }
            ModelEvent::CheckoutPreparationFailed {
                attempt,
                prompt_id,
                error,
            } => Applied::releasing(
                self.take_preparation_failure(attempt, prompt_id, error)
                    .and_then(|refusal| refusal.released),
            ),
            ModelEvent::SessionCreated { snapshot, reach } => {
                let claim = match self.take_created_session(&snapshot) {
                    CreationTaken::NotTheClaims | CreationTaken::Detached => {
                        return Ok(Applied::default());
                    }
                    CreationTaken::Open { released } => released,
                };
                self.unblock_session_events();
                let taken = self.take_session_event(SessionEvent::Snapshot(snapshot))?;
                self.reconcile_submissions(&taken);
                if taken.landed {
                    self.reconcile_command_mode(reach);
                }
                let mut transition = ModelTransition::Continue;
                if let Some(claim) = claim.as_ref().filter(|claim| claim.interrupt_intent())
                    && let Some(session) = self.open.reference().cloned()
                {
                    self.await_withdrawal(&session, Some(claim.prompt().id));
                    transition = ModelTransition::InterruptSession { session };
                }
                Applied {
                    transition,
                    released: claim,
                    submitted: None,
                    taken: Some(taken),
                }
            }
            ModelEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            } => Applied::releasing(
                self.take_creation_failure(prompt_id, code, error)
                    .and_then(|refusal| refusal.released),
            ),
            ModelEvent::LandingAgentSelectionConfirmed(selection) => {
                Applied::selection(self.take_landing_confirmation(selection))
            }
            ModelEvent::LandingAgentSelectionConfirmationFailed(error) => {
                Applied::selection(self.take_landing_confirmation_failure(error))
            }
            ModelEvent::AgentSelectionUpdated {
                operation_id,
                selection,
            } => Applied::selection(self.take_selection_update(operation_id, selection)),
            ModelEvent::AgentSelectionUpdateFailed {
                operation_id,
                error,
            } => Applied::selection(self.take_selection_update_failure(operation_id, error)),
        })
    }

    fn submissions_claim(&self) -> Option<ProvisionalSession> {
        self.provisional().cloned()
    }

    fn apply_command(&mut self, command: ModelCommand) -> Applied {
        match command {
            ModelCommand::Submit { delivery, landing } => {
                let (transition, outcome) = match self.submit(delivery, &landing) {
                    Submitted::Nothing => (ModelTransition::Continue, SubmissionOutcome::Nothing),
                    Submitted::SkillRefused { asks_again } => (
                        ModelTransition::Continue,
                        SubmissionOutcome::SkillRefused { asks_again },
                    ),
                    Submitted::Admit { session, request } => (
                        ModelTransition::AdmitPrompt { session, request },
                        SubmissionOutcome::Admitted,
                    ),
                    Submitted::Claimed { retried, creation } => {
                        (creation.into(), SubmissionOutcome::Claimed { retried })
                    }
                };
                Applied {
                    transition,
                    submitted: Some(outcome),
                    ..Applied::default()
                }
            }
            ModelCommand::ChooseAgentSelection(selection) => {
                Applied::selection(self.choose_agent_selection(selection))
            }
            ModelCommand::BeginLeader => {
                self.begin_leader();
                Applied::default()
            }
            ModelCommand::CloseCommandMode => {
                self.close_command_mode();
                Applied::default()
            }
            ModelCommand::OpenQueuedPrompts => {
                self.open_queued_prompts();
                Applied::default()
            }
            ModelCommand::SelectQueuedPrompt(step) => {
                self.select_queued_prompt(step);
                Applied::default()
            }
            ModelCommand::PromoteSelectedPrompt => Applied::asking(
                self.take_selected_prompt()
                    .map_or(ModelTransition::Continue, |(session, prompt_id)| {
                        ModelTransition::PromotePrompt { session, prompt_id }
                    }),
            ),
            ModelCommand::CancelSelectedPrompt => Applied::asking(
                self.take_selected_prompt()
                    .map_or(ModelTransition::Continue, |(session, prompt_id)| {
                        ModelTransition::CancelPrompt { session, prompt_id }
                    }),
            ),
            ModelCommand::RequestInterrupt(reach) => {
                self.request_interrupt(reach);
                Applied::default()
            }
            ModelCommand::ConfirmInterrupt(reach) => match self.confirm_interrupt(reach) {
                Interrupted::Nothing => Applied::default(),
                Interrupted::Withdrew(claim) => Applied::releasing(Some(claim)),
                Interrupted::Session(session) => {
                    Applied::asking(ModelTransition::InterruptSession { session })
                }
            },
        }
    }
}
