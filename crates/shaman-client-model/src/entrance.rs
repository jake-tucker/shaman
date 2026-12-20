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
//! The Semantic Commands that act on a Session come in as themselves
//! ([`ReaderAct::Command`]), and the model turns each into its act;
//! [`SemanticSessionCommand::acts_on_session`] says which they are. A command a
//! terminal alone has, or one of a surface that has not moved to the model,
//! stays its Client's. The reader's other acts here — submitting, the queued
//! Prompts, the interrupt's two presses, the Leader — are the composer's,
//! which a Client reaches by its own keys.
//!
//! What a Client must supply beside the events: the time, and whether the
//! Sessions it lists beneath the open one in a Sidekick's tree have any
//! working, as a [`Instant`]; the Landing's place, as [`LandingPlace`];
//! whether its Landing intends a new Worktree as its own Server's lifecycle
//! changes; beside a command, what the Provider registry declares against a
//! Compaction and whether the open Session stands in its Server's Sidekick
//! Workspace, as a [`CommandContext`]; the unit a press fell on, as a
//! [`PressedUnit`]; and, before it submits, the draft's Skills resolved
//! against what it knows of their Catalog and any command the draft spells
//! carried out — the draft is submitted only once neither applies.
//!
//! The Client's other events and transitions are not here yet. Those the
//! runtime carries out of its own — subscribing to and attaching Sessions,
//! listing Sessions and Workspaces, resolving a Workspace, refreshing
//! Skills, checking and uploading Attachments and the like — are named by
//! `shaman-client-runtime`, which hands their answers to a Client to apply
//! here or in its own half, a Usage Metrics view's reads among them; a
//! surface's own — the pickers, the overlays, the settings panel, pairing,
//! Serving, rename and Icons — are still each Client's, carried through the
//! runtime as its own, and move with that surface (slice E). The Sidebar's share of a catalog event is the Client's
//! Sidebar's, through the listing it is lent ([`ClientModel::sidebar_mut`]).

use std::{path::PathBuf, time::Instant};

use shaman_protocol::{
    ActivityId, AdmitPromptRequest, AgentSelection, AgentSelectionOperationId, ApprovalId,
    CompactSessionRequest, CreateSessionRequest, Decision, FileChangeDiffs, MoveDestination,
    MoveOutcome, MoveSessionRequest, Outlook, PrepareCheckoutRequest, PromptDelivery, PromptId,
    QuestionnaireId, QuestionnaireSubmission, SessionErrorCode, SessionListItem, SessionReference,
    SessionSnapshot, SettingsDiagnostic, TurnId, UpdateAgentSelectionRequest,
};

use crate::{
    agent_selection::SelectionAsk,
    announcements::Announcement,
    client::{AvailabilityContext, ClientModel, CommandAvailability},
    commands::SemanticCommandId,
    connection::Lifecycle,
    draft::LeftBehind,
    events::{ManagedEvent, SessionEvent, SubagentTreeEvent},
    file_diffs::{DiffLayout, FileChangeDiffFailure, FileChangeDiffRequest},
    keys::{FocusedSurface, Interrupted, QueuedPromptStep},
    listing::SessionListRequest,
    notifications::NotificationChange,
    questionnaire::QuestionText,
    session::{AttachFailure, SessionEventTaken, UpdateRefused},
    submission::{
        CreationAttempt, CreationTaken, LandingPlace, PreparationAttempt, PreparationFailure,
        Prepared, ProvisionalSession,
    },
    transcript::{FoldStep, RevealedActivity},
    view::{PressedUnit, Unfolding},
};

#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod identity_notice_tests;
#[cfg(test)]
mod replacement_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod update_tests;

