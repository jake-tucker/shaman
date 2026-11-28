//! The model's one entrance for what a Server says and what a reader does to
//! a Session (ADR-0084): an event in — something a Server said, a Server's
//! answer to something asked of it, or something the reader did — and a
//! transition out, which says what to ask of a Server next, beside a report
//! of what else the event came to for the Client's own half.
//!
//! A Client hands every such event here. Where it has work of its own in the
//! middle of one, it runs the steps the entrance runs, in the order the
//! entrance runs them, and nothing else: a landing is
//! [`ClientModel::take_landing`] then [`ClientModel::settle_landing`], and a
//! created Session is [`ClientModel::take_created_session`], that landing,
//! then [`ClientModel::send_held_interrupt`]. A Client's own half of letting
//! a claim go runs before the event that lets it go, while the Landing is
//! still the one in view; [`ClientModel::session_event_releases_claim`] says
//! when a landing will, and every act that leaves the route lets go of a
//! claim standing.
//!
//! What a Client must supply beside the events: the time, and whether the
//! Sessions it lists beneath the open one have any working, as
//! [`ClientFacts`]; the Landing's place, as [`LandingPlace`]; whether its
//! Landing intends a new Worktree as its own Server's lifecycle changes; the
//! Provider's declared refusal of a Compaction; and, before it submits, the
//! draft's Skills resolved against what it knows of their Catalog and any
//! command the draft spells carried out — the draft is submitted only once
//! neither applies.
//!
//! The Client's other events and transitions are not here yet. Those the
//! runtime carries out — subscribing to and attaching Sessions, listing
//! Sessions and Workspaces, resolving a Workspace, refreshing Skills,
//! checking and uploading Attachments and the like — move with the runtime
//! (#849); a surface's own — the pickers, the overlays, the settings panel,
//! pairing, Serving, Usage Metrics — move with that surface (slice E). The
//! Sidebar's share of a catalog event is the Client's Sidebar's, through the
//! listing it is lent ([`ClientModel::sidebar_mut`]).

use std::path::PathBuf;

use shaman_protocol::{
    AdmitPromptRequest, AgentSelection, AgentSelectionOperationId, CompactSessionRequest,
    CreateSessionRequest, MoveDestination, MoveOutcome, MoveSessionRequest, Outlook,
    PrepareCheckoutRequest, PromptDelivery, PromptId, SessionErrorCode, SessionReference,
    SessionSnapshot, SettingsDiagnostic, UpdateAgentSelectionRequest,
};

use crate::{
    agent_selection::SelectionAsk,
    client::ClientModel,
    compaction::CompactionRefusal,
    connection::Lifecycle,
    events::{ManagedEvent, SessionEvent},
    keys::{ClientFacts, Interrupted, QueuedPromptStep},
    session::{SessionEventTaken, UpdateRefused},
    submission::{CreationTaken, LandingPlace, PreparationAttempt, Prepared, ProvisionalSession},
    text_binding::BoundAttachment,
    view::Disclosure,
};

#[cfg(test)]
mod tests;