/// What the model takes in. The model has no clock of its own, so an event
/// that moves anything timed carries the instant on the Client's presentation
/// clock it arrives at.
#[derive(Clone, Debug)]
pub enum ClientEvent {
    /// Something the reader did.
    Reader(ReaderAct),
    /// The moment a Client's tick comes round: live outputs shown long
    /// enough grow, and an interrupt's confirmation left too long lapses.
    Tick(Instant),
    /// An event of the open Session's stream.
    Session {
        event: SessionEvent,
        moment: Instant,
    },
    /// The Session the main view's route attached to, as its Server answered.
    SessionAttached {
        snapshot: Box<SessionSnapshot>,
        moment: Instant,
    },
    /// The route's Session could not be attached, as `0` says why.
    SessionAttachFailed(AttachFailure),
    /// The quiet time of the Session on its way open may have ended at the
    /// moment given, as the runtime's timer says.
    OpeningLoadingDelayElapsed(Instant),
    /// One event from the per-tree Subagent subscription asked through
    /// `through`.
    SubagentTree {
        through: SessionReference,
        event: SubagentTreeEvent,
    },
    /// The quiet time of the Subagent tree still arriving may have ended.
    TreeLoadingDelayElapsed,
    /// The Client gained or lost the reader's attention (for example, window
    /// focus): gaining attention with a Session open withdraws any standing
    /// Notification that would open that Session.
    AttentionChanged(bool),
    /// The hold on a pending outcome Notification (`Failed` or `Finished`) may
    /// have elapsed at the moment given.
    NotificationHoldElapsed(Instant),
    /// A whole-Server Session listing answered a request of the model's
    /// notification catalog (`SessionListSurface::Notifications`).
    SessionsListed {
        request: SessionListRequest,
        sessions: Vec<SessionListItem>,
        moment: Instant,
    },
    /// A whole-Server Session listing asked for by the model's notification
    /// catalog failed.
    SessionListingFailed {
        request: SessionListRequest,
        error: String,
    },
    /// An event of the Client's own Server's lifecycle stream.
    Lifecycle {
        event: Box<ManagedEvent>,
        moment: Instant,
    },
    /// An event of `origin`'s catalog stream.
    Catalog {
        origin: Outlook,
        event: Box<ManagedEvent>,
        moment: Instant,
    },
    /// The Settings the Client's own Server reports, beside an answer to
    /// something else asked of it.
    SettingsReported(Box<shaman_protocol::SettingsSnapshot>),
    /// One Remote Origin's loss has outlived the 1-second silent window and
    /// shows subdued `"Reconnecting"` (ADR-0123, ADR-0124).
    ReconnectingElapsed(Outlook),
    /// One Origin's loss has outlived its grace (3 s for Remotes, 1 s for
    /// Local) and is `"Unreachable"`.
    GraceElapsed(Outlook),
    /// A single visible session stream stalled on an otherwise working
    /// connection (`"Refreshing session"`), or recovered cleanly.
    SessionRefreshing { origin: Outlook, refreshing: bool },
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
    /// The preparation `attempt` for `prompt_id` failed outright, as
    /// `failure` says why.
    CheckoutPreparationFailed {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        failure: PreparationFailure,
    },
    /// The Session a creation this Client asked for made.
    SessionCreated {
        snapshot: Box<SessionSnapshot>,
        moment: Instant,
    },
    /// The Server refused the Session creation `attempt` for `prompt_id`.
    SessionCreationFailed {
        attempt: CreationAttempt,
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
    /// `session` was settled as this Client asked: where it is the Session
    /// the main view is on, or the one heading its tree, the Client leaves
    /// it for a new Session, as beginning anew does.
    SessionSettled { session: SessionReference },
    /// Cancelling `prompt_id` in `session` failed (for instance, the Prompt
    /// was already delivered or its Server could not be reached).
    PromptCancelFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    /// An operation asked of the Session open as `asked_from` failed.
    SessionOperationFailed {
        asked_from: Option<SessionReference>,
        error: String,
    },
    /// What asking `session`'s Server for one File Change's diffs at
    /// `revision` came to.
    FileChangeDiffsRead {
        session: SessionReference,
        activity_id: ActivityId,
        revision: u32,
        result: Result<FileChangeDiffs, FileChangeDiffFailure>,
    },
    /// What submitting a Decision for Approval `id` in `session` came to, with
    /// the authoritative Session snapshot read afterward where available.
    ApprovalSubmissionReconciled {
        session: SessionReference,
        id: ApprovalId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
        moment: Instant,
    },
    /// What submitting an Answer or Decline for Questionnaire `id` in `session`
    /// came to, with the authoritative Session snapshot read afterward where
    /// available.
    QuestionnaireSubmissionReconciled {
        session: SessionReference,
        id: QuestionnaireId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
        moment: Instant,
    },
}

impl ClientEvent {
    /// Whether taking this event can change the suggestions for an open model search.
    pub fn changes_model_mentions(&self) -> bool {
        match self {
            Self::Catalog { event, .. } | Self::Lifecycle { event, .. } => {
                event.changes_model_mentions()
            }
            Self::GraceElapsed(_)
            | Self::SessionRefreshing { .. }
            | Self::OriginGone(_)
            | Self::PairingEnded(_)
            | Self::RemoteLeft { .. } => true,
            _ => false,
        }
    }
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
    /// Ask again for the Session the refused Provisional Session claims, with
    /// the very Prompt it was refused for, whatever the composer holds, which
    /// stays where it is; from a Landing standing as `landing` says, where a
    /// Worktree not yet prepared for it would be made.
    RetryClaim {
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
    /// Cancel the selected queued Prompt or refused steer and put it back in
    /// the composer, pushing whatever was being typed into Prompt history.
    EditSelectedPrompt,
    /// Make the named queued Prompt a steer of the working Turn.
    PromoteQueuedPrompt(PromptId),
    /// Take the named queued Prompt or refused steer back.
    CancelQueuedPrompt(PromptId),
    /// Cancel the named queued Prompt or refused steer and put it back in the
    /// composer, pushing whatever was being typed into Prompt history.
    EditQueuedPrompt(PromptId),
    /// The interrupt's first press.
    RequestInterrupt(Instant),
    /// The interrupt's second press.
    ConfirmInterrupt(Instant),
    /// A Semantic Command that acts on a Session, with what the Client
    /// supplies beside it; [`SemanticSessionCommand::acts_on_session`] says which
    /// commands those are.
    Command(SemanticSessionCommand),
    /// Open or fold the unit of the open Session's Transcript a press fell
    /// on, which the Client that drew it resolved.
    Press(PressedUnit),
    /// Open `target` as the main view's Session at the moment given, before
    /// anything of it loads.
    OpenSession(SessionReference, Instant),
    /// Open the Subagent `session` as the main view's Session at `moment`,
    /// inside the tree the top-level Session `tree` heads, whichever Server
    /// it lives on: its tree is asked through `tree`, as choosing its
    /// Intervention's Notification asks, so the Outlook stays on `tree`'s
    /// Origin.
    OpenInTree {
        session: SessionReference,
        tree: SessionReference,
        moment: Instant,
    },
    /// Turn the Client toward another Server.
    TurnOutlook(Outlook),
    /// The Landing's Worktree intent was left behind by where the reader now
    /// works.
    LeaveWorktreeIntent,
    /// Move `session` to `destination`, as a Move picker chose.
    MoveTo {
        session: SessionReference,
        destination: MoveDestination,
    },
    /// Set `session` aside on the settled shelf, or bring it back among the
    /// active where `settled` is false, as a Sidebar row's menu asks. The
    /// listing moves as the Session catalog reports the change, to every
    /// Client alike.
    Settle {
        session: SessionReference,
        settled: bool,
    },
    /// Open the Diff Sheet on `0` in the open Session.
    OpenDiffSheet(ActivityId),
    /// Open the Diff Sheet from an entry in the Changes Section on the latest
    /// made File Change for `0`, with that file's history as the side list.
    OpenFileDiffSheet(PathBuf),
    /// Reveal `0` in the open Session's Transcript: close any open Diff Sheet,
    /// open whatever Turn Fold and Group hide the Activity's row, and report
    /// the row and unit keys to scroll to.
    RevealActivity(ActivityId),
    /// Shut the Diff Sheet.
    CloseDiffSheet,
    /// Step the open Diff Sheet's side-list selection by `0` (negative up,
    /// positive down).
    StepDiffSheet(i32),
    /// Select `0` in the open Diff Sheet's side list.
    SelectDiffSheetActivity(ActivityId),
    /// Switch the Diff Sheet between unified and side by side.
    SetDiffSheetLayout(DiffLayout),
    /// Ask again for one File Change's diffs after a failed read.
    RetryFileChangeDiff(ActivityId),
    /// Open the oldest pending Intervention, or cycle to the next pending one
    /// while one stands (`⌘I` / `Ctrl+I`).
    OpenIntervention,
    /// Open a specific pending Approval (e.g. from its Transcript row).
    OpenApproval(ApprovalId),
    /// Open a specific pending Questionnaire (e.g. from its Transcript row).
    OpenQuestionnaire(QuestionnaireId),
    /// Dismiss the standing Intervention (Approval or Questionnaire), leaving a
    /// way back on the composer line.
    DismissApproval,
    /// Dismiss the standing Intervention (Approval or Questionnaire), leaving a
    /// way back on the composer line.
    DismissIntervention,
    /// Apply an Approval navigation or decision command (`↑`, `↓`, `Return`,
    /// `1`–`4`).
    ApprovalCommand(SemanticCommandId),
    /// Submit `0` directly for the standing Approval (e.g. pressing a Decision
    /// button).
    SubmitApprovalDecision(Decision),
    /// Open the Diff Sheet on the standing Approval's gated File Change
    /// (`⌘Return` / `Ctrl+Return`).
    OpenApprovalDiffSheet,
    /// Move the highlighted choice on the current Question (`-1` up, `+1` down).
    QuestionnaireStepChoice(isize),
    /// Focus choice `0` on the current Question (e.g. via Tab).
    QuestionnaireFocusChoice(usize),
    /// Toggle/select choice `0` (or the current cursor if `None`) on the
    /// current Question.
    QuestionnaireToggleChoice(Option<usize>),
    /// Set the freeform written answer text for the current Question (redacted
    /// in `Debug` so secret answers never leak into logs or panic output).
    QuestionnaireSetText(QuestionText),
    /// Omit the current Question when permitted (`⌘O` / `Ctrl+O`).
    QuestionnaireOmit,
    /// Step back to the previous Question (`Shift+Return`).
    QuestionnaireBack,
    /// Advance to the next Question, or validate and submit the Answers on the
    /// last Question (`Return`).
    QuestionnaireAdvanceOrSubmit,
    /// Decline the standing Questionnaire (`⌘D` / `Ctrl+D`).
    QuestionnaireDecline,
    /// Stop a working Subagent (or a working Session a Sidekick has a hand in)
    /// immediately without asking first.
    StopSubagent(SessionReference),
    /// Move non-modal keyboard focus to `0` (whether requested by a Semantic
    /// Command or reported by the view after a press, Tab, or F6 moved toolkit
    /// focus into another surface).
    FocusSurface(FocusedSurface),
}

/// A Semantic Command that acts on a Session, as a key, a Slash Command, the
/// Command Palette or a menu asked for it, with what it names and what the
/// Client supplies beside it.
#[derive(Clone, Debug)]
pub struct SemanticSessionCommand {
    pub id: SemanticCommandId,
    pub subject: CommandSubject,
    pub context: CommandContext,
}

/// What a Semantic Command acting on a Session names beside its id.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum CommandSubject {
    /// The open Session as a whole.
    #[default]
    View,
    /// One settled Turn, as its Turn Fold's marker names it.
    Turn(TurnId),
    /// What was typed after the command's Slash Command: a Compaction's
    /// instructions, or where a Move goes.
    Text(String),
}

/// What a Client supplies beside a Semantic Command, read off what is still
/// the Client's own: where the Session's Server keeps its Sidekick Workspace.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandContext {
    /// Whether the open Session stands in its Server's Sidekick Workspace,
    /// which makes it a Sidekick's, one that never Moves.
    pub in_sidekick_workspace: bool,
}

impl SemanticSessionCommand {
    /// The command `id` on the open Session as a whole, with nothing
    /// supplied beside it.
    pub fn on_view(id: SemanticCommandId) -> Self {
        Self {
            id,
            subject: CommandSubject::View,
            context: CommandContext::default(),
        }
    }

    /// Whether the model carries out `id` through the entrance. These are the
    /// commands that act on the open Session or on how far its Transcript is
    /// opened, and beginning a Session anew from the Landing. Every other
    /// Semantic Command is still its Client's: those a terminal alone has,
    /// and those of a surface that has not moved to the model — the pickers,
    /// the overlays, the Sidebar, the Aside, the settings panel, Usage
    /// Metrics, pairing and Serving — each move with its surface. A Client
    /// dispatches by this, handing what it accepts to the entrance.
    pub const fn acts_on_session(id: SemanticCommandId) -> bool {
        SessionCommandKind::of(id).is_some()
    }
}

/// The Semantic Commands the model carries out, one each, so that a command
/// [`SemanticSessionCommand::acts_on_session`] accepts is one the model
/// handles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionCommandKind {
    FoldsToggle,
    GroupsToggle,
    TurnsToggle,
    TurnToggle,
    Compact,
    Move,
    New,
}

impl SessionCommandKind {
    const fn of(id: SemanticCommandId) -> Option<Self> {
        Some(match id {
            SemanticCommandId::TranscriptFoldsToggle => Self::FoldsToggle,
            SemanticCommandId::TranscriptGroupsToggle => Self::GroupsToggle,
            SemanticCommandId::TranscriptTurnsToggle => Self::TurnsToggle,
            SemanticCommandId::TranscriptTurnToggle => Self::TurnToggle,
            SemanticCommandId::SessionCompact => Self::Compact,
            SemanticCommandId::SessionMove => Self::Move,
            SemanticCommandId::SessionNew => Self::New,
            _ => return None,
        })
    }
}