/// What the model takes in.
#[derive(Clone, Debug)]
pub enum ClientEvent {
    /// Something the reader did.
    Reader(ReaderAct),
    /// The moment a Client's tick comes round: live outputs shown long
    /// enough grow, and an interrupt's confirmation left too long lapses.
    Tick(ClientFacts),
    /// An event of the open Session's stream.
    Session {
        event: SessionEvent,
        facts: ClientFacts,
    },
    /// The Session the main view's route attached to, as its Server answered.
    SessionAttached {
        snapshot: Box<SessionSnapshot>,
        facts: ClientFacts,
    },
    /// The route's Session could not be attached, for `error`.
    SessionAttachFailed(String),
    /// An event of the Client's own Server's lifecycle stream, with whether
    /// the Landing intends a new Worktree as it arrives.
    Lifecycle {
        event: Box<ManagedEvent>,
        worktree_intended: bool,
        facts: ClientFacts,
    },
    /// An event of `origin`'s catalog stream.
    Catalog {
        origin: Outlook,
        event: Box<ManagedEvent>,
        facts: ClientFacts,
    },
    /// The Settings the Client's own Server reports, beside an answer to
    /// something else asked of it.
    SettingsReported(Box<shaman_protocol::SettingsSnapshot>),
    /// One Origin's loss has outlived its grace and is the reader's to see.
    GraceElapsed(Outlook),
    /// An Origin is past recovering, its Pairing gone or its rows dropped.
    OriginGone(Outlook),
    /// A Remote's Pairing ended.
    PairingEnded(Outlook),
    /// The Remote the Outlook is turned toward can no longer be worked in:
    /// what was about to be submitted there fails with `message`, and an open
    /// Session's draft comes home to the Landing.
    RemoteLeft { origin: Outlook, message: String },
    /// The Remote the Outlook is turned toward failed for good, for `message`.
    RemoteFailed(String),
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
        facts: ClientFacts,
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
    /// What `session`'s Server made of a Move this Client asked of it.
    SessionMoved {
        session: SessionReference,
        outcome: Box<MoveOutcome>,
    },
    /// `session`'s Server refused a Move this Client asked of it.
    SessionMoveFailed {
        session: SessionReference,
        error: String,
    },
    /// An operation asked of the Session open as `asked_from` failed.
    SessionOperationFailed {
        asked_from: Option<SessionReference>,
        error: String,
    },
}

/// What a reader does to the composer, the open Session or where the main
/// view stands.
#[derive(Clone, Debug)]
pub enum ReaderAct {
    /// Submit the draft in view, to be delivered as `delivery` where it goes
    /// to a Session, from a Landing standing as `landing` says.
    Submit {
        delivery: PromptDelivery,
        landing: LandingPlace,
    },
    /// Choose the Agent Selection the composer in view goes to.
    ChooseAgentSelection(AgentSelection),
    BeginLeader,
    CloseComposerMode,
    OpenQueuedPrompts,
    SelectQueuedPrompt(QueuedPromptStep),
    /// Make the selected queued Prompt a steer of the working Turn.
    PromoteSelectedPrompt,
    /// Take the selected queued Prompt back.
    CancelSelectedPrompt,
    /// The interrupt's first press.
    RequestInterrupt(ClientFacts),
    /// The interrupt's second press.
    ConfirmInterrupt(ClientFacts),
    /// Open or fold what the open Session's Transcript shows.
    Disclose(Disclosure),
    /// Open `target` as the main view's Session, before anything of it loads.
    OpenSession(SessionReference),
    /// Leave the Session the main view has open, or is on its way to.
    LeaveSession,
    /// Open the Landing with a cleared composer.
    OpenLanding,
    /// Turn the Client toward another Server.
    TurnOutlook(Outlook),
    /// The Landing's Worktree intent was left behind by where the reader now
    /// works.
    LeaveWorktreeIntent,
    /// Ask the open Session's Provider to compact now, with `instructions`
    /// for the summary where given. `refusal` is what the Provider, named
    /// `provider`, declares against it, which a Client reads off the
    /// Provider's declared capability.
    Compact {
        instructions: Option<String>,
        refusal: Option<CompactionRefusal>,
        provider: Option<String>,
    },
    /// Move the open Session to `path`, or open the Move picker on it where
    /// none was typed. `sidekicks` where the open Session is a Sidekick's.
    Move {
        path: Option<PathBuf>,
        sidekicks: bool,
    },
    /// Move `session` to `destination`, as a Move picker chose.
    MoveTo {
        session: SessionReference,
        destination: MoveDestination,
    },
}