impl CommandSubject {
    /// The text the command carries, where it carries any.
    fn into_text(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            Self::View | Self::Turn(_) => None,
        }
    }

    /// The Turn the command names, where it names one.
    fn turn(&self) -> Option<TurnId> {
        match self {
            Self::Turn(turn_id) => Some(*turn_id),
            Self::View | Self::Text(_) => None,
        }
    }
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
    CreateSession {
        attempt: CreationAttempt,
        request: CreateSessionRequest,
    },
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
    /// Settle `session`, or unsettle it where `settled` is false.
    SettleSession {
        session: SessionReference,
        settled: bool,
    },
    /// Report a root Session as Viewed, its Turn having Settled while it is
    /// open.
    ViewSession(SessionReference),
    ConfirmLandingAgentSelection(AgentSelection),
    UpdateAgentSelection {
        session: SessionReference,
        request: UpdateAgentSelectionRequest,
    },
    /// Submit `decision` for Approval `id` in `session`.
    SubmitDecision {
        session: SessionReference,
        id: ApprovalId,
        decision: Decision,
    },
    /// Submit `submission` (Answer or Decline) for Questionnaire `id` in
    /// `session`.
    SubmitQuestionnaire {
        session: SessionReference,
        id: QuestionnaireId,
        submission: QuestionnaireSubmission,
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
    /// Where the model carried the reader in place of the open Session it
    /// ended, a Remote Subagent whose Pairing ended while the Outlook faced
    /// another Server: the Session that spawned it, which the Client
    /// attaches.
    pub stepped_back: Option<SteppedBack>,
    /// What a lifecycle event said of the Client's own Server.
    pub lifecycle: Option<Lifecycle>,
    /// The route to attach again, where its attach failed while the
    /// Client's own Server, which every request goes through, was away and
    /// that Server now answers.
    pub reattach: Option<SessionReference>,
    /// The hydrated open Session whose live stream should immediately
    /// resubscribe (aborting any retry backoff) because its Remote just
    /// answered again.
    pub resubscribe: Option<SessionReference>,
    /// The problems a Server found in its configuration, where the event
    /// pushed Settings.
    pub diagnostics: Option<Vec<SettingsDiagnostic>>,
    /// Whether the Landing in view took the Agent Selection a Server said.
    pub landing_selection_taken: bool,
    /// The Origin an event says is newer than this Client.
    pub newer: Option<Outlook>,
    /// The Attachments the Landing no longer binds, where turning the
    /// Outlook left them behind.
    pub left_behind: LeftBehind,
    /// Whether a Server's event was news of the Server the Outlook is turned
    /// toward, which the Client's own surfaces take as that Server's rather
    /// than as a background Origin's.
    pub news_of_outlook: bool,
    /// The Session to open a Move picker on, where a Move named no path.
    pub opens_move_picker: Option<SessionReference>,
    /// File Change diffs the open Session now needs fetched from its Server.
    pub file_change_diffs: Vec<FileChangeDiffRequest>,
    /// What the Client's own Server's listing of its Remotes changed, where
    /// the event was one: each Remote gained, renamed or removed, for the
    /// Client to carry out ([`crate::remotes`]).
    pub remotes: Option<crate::remotes::RemotesChanged>,
    /// Which Remotes let this side do other than they did, and what of it
    /// moved, for a Client to follow in what it holds of its own.
    pub access_moved: crate::remote_access::AccessMoved,
    /// The Remote the Outlook was turned toward when its Pairing ended or it
    /// could not be spoken with: the model has already closed any open
    /// Session, moved its draft to the Landing, turned the Outlook to
    /// `Outlook::Local`, and raised the Notice.
    pub outlook_left_remote: Option<crate::remotes::OutlookLeftRemote>,
    /// Where this machine's Server answered as another build than before:
    /// Shaman was updated under this Client, which hands over to the new one.
    pub update_handoff: Option<crate::update::UpdateHandoff>,
    /// Whether this event restored an awaited queued-Prompt edit into the
    /// open Session's composer once the Server confirmed cancellation.
    pub edited_prompt: bool,
    /// Typed Notification calls raised (replacing any earlier call for that
    /// top-level Session) and standing Notifications withdrawn by this event.
    /// The TUI ignores these.
    pub notifications: Vec<NotificationChange>,
    /// Fixed-word Announcements about the open Session's state changes or
    /// arriving Interventions (E16). The desktop app speaks them; the TUI
    /// ignores them.
    pub announcements: Vec<Announcement>,
    /// The Transcript row and unit keys to scroll to after
    /// [`ReaderAct::RevealActivity`].
    pub revealed_activity: Option<RevealedActivity>,
}

/// The Session the model stepped back to from an open remote Subagent whose
/// Pairing ended, keeping the Outlook where it stood.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteppedBack {
    /// The Session now open, its attach still to ask.
    pub to: SessionReference,
    /// Whether it is a Subagent's own Session, which is attached without
    /// being reported Viewed.
    pub subagent: bool,
}

/// What an event that may end the open Session came to: the Session it
/// ended, where it ended one, and the claim it let go of, where one stood.
#[derive(Debug, Default)]
pub(crate) struct Ending {
    pub(crate) ended: Option<SessionReference>,
    pub(crate) released: Option<ProvisionalSession>,
}

impl Applied {
    /// Takes what an event's ending of the open Session came to.
    pub(crate) fn take_ending(&mut self, ending: Ending) {
        self.ended = ending.ended;
        self.released = ending.released;
    }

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
    /// Opens `target` as the reader asked, its tree asked through `tree`
    /// where given.
    fn open_from_reader(
        &mut self,
        target: SessionReference,
        tree: Option<SessionReference>,
        moment: Instant,
    ) -> Applied {
        self.keys.focus_surface(FocusedSurface::Main);
        self.aside_focus.clear();
        let previous = self.open().route().cloned();
        let notifications = self
            .notifications_mut()
            .on_open_session(&target, previous.as_ref());
        self.note_subagent_tree_opened(&target, tree.as_ref(), moment);
        Applied {
            notifications,
            ..Applied::releasing(self.open_session(target, moment))
        }
    }

    /// Takes one event and says what it came to.
    pub fn apply(&mut self, event: ClientEvent) -> Result<Applied, UpdateRefused> {
        // A Client turns its Sidebar after the model has taken the event that
        // turned it, so what it follows is read both before and after.
        self.note_remotes_no_longer_followed();
        let is_created = matches!(event, ClientEvent::SessionCreated { .. });
        let mut applied = self.apply_event(event)?;
        // An Agent chosen is what a Worktree wanted for an issue waits on.
        self.intend_worktree_for_issue();
        self.note_remotes_no_longer_followed();
        let newly_created = is_created && !applied.detached;
        applied.announcements = self.observe_announcements(newly_created);
        Ok(applied)
    }