/// What the model asks of a Server.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ClientTransition {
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
    CompactSession {
        session: SessionReference,
        request: CompactSessionRequest,
    },
    MoveSession {
        session: SessionReference,
        request: MoveSessionRequest,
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
    pub transition: ClientTransition,
    /// The claim the event let go of, where it let one go.
    pub released: Option<ProvisionalSession>,
    /// Whether a Server's answer answered something this Client awaited.
    pub answered: bool,
    /// What submitting came to, where the event was a submission.
    pub submitted: Option<SubmissionOutcome>,
    /// What an event of the open Session's stream, an attached Session or a
    /// created one came to as it landed.
    pub taken: Option<SessionEventTaken>,
    /// Whether a created Session answered a creation the reader had walked
    /// away from, which settles where its draft stands and opens nothing.
    pub detached: bool,
    /// Whether the act left a Session the main view had open.
    pub left: bool,
    /// The open Session the event ended, where a Server ended one.
    pub ended: Option<SessionReference>,
    /// What a lifecycle event said of the Client's own Server.
    pub lifecycle: Option<Lifecycle>,
    /// The problems a Server found in its configuration, where the event
    /// pushed Settings.
    pub diagnostics: Option<Vec<SettingsDiagnostic>>,
    /// Whether the Landing in view took the Agent Selection a Server said.
    pub landing_selection_taken: bool,
    /// The Origin an event says is newer than this Client.
    pub newer: Option<Outlook>,
    /// The Attachments the Landing's draft, and then its history, no longer
    /// bind, where turning the Outlook left them behind.
    pub left_behind: (Vec<BoundAttachment>, Vec<BoundAttachment>),
    /// The Session to open a Move picker on, where a Move named no path.
    pub opens_move_picker: Option<SessionReference>,
}

impl Applied {
    fn asking(transition: ClientTransition) -> Self {
        Self {
            transition,
            ..Self::default()
        }
    }

    fn selection(ask: Option<SelectionAsk>) -> Self {
        Self::asking(match ask {
            None => ClientTransition::Continue,
            Some(SelectionAsk::ConfirmLanding(selection)) => {
                ClientTransition::ConfirmLandingAgentSelection(selection)
            }
            Some(SelectionAsk::Update { session, request }) => {
                ClientTransition::UpdateAgentSelection { session, request }
            }
        })
    }

    fn releasing(released: Option<ProvisionalSession>) -> Self {
        Self {
            released,
            ..Self::default()
        }
    }

    fn answering(answered: crate::client::Answered) -> Self {
        Self {
            answered: answered.answered,
            released: answered.released,
            ..Self::default()
        }
    }

    fn landed(taken: SessionEventTaken) -> Self {
        Self {
            transition: taken
                .viewed
                .clone()
                .filter(|_| taken.landed)
                .map_or(ClientTransition::Continue, ClientTransition::ViewSession),
            taken: Some(taken),
            ..Self::default()
        }
    }
}

impl ClientModel {
    /// Takes one event and says what it came to.
    pub fn apply(&mut self, event: ClientEvent) -> Result<Applied, UpdateRefused> {
        Ok(match event {
            ClientEvent::Reader(act) => self.apply_act(act),
            ClientEvent::Tick(facts) => {
                self.take_tick(facts);
                Applied::default()
            }
            ClientEvent::Session { event, facts } => {
                let released = self
                    .session_event_releases_claim(&event)
                    .then(|| self.provisional().cloned())
                    .flatten();
                let taken = self.take_landing(event)?;
                self.settle_landing(&taken, facts);
                Applied {
                    released,
                    ..Applied::landed(taken)
                }
            }
            ClientEvent::SessionAttached { snapshot, facts } => {
                let released = self.provisional().cloned();
                let taken = self.take_attached(*snapshot)?;
                self.settle_landing(&taken, facts);
                Applied {
                    released: released.filter(|_| self.provisional().is_none()),
                    ..Applied::landed(taken)
                }
            }
            ClientEvent::SessionAttachFailed(error) => {
                self.fail_opening(&error);
                Applied::default()
            }
            // What a Server says may leave nothing for the composer's mode to
            // hold, so it is settled once the event is taken.
            ClientEvent::Lifecycle {
                event,
                worktree_intended,
                facts,
            } => {
                let news = self.take_lifecycle_event(&event, worktree_intended);
                self.settle_composer_mode(facts);
                news.into()
            }
            ClientEvent::Catalog {
                origin,
                event,
                facts,
            } => {
                let news = self.take_catalog_event(&origin, &event);
                self.settle_composer_mode(facts);
                news.into()
            }
            ClientEvent::SettingsReported(snapshot) => Applied {
                diagnostics: Some(self.take_settings(*snapshot)),
                ..Applied::default()
            },
            ClientEvent::GraceElapsed(origin) => {
                self.present_recovery(&origin);
                Applied::default()
            }
            ClientEvent::OriginGone(origin) => {
                self.end_recovery(&origin);
                Applied::default()
            }
            ClientEvent::PairingEnded(origin) => {
                self.end_pairing(&origin);
                Applied::default()
            }
            ClientEvent::RemoteLeft { origin, message } => {
                let (left, released) = self.leave_remote(&origin, &message);
                Applied {
                    left: left.is_some(),
                    ended: left,
                    released,
                    ..Applied::default()
                }
            }
            ClientEvent::RemoteFailed(message) => {
                self.settle_remote_failure(message);
                Applied::default()
            }
            ClientEvent::PromptAdmitted { session, prompt_id } => {
                self.take_admission(&session, prompt_id);
                Applied::default()
            }
            ClientEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => Applied::answering(self.take_admission_failure(&session, prompt_id, error)),
            ClientEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                prepared,
                error,
            } => {
                if !self.awaits_preparation(attempt, prompt_id) {
                    return Ok(Applied::default());
                }
                let (transition, released) = self.take_preparation(prompt_id, prepared, error);
                Applied {
                    transition,
                    released,
                    answered: true,
                    ..Applied::default()
                }
            }
            ClientEvent::CheckoutPreparationFailed {
                attempt,
                prompt_id,
                error,
            } => Applied::answering(self.take_preparation_failure(attempt, prompt_id, error)),
            ClientEvent::SessionCreated { snapshot, facts } => {
                let claim = match self.take_created_session(&snapshot) {
                    CreationTaken::AnswersAnotherClaim => return Ok(Applied::default()),
                    CreationTaken::Detached => {
                        return Ok(Applied {
                            detached: true,
                            ..Applied::default()
                        });
                    }
                    CreationTaken::Open { released } => released,
                };
                let taken = self.take_landing(SessionEvent::Snapshot(snapshot))?;
                self.settle_landing(&taken, facts);
                let transition = self.send_held_interrupt(claim.as_ref());
                Applied {
                    transition,
                    released: claim,
                    taken: Some(taken),
                    ..Applied::default()
                }
            }
            ClientEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            } => Applied::answering(self.take_creation_failure(prompt_id, code, error)),
            ClientEvent::LandingAgentSelectionConfirmed(selection) => {
                Applied::selection(self.take_landing_confirmation(selection))
            }
            ClientEvent::LandingAgentSelectionConfirmationFailed(error) => {
                Applied::selection(self.take_landing_confirmation_failure(error))
            }
            ClientEvent::AgentSelectionUpdated {
                operation_id,
                selection,
            } => Applied::selection(self.take_selection_update(operation_id, selection)),
            ClientEvent::AgentSelectionUpdateFailed {
                operation_id,
                error,
            } => Applied::selection(self.take_selection_update_failure(operation_id, error)),
            ClientEvent::SessionMoved { session, outcome } => {
                self.take_move_outcome(&session, *outcome);
                Applied::default()
            }
            ClientEvent::SessionMoveFailed { session, error } => {
                self.take_move_refusal(&session, error);
                Applied::default()
            }
            ClientEvent::SessionOperationFailed { asked_from, error } => {
                self.take_operation_failure(asked_from.as_ref(), error);
                Applied::default()
            }
        })
    }

    fn apply_act(&mut self, act: ReaderAct) -> Applied {
        match act {
            ReaderAct::Submit { delivery, landing } => {
                let (transition, outcome) = self.submit(delivery, &landing);
                Applied {
                    transition,
                    submitted: Some(outcome),
                    ..Applied::default()
                }
            }
            ReaderAct::ChooseAgentSelection(selection) => {
                Applied::selection(self.choose_agent_selection(selection))
            }
            ReaderAct::BeginLeader => {
                self.begin_leader();
                Applied::default()
            }
            ReaderAct::CloseComposerMode => {
                self.close_composer_mode();
                Applied::default()
            }
            ReaderAct::OpenQueuedPrompts => {
                self.open_queued_prompts();
                Applied::default()
            }
            ReaderAct::SelectQueuedPrompt(step) => {
                self.select_queued_prompt(step);
                Applied::default()
            }
            ReaderAct::PromoteSelectedPrompt => Applied::asking(
                self.take_selected_prompt()
                    .map_or(ClientTransition::Continue, |(session, prompt_id)| {
                        ClientTransition::PromotePrompt { session, prompt_id }
                    }),
            ),
            ReaderAct::CancelSelectedPrompt => Applied::asking(
                self.take_selected_prompt()
                    .map_or(ClientTransition::Continue, |(session, prompt_id)| {
                        ClientTransition::CancelPrompt { session, prompt_id }
                    }),
            ),
            ReaderAct::RequestInterrupt(facts) => {
                self.request_interrupt(facts);
                Applied::default()
            }
            ReaderAct::ConfirmInterrupt(facts) => match self.confirm_interrupt(facts) {
                Interrupted::Nothing => Applied::default(),
                Interrupted::Withdrew(claim) => Applied::releasing(Some(claim)),
                Interrupted::Session(session) => {
                    Applied::asking(ClientTransition::InterruptSession { session })
                }
            },
            ReaderAct::Disclose(disclosure) => {
                self.disclose(disclosure);
                Applied::default()
            }
            ReaderAct::OpenSession(target) => Applied::releasing(self.open_session(target)),
            ReaderAct::LeaveSession => {
                let (left, released) = self.leave_session();
                Applied {
                    left,
                    released,
                    ..Applied::default()
                }
            }
            ReaderAct::OpenLanding => {
                let (left, released) = self.open_landing();
                Applied {
                    left,
                    released,
                    ..Applied::default()
                }
            }
            ReaderAct::TurnOutlook(outlook) => {
                let turned = self.turn_outlook(outlook);
                Applied {
                    released: turned.released,
                    left_behind: turned.left_behind,
                    ..Applied::default()
                }
            }
            ReaderAct::LeaveWorktreeIntent => Applied::releasing(self.leave_worktree_intent()),
            ReaderAct::Compact {
                instructions,
                refusal,
                provider,
            } => Applied::asking(self.compact(instructions, refusal, provider.as_deref())),
            ReaderAct::Move { path, sidekicks } => {
                let (transition, opens_move_picker) = self.move_open_session(path, sidekicks);
                Applied {
                    transition,
                    opens_move_picker,
                    ..Applied::default()
                }
            }
            ReaderAct::MoveTo {
                session,
                destination,
            } => Applied::asking(self.move_session(session, destination)),
        }
    }
}

impl From<crate::client::ServerNews> for Applied {
    fn from(news: crate::client::ServerNews) -> Self {
        Self {
            released: news.released,
            ended: news.ended,
            lifecycle: news.lifecycle,
            diagnostics: news.diagnostics,
            landing_selection_taken: news.landing_selection_taken,
            newer: news.newer,
            ..Self::default()
        }
    }
}