    fn apply_event(&mut self, event: ClientEvent) -> Result<Applied, UpdateRefused> {
        Ok(match event {
            ClientEvent::Reader(act) => self.apply_act(act),
            ClientEvent::Tick(moment) => {
                self.take_tick(moment);
                let open_route = self.open().route().cloned();
                let setting = self.settings().notifications.events;
                let notifications =
                    self.notifications_mut()
                        .flush_held(moment, open_route.as_ref(), setting);
                Applied {
                    notifications,
                    ..Applied::default()
                }
            }
            ClientEvent::Session { event, moment } => {
                let is_snapshot = matches!(event, SessionEvent::Snapshot(_));
                let released = self
                    .session_event_releases_claim(&event)
                    .then(|| self.provisional().cloned())
                    .flatten();
                let taken = self.take_landing(event)?;
                // The update came from the Server the open Session lives on,
                // which a remote Subagent opened inside a tree spanning
                // Servers keeps apart from the Outlook; passing over an
                // unknown change says that Server is newer than this build,
                // whether or not the rest of it lands.
                if taken.passed_over_a_change
                    && let Outlook::Remote(name) = self.open_origin().clone()
                {
                    self.notices_mut().receive_newer_remote(&name);
                }
                self.settle_landing(&taken, moment);
                self.note_open_snapshot_for_subagents();
                let edited_prompt = self.take_edited_prompt();
                if is_snapshot && taken.landed {
                    self.reconcile_interventions_authoritative();
                } else {
                    self.reconcile_interventions();
                }
                let file_change_diffs = if taken.landed {
                    self.reconcile_file_change_diffs()
                } else {
                    Vec::new()
                };
                let hydrated = taken.hydrated.is_some();
                let mut applied = Applied {
                    released,
                    file_change_diffs,
                    edited_prompt,
                    ..Applied::landed(taken)
                };
                if let ClientTransition::ViewSession(ref session) = applied.transition
                    && !self.notifications().has_attention()
                    && self.open().route() == Some(session)
                {
                    self.notifications_mut().note_own_unfocused_view(session);
                }
                if hydrated && let Some(open) = self.open().route().cloned() {
                    applied
                        .notifications
                        .extend(self.notifications_mut().on_open_session(&open, None));
                }
                applied
            }
            ClientEvent::SessionAttached { snapshot, moment } => {
                let released = self.provisional().cloned();
                let taken = self.take_attached(*snapshot)?;
                self.settle_landing(&taken, moment);
                self.note_open_snapshot_for_subagents();
                let edited_prompt = self.take_edited_prompt();
                self.reconcile_interventions_authoritative();
                let file_change_diffs = if taken.landed {
                    self.reconcile_file_change_diffs()
                } else {
                    Vec::new()
                };
                let hydrated = taken.hydrated.is_some();
                let mut applied = Applied {
                    released: released.filter(|_| self.provisional().is_none()),
                    file_change_diffs,
                    edited_prompt,
                    ..Applied::landed(taken)
                };
                if let ClientTransition::ViewSession(ref session) = applied.transition
                    && !self.notifications().has_attention()
                    && self.open().route() == Some(session)
                {
                    self.notifications_mut().note_own_unfocused_view(session);
                }
                if hydrated && let Some(open) = self.open().route().cloned() {
                    applied
                        .notifications
                        .extend(self.notifications_mut().on_open_session(&open, None));
                }
                applied
            }
            ClientEvent::SessionAttachFailed(failure) => {
                let open_origin = self.open_origin().clone();
                self.set_session_refreshing(open_origin, false);
                let mut applied = Applied::default();
                applied.take_ending(self.take_attach_failure(&failure));
                applied
            }
            ClientEvent::OpeningLoadingDelayElapsed(moment) => {
                self.open_mut().loading_delay_elapsed(moment);
                Applied::default()
            }
            ClientEvent::SubagentTree { through, event } => {
                let through = self.remotes().resolve_reference(&through);
                self.receive_subagent_tree(through, event);
                Applied::default()
            }
            ClientEvent::TreeLoadingDelayElapsed => Applied::default(),
            ClientEvent::AttentionChanged(has_attention) => {
                let open_route = self.open().route().cloned();
                let notifications = self
                    .notifications_mut()
                    .set_attention(has_attention, open_route.as_ref());
                Applied {
                    notifications,
                    ..Applied::default()
                }
            }
            ClientEvent::NotificationHoldElapsed(moment) => {
                let open_route = self.open().route().cloned();
                let setting = self.settings().notifications.events;
                let notifications =
                    self.notifications_mut()
                        .flush_held(moment, open_route.as_ref(), setting);
                Applied {
                    notifications,
                    ..Applied::default()
                }
            }
            ClientEvent::SessionsListed {
                request,
                sessions,
                moment,
            } => {
                let open_route = self.open().route().cloned();
                let setting = self.settings().notifications.events;
                let notifications = self.notifications_mut().take_sessions_listed(
                    &request,
                    sessions,
                    open_route.as_ref(),
                    setting,
                    moment,
                );
                Applied {
                    notifications,
                    ..Applied::default()
                }
            }
            ClientEvent::SessionListingFailed { request, error } => {
                self.notifications_mut().fail_listing(&request, error);
                Applied::default()
            }
            // What a Server says may leave nothing for the composer's mode to
            // hold, so it is settled once the event is taken.
            ClientEvent::Lifecycle { event, moment } => {
                // A Server shutting down answers no opening.
                if matches!(*event, ManagedEvent::ServerShutdown(_)) {
                    self.open_mut().stop_loading();
                }
                self.take_checkouts_and_paths(&Outlook::Local, &event);
                self.take_workspace_news(&Outlook::Local, &event);
                self.take_issue_links(&Outlook::Local, &event);
                self.take_work_news(&Outlook::Local, &event);
                let news = self.take_lifecycle_event(&event, moment);
                self.settle_composer_mode(moment);
                self.reconcile_interventions();
                news
            }
            ClientEvent::Catalog {
                origin,
                event,
                moment,
            } => {
                self.take_checkouts_and_paths(&origin, &event);
                self.take_workspace_news(&origin, &event);
                self.take_issue_links(&origin, &event);
                self.take_work_news(&origin, &event);
                let mut news = self.take_catalog_event(&origin, &event, moment);
                if self.note_catalog_access(&origin, &event) {
                    self.settle_access(moment, &mut news);
                }
                self.settle_composer_mode(moment);
                self.reconcile_interventions();
                news
            }
            ClientEvent::SettingsReported(snapshot) => {
                let (diagnostics, notifications) = self.take_settings(*snapshot);
                self.notices_mut()
                    .receive_settings_diagnostics(&diagnostics);
                let file_change_diffs = self.reconcile_file_change_diffs();
                Applied {
                    diagnostics: Some(diagnostics),
                    notifications,
                    file_change_diffs,
                    ..Applied::default()
                }
            }
            ClientEvent::ReconnectingElapsed(origin) => {
                self.present_reconnecting(&origin);
                Applied::default()
            }
            ClientEvent::GraceElapsed(origin) => {
                self.present_recovery(&origin);
                Applied::default()
            }
            ClientEvent::SessionRefreshing { origin, refreshing } => {
                self.set_session_refreshing(origin, refreshing);
                Applied::default()
            }
            ClientEvent::OriginGone(origin) => {
                self.end_recovery(&origin);
                Applied::default()
            }
            ClientEvent::PairingEnded(origin) => {
                self.forget_checkouts_and_paths(&origin);
                self.end_pairing(&origin);
                let notifications = self.notifications_mut().purge_origin(&origin);
                Applied {
                    notifications,
                    ..Applied::default()
                }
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
                let session = self.remotes().resolve_reference(&session);
                self.take_admission(&session, prompt_id);
                Applied::default()
            }
            ClientEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => {
                let session = self.remotes().resolve_reference(&session);
                self.take_admission_failure(&session, prompt_id, error)
            }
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
                failure,
            } => self.take_preparation_failure(attempt, prompt_id, failure),
            ClientEvent::SessionCreated { snapshot, moment } => {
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
                self.settle_landing(&taken, moment);
                self.note_open_snapshot_for_subagents();
                self.reconcile_interventions_authoritative();
                let transition = self.send_held_interrupt(claim.as_ref());
                let notifications = self
                    .open()
                    .route()
                    .cloned()
                    .map(|open| self.notifications_mut().on_open_session(&open, None))
                    .unwrap_or_default();
                Applied {
                    transition,
                    released: claim,
                    taken: Some(taken),
                    notifications,
                    ..Applied::default()
                }
            }
            ClientEvent::SessionCreationFailed {
                attempt,
                prompt_id,
                code,
                error,
            } => self.take_creation_failure(attempt, prompt_id, code, error),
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
                let session = self.remotes().resolve_reference(&session);
                self.take_move_outcome(&session, *outcome);
                Applied::default()
            }
            ClientEvent::SessionMoveFailed { session, error } => {
                let session = self.remotes().resolve_reference(&session);
                self.take_move_refusal(&session, error);
                Applied::default()
            }
            ClientEvent::SessionSettled { session } => {
                let session = self.remotes().resolve_reference(&session);
                if !self.leaves_on_settlement(&session) {
                    return Ok(Applied::default());
                }
                let (left, released) = self.open_landing();
                Applied {
                    left,
                    released,
                    ..Applied::default()
                }
            }
            ClientEvent::PromptCancelFailed {
                session,
                prompt_id,
                error,
            } => {
                let session = self.remotes().resolve_reference(&session);
                self.take_prompt_cancel_failure(&session, prompt_id, error);
                Applied::default()
            }
            ClientEvent::SessionOperationFailed { asked_from, error } => {
                let asked_from = asked_from
                    .as_ref()
                    .map(|session| self.remotes().resolve_reference(session));
                self.take_operation_failure(asked_from.as_ref(), error);
                Applied::default()
            }
            ClientEvent::FileChangeDiffsRead {
                session,
                activity_id,
                revision,
                result,
            } => {
                let session = self.remotes().resolve_reference(&session);
                Applied {
                    file_change_diffs: self
                        .take_file_change_diffs_read(session, activity_id, revision, result)
                        .into_iter()
                        .collect(),
                    ..Applied::default()
                }
            }
            ClientEvent::ApprovalSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
                moment,
            } => {
                let session = self.remotes().resolve_reference(&session);
                let file_change_diffs =
                    self.reconcile_approval_submission(session, id, snapshot, error, moment)?;
                let edited_prompt = self.take_edited_prompt();
                Applied {
                    file_change_diffs,
                    edited_prompt,
                    ..Applied::default()
                }
            }
            ClientEvent::QuestionnaireSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
                moment,
            } => {
                let session = self.remotes().resolve_reference(&session);
                let file_change_diffs =
                    self.reconcile_questionnaire_submission(session, id, snapshot, error, moment)?;
                let edited_prompt = self.take_edited_prompt();
                Applied {
                    file_change_diffs,
                    edited_prompt,
                    ..Applied::default()
                }
            }
        })
    }

    fn apply_act(&mut self, act: ReaderAct) -> Applied {
        match act {
            ReaderAct::Submit { delivery, landing } => {
                self.keys.focus_surface(FocusedSurface::Main);
                let (transition, outcome) = self.submit(delivery, &landing);
                Applied {
                    transition,
                    submitted: Some(outcome),
                    ..Applied::default()
                }
            }
            ReaderAct::RetryClaim { landing } => {
                let (transition, outcome) = self.retry_claim(&landing);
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
                self.subagent_picker.close();
                self.keys.focus_surface(FocusedSurface::Main);
                self.open_queued_prompts();
                Applied::default()
            }
            ReaderAct::SelectQueuedPrompt(step) => {
                self.select_queued_prompt(step);
                Applied::default()
            }
            ReaderAct::PromoteSelectedPrompt => self
                .apply_queued_prompt_act(Self::take_selected_to_promote, |session, prompt_id| {
                    ClientTransition::PromotePrompt { session, prompt_id }
                }),
            ReaderAct::CancelSelectedPrompt => self
                .apply_queued_prompt_act(Self::take_selected_to_cancel, |session, prompt_id| {
                    ClientTransition::CancelPrompt { session, prompt_id }
                }),
            ReaderAct::EditSelectedPrompt => self
                .apply_queued_prompt_act(Self::take_selected_to_edit, |session, prompt_id| {
                    ClientTransition::CancelPrompt { session, prompt_id }
                }),
            ReaderAct::PromoteQueuedPrompt(prompt_id) => self.apply_queued_prompt_act(
                |model| model.promote_queued_prompt(prompt_id),
                |session, prompt_id| ClientTransition::PromotePrompt { session, prompt_id },
            ),
            ReaderAct::CancelQueuedPrompt(prompt_id) => self.apply_queued_prompt_act(
                |model| model.cancel_queued_prompt(prompt_id),
                |session, prompt_id| ClientTransition::CancelPrompt { session, prompt_id },
            ),
            ReaderAct::EditQueuedPrompt(prompt_id) => self.apply_queued_prompt_act(
                |model| model.edit_queued_prompt(prompt_id),
                |session, prompt_id| ClientTransition::CancelPrompt { session, prompt_id },
            ),
            ReaderAct::RequestInterrupt(moment) => {
                self.request_interrupt(moment);
                Applied::default()
            }
            ReaderAct::ConfirmInterrupt(moment) => match self.confirm_interrupt(moment) {
                Interrupted::Nothing => Applied::default(),
                Interrupted::Withdrew(claim) => Applied::releasing(Some(*claim)),
                Interrupted::Session(session) => {
                    Applied::asking(ClientTransition::InterruptSession { session })
                }
            },
            ReaderAct::Command(command) => self.take_command(command),
            ReaderAct::Press(unit) => {
                let opened = match unit {
                    PressedUnit::Activity { activity_id, .. } => Some(activity_id),
                    PressedUnit::Group { .. } => None,
                };
                self.disclose(Unfolding::Press(unit));
                let file_change_diffs = opened
                    .filter(|&activity_id| {
                        self.open()
                            .snapshot()
                            .and_then(|snapshot| {
                                snapshot
                                    .activities
                                    .iter()
                                    .find(|activity| activity.id() == activity_id)
                            })
                            .is_some_and(|activity| {
                                self.fold_step(activity) == FoldStep::Expanded
                                    && self.file_change_can_open(activity)
                            })
                    })
                    .and_then(|activity_id| self.request_file_change_diffs(activity_id, false))
                    .into_iter()
                    .collect();
                Applied {
                    file_change_diffs,
                    ..Applied::default()
                }
            }
            ReaderAct::OpenSession(target, moment) => self.open_from_reader(target, None, moment),
            ReaderAct::OpenInTree {
                session,
                tree,
                moment,
            } => self.open_from_reader(session, Some(tree), moment),
            ReaderAct::TurnOutlook(outlook) => {
                self.subagent_picker.close();
                let applied = self.turn_outlook(outlook);
                self.note_left_behind_attachments(&applied.left_behind.in_draft);
                applied
            }
            ReaderAct::LeaveWorktreeIntent => Applied::releasing(self.leave_worktree_intent()),
            ReaderAct::MoveTo {
                session,
                destination,
            } => {
                if self.refuse_act_on(&session.origin) {
                    Applied::default()
                } else {
                    Applied::asking(self.move_session(session, destination))
                }
            }
            ReaderAct::Settle { session, settled } => {
                if self.refuse_act_on(&session.origin) {
                    Applied::default()
                } else {
                    Applied::asking(ClientTransition::SettleSession { session, settled })
                }
            }
            ReaderAct::OpenDiffSheet(activity_id) => Applied {
                file_change_diffs: self.open_diff_sheet(activity_id).into_iter().collect(),
                ..Applied::default()
            },
            ReaderAct::OpenFileDiffSheet(path) => Applied {
                file_change_diffs: self.open_file_diff_sheet(path).into_iter().collect(),
                ..Applied::default()
            },
            ReaderAct::RevealActivity(activity_id) => {
                let revealed_activity = self.reveal_activity(activity_id);
                self.keys.focus_surface(FocusedSurface::Main);
                Applied {
                    revealed_activity,
                    ..Applied::default()
                }
            }
            ReaderAct::CloseDiffSheet => {
                self.close_diff_sheet();
                self.keys.focus_surface(FocusedSurface::Main);
                Applied::default()
            }
            ReaderAct::StepDiffSheet(delta) => Applied {
                file_change_diffs: self.step_diff_sheet(delta).into_iter().collect(),
                ..Applied::default()
            },
            ReaderAct::SelectDiffSheetActivity(activity_id) => Applied {
                file_change_diffs: self
                    .select_diff_sheet_activity(activity_id)
                    .into_iter()
                    .collect(),
                ..Applied::default()
            },
            ReaderAct::SetDiffSheetLayout(layout) => {
                self.set_diff_sheet_layout(layout);
                Applied::default()
            }
            ReaderAct::RetryFileChangeDiff(activity_id) => Applied {
                file_change_diffs: self
                    .request_file_change_diffs(activity_id, true)
                    .into_iter()
                    .collect(),
                ..Applied::default()
            },
            ReaderAct::OpenIntervention => {
                let file_change_diffs = self.open_or_cycle_intervention().into_iter().collect();
                if self.has_open_intervention() {
                    self.keys.focus_surface(FocusedSurface::Main);
                    self.aside_focus.clear();
                }
                Applied {
                    file_change_diffs,
                    ..Applied::default()
                }
            }
            ReaderAct::OpenApproval(id) => {
                let file_change_diffs = self.open_specific_approval(id).into_iter().collect();
                if self.open_approval().is_some() {
                    self.keys.focus_surface(FocusedSurface::Main);
                    self.aside_focus.clear();
                }
                Applied {
                    file_change_diffs,
                    ..Applied::default()
                }
            }
            ReaderAct::OpenQuestionnaire(id) => {
                if self.open_specific_questionnaire(id) {
                    self.keys.focus_surface(FocusedSurface::Main);
                    self.aside_focus.clear();
                }
                Applied::default()
            }
            ReaderAct::DismissApproval | ReaderAct::DismissIntervention => {
                self.dismiss_intervention();
                self.keys.focus_surface(FocusedSurface::Main);
                Applied::default()
            }
            ReaderAct::ApprovalCommand(command) => {
                Applied::asking(self.approval_command(command).map_or(
                    ClientTransition::Continue,
                    |(session, id, decision)| ClientTransition::SubmitDecision {
                        session,
                        id,
                        decision,
                    },
                ))
            }
            ReaderAct::SubmitApprovalDecision(decision) => {
                Applied::asking(self.submit_approval_decision(decision).map_or(
                    ClientTransition::Continue,
                    |(session, id, decision)| ClientTransition::SubmitDecision {
                        session,
                        id,
                        decision,
                    },
                ))
            }
            ReaderAct::OpenApprovalDiffSheet => Applied {
                file_change_diffs: self.open_approval_diff_sheet().into_iter().collect(),
                ..Applied::default()
            },
            ReaderAct::QuestionnaireStepChoice(delta) => {
                self.questionnaire_step_choice(delta);
                Applied::default()
            }
            ReaderAct::QuestionnaireFocusChoice(index) => {
                self.questionnaire_focus_choice(index);
                Applied::default()
            }
            ReaderAct::QuestionnaireToggleChoice(index) => {
                self.questionnaire_toggle_choice(index);
                Applied::default()
            }
            ReaderAct::QuestionnaireSetText(text) => {
                self.questionnaire_set_text(text.into_inner());
                Applied::default()
            }
            ReaderAct::QuestionnaireOmit => {
                self.questionnaire_omit();
                Applied::default()
            }
            ReaderAct::QuestionnaireBack => {
                self.questionnaire_back();
                Applied::default()
            }
            ReaderAct::QuestionnaireAdvanceOrSubmit => {
                Applied::asking(self.questionnaire_advance_or_submit().map_or(
                    ClientTransition::Continue,
                    |(session, id, submission)| ClientTransition::SubmitQuestionnaire {
                        session,
                        id,
                        submission,
                    },
                ))
            }
            ReaderAct::QuestionnaireDecline => {
                Applied::asking(self.questionnaire_decline().map_or(
                    ClientTransition::Continue,
                    |(session, id, submission)| ClientTransition::SubmitQuestionnaire {
                        session,
                        id,
                        submission,
                    },
                ))
            }
            ReaderAct::StopSubagent(session) => {
                if self.refuse_act_on(&session.origin) {
                    Applied::default()
                } else {
                    Applied::asking(ClientTransition::InterruptSession { session })
                }
            }
            ReaderAct::FocusSurface(surface) => {
                self.keys.focus_surface(surface);
                if surface != FocusedSurface::Aside {
                    self.aside_focus.clear();
                }
                if surface != FocusedSurface::Main {
                    self.subagent_picker.close();
                }
                Applied::default()
            }
        }
    }

    /// Refuses a queued-Prompt act where nothing done to the open Session
    /// reaches it, its Remote not answering or not letting this side operate
    /// Sessions, or runs `take` and builds its `ClientTransition`.
    fn apply_queued_prompt_act(
        &mut self,
        take: impl FnOnce(&mut Self) -> Option<(SessionReference, PromptId)>,
        build: impl FnOnce(SessionReference, PromptId) -> ClientTransition,
    ) -> Applied {
        if self.refuse_act_on_open_session() {
            return Applied::default();
        }
        Applied::asking(
            take(self).map_or(ClientTransition::Continue, |(session, prompt_id)| {
                build(session, prompt_id)
            }),
        )
    }

    /// Carries out a Semantic Command that acts on a Session, and does
    /// nothing for any other, which is its Client's. A command that changes
    /// how the Transcript is opened, compacts or Moves gives the keys back to
    /// the draft, in the order each always has.
    fn take_command(&mut self, command: SemanticSessionCommand) -> Applied {
        let SemanticSessionCommand {
            id,
            subject,
            context,
        } = command;
        let Some(kind) = SessionCommandKind::of(id) else {
            return Applied::default();
        };
        match kind {
            SessionCommandKind::FoldsToggle => {
                if let CommandAvailability::Unavailable(reason) = self.command_availability(
                    SemanticCommandId::TranscriptFoldsToggle,
                    &AvailabilityContext::for_desktop(),
                ) {
                    self.say(reason);
                    self.close_composer_mode();
                    return Applied::default();
                }
                self.disclose(Unfolding::ToggleFoldPosture);
                self.close_composer_mode();
                let expanded: Vec<ActivityId> = self
                    .open()
                    .snapshot()
                    .into_iter()
                    .flat_map(|snapshot| &snapshot.activities)
                    .filter(|activity| {
                        self.fold_step(activity) == FoldStep::Expanded
                            && self.file_change_can_open(activity)
                    })
                    .map(shaman_protocol::Activity::id)
                    .collect();
                let file_change_diffs = expanded
                    .into_iter()
                    .filter_map(|id| self.request_file_change_diffs(id, false))
                    .collect();
                Applied {
                    file_change_diffs,
                    ..Applied::default()
                }
            }
            SessionCommandKind::GroupsToggle => {
                if let CommandAvailability::Unavailable(reason) = self.command_availability(
                    SemanticCommandId::TranscriptGroupsToggle,
                    &AvailabilityContext::for_desktop(),
                ) {
                    self.say(reason);
                    self.close_composer_mode();
                    return Applied::default();
                }
                self.disclose(Unfolding::ToggleGroupPosture);
                self.close_composer_mode();
                Applied::default()
            }
            SessionCommandKind::TurnsToggle => {
                self.disclose(Unfolding::ToggleTurnPosture);
                self.close_composer_mode();
                Applied::default()
            }
            // The Turn is the command's subject, so an invocation that names
            // none has no Turn to flip and leaves the view where it is.
            SessionCommandKind::TurnToggle => {
                if let Some(turn_id) = subject.turn() {
                    self.disclose(Unfolding::ToggleTurn(turn_id));
                }
                Applied::default()
            }
            // What was typed after `/compact` is the instructions for the
            // summary; a bare `/compact` names none.
            SessionCommandKind::Compact => {
                self.close_composer_mode();
                Applied::asking(self.compact(subject.into_text()))
            }
            // What was typed after `/move` is the destination, read by the
            // Session's Server; a bare `/move` names none, and opens the Move
            // picker.
            SessionCommandKind::Move => {
                self.close_composer_mode();
                let (transition, opens_move_picker) = self.move_open_session(
                    subject.into_text().map(PathBuf::from),
                    context.in_sidekick_workspace,
                );
                Applied {
                    transition,
                    opens_move_picker,
                    ..Applied::default()
                }
            }
            SessionCommandKind::New => {
                self.subagent_picker.close();
                self.keys.focus_surface(FocusedSurface::Main);
                self.aside_focus.clear();
                let (left, released) = self.open_landing();
                Applied {
                    left,
                    released,
                    ..Applied::default()
                }
            }
        }
    }
}
