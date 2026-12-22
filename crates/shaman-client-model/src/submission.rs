//! What a reader asks of a Session from its composer, as one Client holds it
//! until the Session says what became of it: the Prompt on its way, those
//! refused and waiting to be found admitted after all, the Prompts it admitted
//! and follows to the end, the Prompts it asked a Session to withdraw and is
//! owed back, and the Provisional Session it draws from the Landing's first
//! Prompt until the Server answers with the Session it made. What a Session
//! gives back goes to the draft it was written in, by the rule a withdrawn
//! Prompt has: into the draft where it is empty, otherwise into that
//! composer's Prompt history.
//!
//! Nothing a Session says of a Prompt names the Client that wrote it, so a
//! Client knows its own by remembering them: each Prompt it admitted, steer or
//! queued, is followed by its identity until its Session delivers or withdraws
//! it. A Prompt another Client wrote is never followed here, and is shown as
//! its Session reports it.
//!
//! The composer line is held here too: the one place a Client says what the
//! composer cannot do as things stand, or what became of something asked of
//! it.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use shaman_protocol::{
    ApprovalPosture, CreateSessionRequest, ExecutionDirectory, ExecutionDirectoryStatus,
    InitialPrompt, IssueLinkRequest, Origin, PreparationId, PrepareCheckoutRequest, Prompt,
    PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionId, SessionPullRequestLink,
    SessionReference, SessionSnapshot,
};

use crate::draft::DraftKey;

#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod waiting_steer_tests;

/// One spawned preparation of a Worktree, distinct from the stable Prompt and
/// Preparation identities so an interrupted task cannot answer a retry. It is
/// a count of the attempts this Client has made, never reused while it runs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PreparationAttempt(u64);

impl PreparationAttempt {
    pub(crate) fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The attempt a Client carried as this count.
    pub const fn from_count(count: u64) -> Self {
        Self(count)
    }

    /// The count a Client carries the attempt as.
    pub const fn count(self) -> u64 {
        self.0
    }
}

/// One spawned creation of a Session, distinct from the stable Prompt identity
/// so a delayed failure from an earlier attempt cannot abort a retry. It is a
/// count of the attempts this Client has made, never reused while it runs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CreationAttempt(u64);

impl CreationAttempt {
    pub(crate) fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The attempt a Client carried as this count.
    pub const fn from_count(count: u64) -> Self {
        Self(count)
    }

    /// The count a Client carries the attempt as.
    pub const fn count(self) -> u64 {
        self.0
    }
}

/// Where the Landing stands as a Prompt is submitted from it: what the
/// Provisional Session it begins draws its location from, and what a Session
/// begun from it is asked for. The Landing's location stays the Client's
/// until its surface moves to the model, so a Client hands it in.
#[derive(Clone, Debug)]
pub struct LandingPlace {
    /// The Execution Directory the Landing works in, where it names one.
    pub execution_directory: Option<PathBuf>,
    /// Whether that directory can be worked in, as its Server last said.
    pub execution_status: ExecutionDirectoryStatus,
    /// The Worktree the Landing intends a Session to begin in, where it does.
    pub new_worktree: Option<PrepareCheckoutRequest>,
    /// What a Prompt submitted from here waits for, as its reader is told it.
    pub held: Option<String>,
}

/// The Session view a client draws from the moment the Landing's first Prompt
/// is submitted until the Server answers with the Session it made.
///
/// Everything in it is this client's own knowledge: the Prompt as the user
/// Message it will become, the Title that Prompt gives, and a Working Indicator
/// with no elapsed time, because only the Server knows when Working began. It
/// is never listed in the Sidebar and leaves no highlight there, and the real
/// Session replaces it in place when it arrives.
#[derive(Clone, Debug)]
pub struct ProvisionalSession {
    /// A local identity, held only so the Transcript projection and the render
    /// slots have the Session id they are shaped around. It never leaves this
    /// client and is never the created Session's own.
    session_id: SessionId,
    prompt: InitialPrompt,
    /// The Worktree prepared for this Session, once one has been. A retry uses
    /// it rather than preparing again: a claim never makes two.
    prepared: Option<Prepared>,
    /// The Approval Posture override chosen on the Landing for this beginning,
    /// if any, so the Provisional Session's reading names it and every retry
    /// sends the same posture.
    approval_posture: Option<ApprovalPosture>,
    /// The issues the Session is begun from, which it is linked to as it is
    /// created.
    linked_issues: Vec<IssueLinkRequest>,
    /// The pull requests it is begun from, linked to it likewise.
    linked_pull_requests: Vec<SessionPullRequestLink>,
    state: ClaimState,
    phase: ProvisionalSessionPhase,
    /// Whether the Client has already automatically retried this beginning once
    /// after its Remote stopped answering.
    auto_retried: bool,
    /// Whether its Remote refused it for what this side may not do there.
    forbidden: bool,
}

/// Where a Provisional Session's claim is, which is one reading rather than
/// two: a claim cannot be both waiting on an answer and refused, and an
/// interrupt can only be owed by a claim that is still waiting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaimState {
    /// Asked for and not answered — Working, as far as this client can say.
    /// `interrupt_intent` is a confirmed interrupt with nowhere to go yet: it
    /// waits here and travels with the Session's arrival.
    Claimed { interrupt_intent: bool },
    /// Refused by the Server, the reason standing where the Working Indicator
    /// was until the reader retries.
    Refused { error: String },
    /// The Remote stopped answering before the Session began: the Provisional
    /// Session keeps the view with its row reading
    /// `"<remote> stopped answering before this session began."` and `"Try again"`
    /// disabled while the Remote is Unreachable. When the Remote answers, the
    /// Client asks again by itself once (`auto_retried == false`); a second
    /// interruption leaves manual `"Try again"` enabled once the Remote answers.
    WaitingForRemote { remote: String, auto_retried: bool },
}

/// What a Provisional Session whose creation its Server refused says where
/// its Working Indicator was, `error` being the Server's reason; each Client
/// says after it how to retry in its own keys.
pub fn creation_refused(error: &str) -> String {
    format!("Could not create session: {error}")
}

/// What a Provisional Session says where its Working Indicator was when its
/// Remote `remote` stopped answering before the Session began.
pub fn creation_stopped_answering(remote: &str) -> String {
    format!("{remote} stopped answering before this session began.")
}

/// What a Provisional Session that is still claimed waits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProvisionalSessionPhase {
    PreparingWorktree,
    CreatingSession,
}

/// A Worktree a Server prepared for a Provisional Session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Prepared {
    pub id: PreparationId,
    pub destination: ExecutionDirectory,
    /// Whether the Worktree is ready for the Session to begin in.
    pub ready: bool,
}

impl ProvisionalSession {
    /// The local identity the claim is drawn under.
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// The Prompt the claim was made with.
    pub fn prompt(&self) -> &InitialPrompt {
        &self.prompt
    }

    /// The Approval Posture override chosen on the Landing for this beginning,
    /// or `None` when the Session begins following its Provider's Setting.
    pub fn approval_posture(&self) -> Option<ApprovalPosture> {
        self.approval_posture.clone()
    }

    /// The issues the Session is begun from.
    pub fn linked_issues(&self) -> &[IssueLinkRequest] {
        &self.linked_issues
    }

    /// The pull requests the Session is begun from.
    pub fn linked_pull_requests(&self) -> &[SessionPullRequestLink] {
        &self.linked_pull_requests
    }

    /// Where the claim is.
    pub fn state(&self) -> &ClaimState {
        &self.state
    }

    /// What the claim waits on.
    pub fn phase(&self) -> ProvisionalSessionPhase {
        self.phase
    }

    /// Whether the Server refused the Session claimed.
    pub fn refused(&self) -> bool {
        matches!(self.state, ClaimState::Refused { .. })
    }

    /// Whether the claim is waiting because its Remote stopped answering before
    /// the Session began.
    pub fn waiting_for_remote(&self) -> Option<&str> {
        match &self.state {
            ClaimState::WaitingForRemote { remote, .. } => Some(remote.as_str()),
            ClaimState::Claimed { .. } | ClaimState::Refused { .. } => None,
        }
    }

    /// Whether this Provisional Session can be manually retried right now when
    /// its Origin is answering (`Refused`, or `WaitingForRemote` after the one
    /// automatic retry has already been spent). One refused for what this side
    /// may not do there is not worth asking for again as it was.
    pub fn can_manual_retry(&self) -> bool {
        !self.is_forbidden()
            && matches!(
                self.state,
                ClaimState::Refused { .. }
                    | ClaimState::WaitingForRemote {
                        auto_retried: true,
                        ..
                    }
            )
    }

    /// Whether the Remote refused it for what this side may not do there. Its
    /// Prompt is the reader's again at once, to send where it is allowed.
    pub fn is_forbidden(&self) -> bool {
        self.forbidden && self.refused()
    }

    /// Whether the Client has already asked this Remote beginning again once
    /// automatically.
    pub const fn auto_retried(&self) -> bool {
        self.auto_retried
    }

    /// Whether the reader confirmed an interrupt the claim holds until its
    /// Session arrives.
    pub const fn interrupt_intent(&self) -> bool {
        matches!(
            self.state,
            ClaimState::Claimed {
                interrupt_intent: true
            }
        )
    }

    /// The Worktree prepared for the claim, where one is.
    pub(crate) fn prepared(&self) -> Option<&Prepared> {
        self.prepared.as_ref()
    }
}

/// Why a Worktree preparation's request failed outright.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparationFailure {
    /// Why, in the words the reader is shown.
    pub error: String,
    /// Whether no Server was reached to answer it: the request was cut off
    /// with this machine's own Server, which every request goes through,
    /// rather than refused.
    pub server_not_reached: bool,
    /// Whether the Remote refused it for what this side may not do there.
    pub forbidden: bool,
}

impl PreparationFailure {
    /// A preparation a Server refused, or that failed for `error` otherwise
    /// than for want of a Server to reach.
    pub fn other(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            server_not_reached: false,
            forbidden: false,
        }
    }
}

/// A Prompt on its way: the draft it was written in, where it goes, and the
/// Worktree preparation it waits on, where it does.
#[derive(Clone, Debug)]
pub(crate) struct PendingSubmission {
    pub(crate) source: DraftKey,
    pub(crate) target: SubmissionTarget,
    pub(crate) prompt: InitialPrompt,
    preparation: Option<PreparationAsked>,
    creation: Option<CreationAsked>,
}

/// A Session a Prompt on its way asked for, as it was asked, so that a Server
/// that went before it answered can be asked about it again: the request
/// carries the identity the Session is to have, so asking again begins no
/// second Session.
#[derive(Clone, Debug)]
struct CreationAsked {
    attempt: CreationAttempt,
    request: CreateSessionRequest,
    /// The Server asked.
    origin: Origin,
    /// Whether the run that asked it ended before it was answered, so that it
    /// is asked again of the Server that answers next.
    cut_off: bool,
}

/// A Worktree preparation a Prompt on its way waits on, as it was asked: the
/// attempt whose answer is awaited, the request, and the Origin asked, so
/// that it can be asked again, under its own identity, of a Server that did
/// not hear it through.
#[derive(Clone, Debug)]
struct PreparationAsked {
    attempt: PreparationAttempt,
    request: PrepareCheckoutRequest,
    origin: Origin,
    /// Whether the attempt failed as its Server went away, so that it is
    /// asked again once that Server answers rather than given up.
    interrupted: bool,
}

/// A Remote beginning caught on its way when its Remote stopped answering,
/// remembered so the Client can ask the exact same beginning again by itself
/// once when the Remote answers.
#[derive(Clone, Debug)]
enum RemoteRetryRequest {
    CreateSession(CreateSessionRequest),
    PrepareCheckout {
        prompt_id: PromptId,
        request: PrepareCheckoutRequest,
    },
}

/// What a caught Remote beginning asks when it is retried automatically once.
#[derive(Clone, Debug)]
pub(crate) enum RemoteRetryAsk {
    CreateSession {
        attempt: CreationAttempt,
        request: CreateSessionRequest,
    },
    PrepareCheckout {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        request: PrepareCheckoutRequest,
    },
}

/// The saved Remote beginning held until its Remote answers again.
#[derive(Clone, Debug)]
struct PendingRemoteRetry {
    origin: Origin,
    prompt: InitialPrompt,
    request: RemoteRetryRequest,
}

/// A Prompt refused on its way, waiting to be found admitted after all.
#[derive(Clone, Debug)]
pub(crate) struct FailedSubmission {
    pub(crate) source: DraftKey,
    target: SubmissionTarget,
    pub(crate) prompt: InitialPrompt,
}

/// A Prompt one client has asked a Session to withdraw, which it owes the
/// reader back once the Session has.
#[derive(Clone, Debug)]
struct OwedWithdrawal {
    session: SessionReference,
    prompt: InitialPrompt,
}

/// A queued Prompt or refused steer the reader asked to edit, waiting for the
/// Session to confirm it cancelled before putting it into the composer (and
/// pushing whatever was being typed into Prompt history).
#[derive(Clone, Debug)]
struct OwedEdit {
    session: SessionReference,
    prompt: InitialPrompt,
}

/// A Prompt this Client admitted to a Session, followed until the Session
/// delivers or withdraws it: a steer it draws from its own hand before the
/// Session reports it, and any Prompt of its own a Session withdrew without
/// being asked, which is the reader's back.
#[derive(Clone, Debug)]
struct FollowedPrompt {
    session: SessionReference,
    prompt: InitialPrompt,
    /// The delivery it was admitted under. A queued one promoted since is
    /// drawn as a steer from what its Session reports, not from here.
    delivery: PromptDelivery,
}

/// Which Sessions' Servers have gone away since each was last read afresh:
/// stopped, or no longer answering, which may or may not have been a stop. A
/// stop withdraws every Prompt still waiting (ADR 0029), and a crash may lose
/// one storage had not yet taken, so the next fresh reading of such a Session
/// that finds a Prompt this Client holds waiting withdrawn, or not held at
/// all, gives it back. Kept by Origin and Session rather than on each Prompt,
/// so a Prompt this Client comes to hold after it heard of the loss, found
/// admitted or asked to withdraw in the meantime, is judged by the same
/// reading as the rest.
///
/// A loss is noted once, as its Server goes: whoever notes it knows whether
/// that Server is already away, however many times its stream says so, so a
/// Session read afresh in between, as a new Server's stream may read it
/// before the Client hears that Server answer, stays read.
#[derive(Clone, Debug, Default)]
struct Losses {
    /// The Origins whose Server has gone away at least once.
    gone: HashSet<Origin>,
    /// The Sessions of those Origins read afresh since their Server last
    /// went away.
    read_since: HashSet<SessionReference>,
}

impl Losses {
    fn note(&mut self, origin: &Origin) {
        self.gone.insert(origin.clone());
        self.read_since.retain(|session| session.origin != *origin);
    }

    fn read_afresh(&mut self, session: &SessionReference) {
        if self.gone.contains(&session.origin) {
            self.read_since.insert(session.clone());
        }
    }

    /// Whether `session`'s Server went away since the Session was last read
    /// afresh.
    fn unread_since_loss(&self, session: &SessionReference) -> bool {
        self.gone.contains(&session.origin) && !self.read_since.contains(session)
    }

    fn forget(&mut self, origin: &Origin) {
        self.gone.remove(origin);
        self.read_since.retain(|session| session.origin != *origin);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SubmissionTarget {
    CreateSession,
    AdmitPrompt(SessionReference, PromptDelivery),
}

/// A Prompt waiting where the composer lists it, in the queue: one queued
/// to begin a Turn of its own, or a steer its Provider refused that waits
/// for the working Turn to end (ADR 0087).
#[derive(Clone, Copy, Debug)]
pub struct QueuedPrompt<'a> {
    pub id: PromptId,
    pub text: &'a str,
    /// Who sent it on the user's behalf; `None` for the user's own.
    pub author: Option<&'a shaman_protocol::Author>,
    /// Whether it is a steer its Provider refused, which its writer may take
    /// back and not promote, being a steer already.
    pub refused: bool,
    /// Whether the Server has reported this Prompt admitted in the Session
    /// snapshot (`false` while it is still on its way to be queued).
    pub admitted: bool,
    /// Whether the Session's Provider takes a steer at all, as its catalog
    /// declares.
    pub provider_steers: bool,
}

impl QueuedPrompt<'_> {
    /// Whether a Client offers to steer the working Turn with it: not a
    /// steer already, and bound for a Provider that takes one.
    pub const fn offers_steer(&self) -> bool {
        !self.refused && self.provider_steers
    }

    /// Whether it may be promoted to steer the working Turn now: offered
    /// one ([`Self::offers_steer`]) and admitted.
    pub const fn steerable(&self) -> bool {
        self.admitted && self.offers_steer()
    }
}

/// A followed Prompt settled and handed back to the composer it was written in,
/// with the withdrawal reason the Session reported where it reported one.
#[derive(Clone, Debug)]
pub(crate) struct ReturnedPrompt {
    pub(crate) prompt: InitialPrompt,
    pub(crate) withdrawal: Option<PromptWithdrawal>,
}

/// What the Server's answer to a Session this Client asked for came to.
#[derive(Clone, Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "each is matched apart as soon as it is made, so boxing would only add an allocation"
)]
pub enum CreationTaken {
    /// It answers another claim than the one standing, which goes on waiting
    /// for its own.
    AnswersAnotherClaim,
    /// It answers a creation the reader had walked away from, which settles
    /// where its draft stands and opens nothing.
    Detached,
    /// It is the Session to open, in place of the claim it answered, now let
    /// go of, where one stood.
    Open {
        released: Option<ProvisionalSession>,
    },
}

/// What a Client holds of what its reader asked of Sessions.
#[derive(Clone, Debug, Default)]
pub(crate) struct Submissions {
    /// The Prompts on their way, at most one to each place it goes: the
    /// Landing, for the Session it begins, and each Session.
    pending: Vec<PendingSubmission>,
    failed: HashMap<PromptId, FailedSubmission>,
    /// The Prompts this Client admitted, in the order admitted, followed until
    /// their Session delivers or withdraws them.
    followed: Vec<FollowedPrompt>,
    /// The undelivered Prompts this client asked a Session to withdraw. Their
    /// text is this reader's to get back, which is why it is remembered here
    /// rather than derived from a Session every viewer reads the same.
    withdrawing: Vec<OwedWithdrawal>,
    /// The queued Prompts or refused steers this client asked a Session to
    /// cancel for editing, waiting for the Session to report them cancelled
    /// before moving them into the composer.
    editing: Vec<OwedEdit>,
    /// Whether the most recent landing restored an awaited edit into the
    /// composer, consumed once by the model's entrance.
    edited_prompt: bool,
    /// Which Sessions' Servers have gone away since each was last read.
    losses: Losses,
    /// The words of each refusal owed to a composer other than the one in view
    /// as it came, by the draft the Prompt was handed back to: each waits here
    /// until that composer is next drawn.
    owed_refusals: HashMap<DraftKey, String>,
    /// This client's own claim on a Session it has asked for and not been
    /// answered about, present exactly while the Provisional Session is the
    /// main view. It stands in place of a route rather than beside one: the
    /// route is what a Server has confirmed, and nothing here has been.
    provisional: Option<ProvisionalSession>,
    /// A Remote beginning caught on its way when its Remote stopped answering,
    /// kept until the Remote answers once (or the claim is left).
    pending_remote_retry: Option<PendingRemoteRetry>,
    /// What the composer line says.
    composer_line: Option<String>,
    /// The Unreachable Remote `composer_line` refuses an act for, where it does,
    /// so it clears automatically and silently when that Remote answers.
    unreachable_said_of: Option<Origin>,
    /// Whether `composer_line` says what the Landing waits for, and to whom.
    held_said: Option<HeldSaid>,
}

/// Who the composer line tells what the Landing waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeldSaid {
    /// A reader whose Prompt waits: they are told what it waits for next.
    Submitting,
    /// One who asked nothing, told of a failure alone.
    Watching,
}

impl Submissions {
    pub(crate) fn composer_line(&self) -> Option<&str> {
        self.composer_line.as_deref()
    }

    pub(crate) fn say(&mut self, text: impl Into<String>) {
        self.set_line(Some(text.into()));
    }

    pub(crate) fn say_held(&mut self, said: HeldSaid, text: impl Into<String>) {
        self.say(text);
        self.held_said = Some(said);
    }

    pub(crate) fn held_said(&self) -> Option<HeldSaid> {
        self.held_said
    }

    pub(crate) fn say_unreachable(&mut self, origin: &Origin, text: impl Into<String>) {
        self.say(text);
        self.unreachable_said_of = Some(origin.clone());
    }

    /// `origin` answers again, so a line refusing an act for its silence goes.
    pub(crate) fn clear_unreachable_line(&mut self, origin: &Origin) {
        if self.unreachable_said_of.as_ref() == Some(origin) {
            self.clear_line();
        }
    }

    pub(crate) fn set_line(&mut self, text: Option<String>) {
        self.composer_line = text;
        self.unreachable_said_of = None;
        self.held_said = None;
    }

    pub(crate) fn clear_line(&mut self) {
        self.set_line(None);
    }

    pub(crate) fn provisional(&self) -> Option<&ProvisionalSession> {
        self.provisional.as_ref()
    }

    /// Whether a Prompt written in the draft under `key` is on its way and not
    /// yet answered, which holds back the next from there and from nowhere
    /// else.
    pub(crate) fn on_its_way_from(&self, key: &DraftKey) -> bool {
        self.pending.iter().any(|pending| pending.source == *key)
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn is_on_its_way(&self, prompt_id: PromptId) -> bool {
        self.pending(prompt_id).is_some()
    }

    fn pending(&self, prompt_id: PromptId) -> Option<&PendingSubmission> {
        self.pending
            .iter()
            .find(|pending| pending.prompt.id == prompt_id)
    }

    fn take_pending(&mut self, prompt_id: PromptId) -> Option<PendingSubmission> {
        let at = self
            .pending
            .iter()
            .position(|pending| pending.prompt.id == prompt_id)?;
        Some(self.pending.remove(at))
    }

    /// The Prompt on its way that begins a Session, where one is.
    fn beginning(&self) -> Option<&PendingSubmission> {
        self.pending
            .iter()
            .find(|pending| pending.target == SubmissionTarget::CreateSession)
    }

    fn beginning_mut(&mut self) -> Option<&mut PendingSubmission> {
        self.pending
            .iter_mut()
            .find(|pending| pending.target == SubmissionTarget::CreateSession)
    }

    /// The Prompts on their way to `origin`: each to a Session there, and the
    /// one to begin one where the Landing stands on it, as `landing` says.
    pub(crate) fn pending_to(&self, origin: &Origin, landing: &Origin) -> Vec<PromptId> {
        self.pending
            .iter()
            .filter(|pending| match &pending.target {
                SubmissionTarget::CreateSession => landing == origin,
                SubmissionTarget::AdmitPrompt(session, _) => session.origin == *origin,
            })
            .map(|pending| pending.prompt.id)
            .collect()
    }

    pub(crate) fn awaits_preparation(
        &self,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
    ) -> bool {
        self.beginning().is_some_and(|pending| {
            pending.prompt.id == prompt_id
                && pending
                    .preparation
                    .as_ref()
                    .is_some_and(|asked| asked.attempt == attempt)
        })
    }

    /// The creation attempt currently in flight, if any.
    pub(crate) fn current_creation_attempt(&self) -> Option<CreationAttempt> {
        self.beginning()
            .and_then(|pending| pending.creation.as_ref())
            .map(|asked| asked.attempt)
    }

    pub(crate) fn awaits_creation(&self, attempt: CreationAttempt, prompt_id: PromptId) -> bool {
        self.beginning().is_some_and(|pending| {
            pending.prompt.id == prompt_id
                && pending
                    .creation
                    .as_ref()
                    .is_some_and(|asked| asked.attempt == attempt)
        })
    }

    pub(crate) fn awaits_admission(&self, session: &SessionReference, prompt_id: PromptId) -> bool {
        self.pending(prompt_id).is_some_and(|pending| {
            matches!(
                &pending.target,
                SubmissionTarget::AdmitPrompt(target, _) if target == session
            )
        })
    }

    /// The Prompt `prompt` from `source` is on its way to `target`, under a
    /// refusal of the same identity no longer.
    pub(crate) fn send(
        &mut self,
        source: DraftKey,
        target: SubmissionTarget,
        prompt: InitialPrompt,
    ) {
        self.failed.remove(&prompt.id);
        self.pending.retain(|pending| pending.source != source);
        self.pending.push(PendingSubmission {
            source,
            target,
            prompt,
            preparation: None,
            creation: None,
        });
    }

    /// The Prompt on its way asks for the Session `request` asks for, numbered
    /// as a fresh creation attempt, and answers both to ask.
    pub(crate) fn ask_creation(
        &mut self,
        request: CreateSessionRequest,
        origin: &Origin,
    ) -> (CreationAttempt, CreateSessionRequest) {
        let attempt = CreationAttempt::fresh();
        if let Some(pending) = self
            .beginning_mut()
            .filter(|pending| pending.prompt.id == request.prompt.id)
        {
            pending.creation = Some(CreationAsked {
                attempt,
                request: request.clone(),
                origin: origin.clone(),
                cut_off: false,
            });
        }
        (attempt, request)
    }

    /// The run that asked for the Session the Prompt on its way asked for
    /// ended before it was answered, where it did: it is asked again of the
    /// Server that answers next. The request carries the identity the Session
    /// is to have, so asking again begins no second Session: a Server that
    /// began it answers with it.
    pub(crate) fn cut_off_creation(&mut self) {
        if let Some(asked) = self
            .beginning_mut()
            .and_then(|pending| pending.creation.as_mut())
            .filter(|asked| asked.request.session_id.is_some())
        {
            asked.cut_off = true;
        }
    }

    /// The Session the Prompt on its way asked for of `origin`, cut off as the
    /// run that asked it ended, to ask again as a fresh attempt now that its
    /// Server answers.
    pub(crate) fn ask_cut_off_creation_again(
        &mut self,
        origin: &Origin,
    ) -> Option<(CreationAttempt, CreateSessionRequest)> {
        let asked = self
            .beginning_mut()?
            .creation
            .as_mut()
            .filter(|asked| asked.cut_off && asked.origin == *origin)?;
        asked.attempt = CreationAttempt::fresh();
        asked.cut_off = false;
        Some((asked.attempt, asked.request.clone()))
    }

    /// The Prompt on its way waits on the preparation `attempt`, asked of
    /// `origin` as `request`.
    pub(crate) fn await_preparation(
        &mut self,
        attempt: PreparationAttempt,
        request: PrepareCheckoutRequest,
        origin: Origin,
    ) {
        if let Some(pending) = self.beginning_mut() {
            pending.preparation = Some(PreparationAsked {
                attempt,
                request,
                origin,
                interrupted: false,
            });
        }
    }

    /// The preparation in progress the Prompt on its way waits on, as attempt
    /// `attempt` where one is named, was cut off with this machine's own
    /// Server, through which every request goes: it is held to be asked again
    /// once that Server answers rather than given up. Answers whether one
    /// was held.
    pub(crate) fn interrupt_preparation(&mut self, attempt: Option<PreparationAttempt>) -> bool {
        let Some(asked) = self
            .beginning_mut()
            .and_then(|pending| pending.preparation.as_mut())
            .filter(|asked| attempt.is_none_or(|attempt| asked.attempt == attempt))
        else {
            return false;
        };
        asked.interrupted = true;
        true
    }

    /// Asks again, as a fresh attempt, the preparation the Prompt on its way
    /// waits on that was cut off, where it was asked of `origin`, the one the
    /// Landing stands on and so the one a preparation goes to. The
    /// request is the one asked before, so the Server takes up the preparation
    /// it names where it was left. Answers the attempt, the Prompt and the
    /// request to ask.
    pub(crate) fn ask_interrupted_preparation_again(
        &mut self,
        origin: &Origin,
    ) -> Option<(PreparationAttempt, PromptId, PrepareCheckoutRequest)> {
        let pending = self.beginning_mut()?;
        let asked = pending
            .preparation
            .as_mut()
            .filter(|asked| asked.interrupted && asked.origin == *origin)?;
        asked.attempt = PreparationAttempt::fresh();
        asked.interrupted = false;
        Some((asked.attempt, pending.prompt.id, asked.request.clone()))
    }

    /// The Prompt on its way to begin a Session, where one is.
    pub(crate) fn beginning_prompt(&self) -> Option<&InitialPrompt> {
        self.beginning().map(|pending| &pending.prompt)
    }

    /// Claims a Provisional Session for `prompt`, preparing its Worktree
    /// first where `preparing` and carrying `approval_posture` as the chosen
    /// Landing override (if any).
    pub(crate) fn claim(
        &mut self,
        prompt: InitialPrompt,
        preparing: bool,
        approval_posture: Option<ApprovalPosture>,
        linked_issues: Vec<IssueLinkRequest>,
        linked_pull_requests: Vec<SessionPullRequestLink>,
    ) {
        self.pending_remote_retry = None;
        self.provisional = Some(ProvisionalSession {
            session_id: SessionId::new(),
            prompt,
            prepared: None,
            approval_posture,
            linked_issues,
            linked_pull_requests,
            phase: if preparing {
                ProvisionalSessionPhase::PreparingWorktree
            } else {
                ProvisionalSessionPhase::CreatingSession
            },
            state: ClaimState::Claimed {
                interrupt_intent: false,
            },
            auto_retried: false,
            forbidden: false,
        });
    }

    /// Claims the refused Session again, for `prompt`.
    pub(crate) fn reclaim(&mut self, prompt: InitialPrompt) {
        self.pending_remote_retry = None;
        let claim = self
            .provisional
            .as_mut()
            .expect("a retry answers the claim that was refused");
        claim.prompt = prompt;
        claim.forbidden = false;
        claim.state = ClaimState::Claimed {
            interrupt_intent: false,
        };
    }

    /// Catches a Provisional Session's in-flight beginning toward `origin` when
    /// that Remote stops answering. Keeps the Provisional Session in view with
    /// `"<remote> stopped answering before this session began."` and saves the
    /// original request to ask again automatically once when `origin` answers.
    /// Returns whether a claim was caught.
    pub(crate) fn catch_remote_beginning(
        &mut self,
        origin: &Origin,
        prompt_id: Option<PromptId>,
    ) -> bool {
        let Some(remote) = origin.remote_name().map(str::to_owned) else {
            return false;
        };
        let Some(claim) = self.provisional.as_ref() else {
            return false;
        };
        if let Some(pid) = prompt_id
            && claim.prompt.id != pid
        {
            return false;
        }
        // Already caught for this claim (e.g. Recovering arrived before the HTTP error): leave intact.
        if matches!(claim.state, ClaimState::WaitingForRemote { .. }) {
            return true;
        }
        let claimed = claim.prompt.id;
        let matches_pending = self.beginning().is_some_and(|pending| {
            pending.prompt.id == claimed
                && (pending
                    .creation
                    .as_ref()
                    .is_some_and(|asked| asked.origin == *origin)
                    || pending
                        .preparation
                        .as_ref()
                        .is_some_and(|asked| asked.origin == *origin))
        });
        if !matches_pending {
            return false;
        }
        let pending = self
            .take_pending(claimed)
            .expect("pending creation just matched");
        let retry_request = if let Some(asked) = pending.creation {
            Some(RemoteRetryRequest::CreateSession(asked.request))
        } else {
            pending
                .preparation
                .map(|asked| RemoteRetryRequest::PrepareCheckout {
                    prompt_id: pending.prompt.id,
                    request: asked.request,
                })
        };
        let claim = self.provisional.as_mut().expect("provisional claim exists");
        let auto_retried = claim.auto_retried;
        claim.state = ClaimState::WaitingForRemote {
            remote,
            auto_retried,
        };
        self.pending_remote_retry =
            (!auto_retried)
                .then_some(retry_request)
                .flatten()
                .map(|request| PendingRemoteRetry {
                    origin: origin.clone(),
                    prompt: pending.prompt,
                    request,
                });
        true
    }

    /// Whether `prompt_id` belongs to a Provisional Session already waiting for
    /// its Remote to answer (so a late HTTP failure is ignored cleanly).
    pub(crate) fn claim_waiting_for_remote(&self, prompt_id: PromptId) -> bool {
        self.provisional.as_ref().is_some_and(|claim| {
            claim.prompt.id == prompt_id
                && matches!(claim.state, ClaimState::WaitingForRemote { .. })
        })
    }

    /// Asks the caught Remote beginning on `origin` again automatically, once,
    /// now that `origin` answers again. Returns the request to send (and
    /// restores the claim to `Claimed` with `auto_retried = true`), or `None`
    /// if no automatic retry is owed.
    pub(crate) fn take_remote_beginning_retry(
        &mut self,
        origin: &Origin,
    ) -> Option<RemoteRetryAsk> {
        let owed = self
            .pending_remote_retry
            .as_ref()
            .is_some_and(|retry| retry.origin == *origin)
            && self.provisional.as_ref().is_some_and(|claim| {
                !claim.auto_retried && matches!(claim.state, ClaimState::WaitingForRemote { .. })
            });
        if !owed {
            return None;
        }
        let saved = self.pending_remote_retry.take()?;
        let claim = self.provisional.as_mut()?;
        claim.auto_retried = true;
        claim.state = ClaimState::Claimed {
            interrupt_intent: false,
        };
        self.send(
            DraftKey::Landing,
            SubmissionTarget::CreateSession,
            saved.prompt.clone(),
        );
        match saved.request {
            RemoteRetryRequest::CreateSession(request) => {
                let (attempt, request) = self.ask_creation(request, &saved.origin);
                Some(RemoteRetryAsk::CreateSession { attempt, request })
            }
            RemoteRetryRequest::PrepareCheckout { prompt_id, request } => {
                let attempt = PreparationAttempt::fresh();
                self.await_preparation(attempt, request.clone(), saved.origin);
                Some(RemoteRetryAsk::PrepareCheckout {
                    attempt,
                    prompt_id,
                    request,
                })
            }
        }
    }

    /// The Worktree prepared for `prepared.id` is the claim's, and the
    /// preparation, answered, is in progress no longer.
    pub(crate) fn take_preparation(&mut self, prepared: Prepared) {
        if let Some(pending) = self.beginning_mut() {
            pending.preparation = None;
        }
        if let Some(claim) = self.provisional.as_mut() {
            claim.prepared = Some(prepared);
        }
    }

    /// The claim's Worktree is ready, and its Session is asked for.
    pub(crate) fn begin_creating(&mut self) {
        if let Some(claim) = self.provisional.as_mut() {
            claim.phase = ProvisionalSessionPhase::CreatingSession;
            if let Some(prepared) = &mut claim.prepared {
                prepared.ready = true;
            }
        }
    }

    /// Takes the Prompt on its way back as refused, for `error`: kept for a
    /// Session that may yet report it, and said in the composer line where the
    /// draft it came from is `in_view`. Otherwise the words are owed to that
    /// draft's composer, rather than said beneath whatever the reader has
    /// opened in the meantime. Answers the Prompt and the draft it came from.
    pub(crate) fn fail(
        &mut self,
        prompt_id: PromptId,
        error: String,
        in_view: &DraftKey,
    ) -> Option<FailedSubmission> {
        let pending = self.take_pending(prompt_id)?;
        let failed = FailedSubmission {
            source: pending.source,
            target: pending.target,
            prompt: pending.prompt,
        };
        self.failed.insert(prompt_id, failed.clone());
        if failed.source == *in_view {
            self.say(error);
        } else {
            self.owed_refusals.insert(failed.source.clone(), error);
        }
        Some(failed)
    }

    /// Whether the Server's refusal of `prompt_id` refuses the claim standing
    /// for it, rather than a Prompt the reader has walked away from.
    pub(crate) fn refuses_claim(&self, prompt_id: PromptId) -> bool {
        self.provisional
            .as_ref()
            .is_some_and(|claim| claim.prompt.id == prompt_id && !claim.refused())
            && self.is_on_its_way(prompt_id)
    }

    /// The claim is refused for `error`, and the Prompt it was made with is
    /// no longer on its way; answers that Prompt.
    pub(crate) fn refuse_claim(&mut self, error: String) -> InitialPrompt {
        let claim = self
            .provisional
            .as_mut()
            .expect("the refused claim was just observed");
        claim.state = ClaimState::Refused { error };
        let claimed = claim.prompt.id;
        self.take_pending(claimed)
            .expect("the refused claim has its pending submission")
            .prompt
    }

    /// The claim just refused was refused for what this side may not do there.
    pub(crate) fn forbid_claim(&mut self) {
        if let Some(claim) = &mut self.provisional {
            claim.forbidden = true;
        }
    }

    pub(crate) fn release_claim(&mut self) -> Option<ProvisionalSession> {
        self.pending_remote_retry = None;
        self.provisional.take()
    }

    /// The claim still preparing its Worktree, where it is, let go of with
    /// the Prompt on its way that it waits on.
    pub(crate) fn withdraw_preparing_claim(&mut self) -> Option<ProvisionalSession> {
        if self
            .provisional
            .as_ref()
            .is_none_or(|claim| claim.phase != ProvisionalSessionPhase::PreparingWorktree)
        {
            return None;
        }
        let claim = self.provisional.take()?;
        self.take_pending(claim.prompt.id);
        self.clear_line();
        Some(claim)
    }

    /// Records the reader's confirmed interrupt on the claim, which has no
    /// Session to send it to yet.
    pub(crate) fn hold_claim_interrupt(&mut self) {
        if let Some(ClaimState::Claimed { interrupt_intent }) =
            self.provisional.as_mut().map(|claim| &mut claim.state)
        {
            *interrupt_intent = true;
        }
    }

    /// Takes the creation on its way where `snapshot`, `session`, is the
    /// Session it made, following its Prompt there.
    pub(crate) fn take_creation_made(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
    ) -> Option<PendingSubmission> {
        let beginning = self.beginning()?.prompt.id;
        if !snapshot.prompts.iter().any(|prompt| prompt.id == beginning) {
            return None;
        }
        let pending = self.take_pending(beginning)?;
        self.follow_reported(&pending.target, &pending.prompt, session);
        // The Session was made by the Server answering now, after whatever
        // loss came before it.
        self.losses.read_afresh(session);
        Some(pending)
    }

    /// The Prompt on its way, `prompt_id`, was admitted to a Session other
    /// than `open`, the one the reader stands in: it is taken, followed there
    /// for when they come back, and answered. `None` where it
    /// went to the Session the reader stands in, which reports it itself.
    pub(crate) fn take_admitted_elsewhere(
        &mut self,
        prompt_id: PromptId,
        open: Option<&SessionReference>,
    ) -> Option<PendingSubmission> {
        let SubmissionTarget::AdmitPrompt(session, delivery) =
            self.pending(prompt_id)?.target.clone()
        else {
            return None;
        };
        if open == Some(&session) {
            return None;
        }
        let pending = self.take_pending(prompt_id)?;
        self.follow(&session, &pending.prompt, delivery);
        Some(pending)
    }

    /// Says the refusal owed to the composer of the draft under `key`, where
    /// one is, as that composer comes into view.
    pub(crate) fn say_owed_refusal(&mut self, key: &DraftKey) {
        if let Some(refusal) = self.owed_refusals.remove(key) {
            self.say(refusal);
        }
    }

    pub(crate) fn forget_withdrawals(&mut self) {
        self.withdrawing.clear();
    }

    /// Lets go of what was asked of `session`, which is gone: the Prompts
    /// followed there, the Prompt on its way to it, and those it refused.
    pub(crate) fn forget_to(&mut self, session: &SessionReference) {
        self.forget_followed_to(session);
        self.forget_edits_to(session);
        self.owed_refusals
            .remove(&DraftKey::Session(session.clone()));
        self.pending.retain(|submission| {
            !matches!(
                &submission.target,
                SubmissionTarget::AdmitPrompt(target, _) if target == session
            )
        });
        self.failed.retain(|_, submission| {
            !matches!(
                &submission.target,
                SubmissionTarget::AdmitPrompt(target, _) if target == session
            )
        });
    }

    /// Lets go of every Prompt followed to `session`.
    fn forget_followed_to(&mut self, session: &SessionReference) {
        self.followed
            .retain(|followed| &followed.session != session);
    }

    /// Lets go of every awaited edit in `session`, such as when the Session ended.
    fn forget_edits_to(&mut self, session: &SessionReference) {
        self.editing.retain(|awaited| &awaited.session != session);
    }

    /// Whether this client already has an in-flight edit awaiting cancellation
    /// of `prompt_id` in `session`.
    pub(crate) fn awaits_edit(&self, session: &SessionReference, prompt_id: PromptId) -> bool {
        self.editing
            .iter()
            .any(|awaited| &awaited.session == session && awaited.prompt.id == prompt_id)
    }

    /// Lets go of the awaited edit for `prompt_id` in `session`, such as when
    /// its `CancelPrompt` request failed, leaving any other awaited edits intact.
    pub(crate) fn forget_edit(&mut self, session: &SessionReference, prompt_id: PromptId) {
        self.editing
            .retain(|awaited| !(&awaited.session == session && awaited.prompt.id == prompt_id));
    }

    /// Lets go of the Prompt on its way where it begins a Session, as the
    /// Landing leaves the Server it was asked of. One on its way to a Session
    /// is kept, as the Prompts followed are: each is keyed by the Session it
    /// waits in, Origin and all, and settles as that Session is next read,
    /// wherever the reader has been meanwhile.
    pub(crate) fn forget_beginning(&mut self) {
        self.pending
            .retain(|pending| pending.target != SubmissionTarget::CreateSession);
    }

    /// Lets go of everything held of `origin`, whose Pairing has ended, so
    /// none of its Sessions will be read again.
    pub(crate) fn forget_origin(&mut self, origin: &Origin) {
        self.followed
            .retain(|followed| followed.session.origin != *origin);
        self.withdrawing
            .retain(|awaited| awaited.session.origin != *origin);
        self.editing
            .retain(|awaited| awaited.session.origin != *origin);
        self.owed_refusals.retain(|key, _| {
            key.session()
                .is_none_or(|session| session.origin != *origin)
        });
        self.losses.forget(origin);
    }

    /// Follows `prompt`, admitted to `session` as `delivery`, where it is not
    /// followed already.
    fn follow(
        &mut self,
        session: &SessionReference,
        prompt: &InitialPrompt,
        delivery: PromptDelivery,
    ) {
        if self
            .followed
            .iter()
            .any(|followed| followed.prompt.id == prompt.id)
        {
            return;
        }
        self.followed.push(FollowedPrompt {
            session: session.clone(),
            prompt: prompt.clone(),
            delivery,
        });
    }

    /// Follows `prompt`, sent to `target` and found admitted in `reported_in`:
    /// a Prompt that asked for a Session began the Session it is found in,
    /// waiting to begin its first Turn as any Prompt sent to steer an idle
    /// Session does.
    fn follow_reported(
        &mut self,
        target: &SubmissionTarget,
        prompt: &InitialPrompt,
        reported_in: &SessionReference,
    ) {
        match target {
            SubmissionTarget::AdmitPrompt(session, delivery) => {
                self.follow(session, prompt, *delivery);
            }
            SubmissionTarget::CreateSession => {
                self.follow(reported_in, prompt, PromptDelivery::Steer);
            }
        }
    }

    /// Whether this Client wrote `prompt_id`, which it admitted to `session`.
    pub(crate) fn wrote(&self, session: &SessionReference, prompt_id: PromptId) -> bool {
        self.followed
            .iter()
            .any(|followed| &followed.session == session && followed.prompt.id == prompt_id)
    }

    /// The Server of `origin` has gone away, stopped or no longer answering:
    /// what this Client holds waiting there may not have outlived it, which
    /// the next fresh reading of each of its Sessions says. Noted once for
    /// each loss, by whoever knows the Server was not away already.
    pub(crate) fn note_server_gone(&mut self, origin: &Origin) {
        self.losses.note(origin);
    }

    /// The Server of `origin` answers again as the instance last heard, so
    /// whatever its stream missed, nothing stopped, and nothing held waiting
    /// there is owed back on its account.
    pub(crate) fn forget_loss(&mut self, origin: &Origin) {
        self.losses.forget(origin);
    }

    /// `session` was read afresh, and what this Client holds waiting there
    /// has been settled against that reading.
    pub(crate) fn read_afresh(&mut self, session: &SessionReference) {
        self.losses.read_afresh(session);
    }

    /// The Sessions of `origin` this Client follows a Prompt in or awaits a
    /// withdrawal or edit from.
    pub(crate) fn sessions_waited_on(&self, origin: &Origin) -> HashSet<SessionReference> {
        self.followed
            .iter()
            .map(|followed| &followed.session)
            .chain(self.withdrawing.iter().map(|awaited| &awaited.session))
            .chain(self.editing.iter().map(|awaited| &awaited.session))
            .filter(|session| session.origin == *origin)
            .cloned()
            .collect()
    }

    /// Lets go of every Prompt followed to `session`, and of every withdrawal
    /// or edit owed from it, a Session the Server that came after the one it
    /// was last read from does not hold, answering each once, those followed in
    /// the order admitted: none was delivered, since that Server never held
    /// it.
    pub(crate) fn give_back_waiting_in(
        &mut self,
        session: &SessionReference,
    ) -> Vec<InitialPrompt> {
        let mut returned = Vec::new();
        self.followed.retain(|followed| {
            if &followed.session != session {
                return true;
            }
            returned.push(followed.prompt.clone());
            false
        });
        self.withdrawing.retain(|awaited| {
            if &awaited.session != session {
                return true;
            }
            if !returned.iter().any(|prompt| prompt.id == awaited.prompt.id) {
                returned.push(awaited.prompt.clone());
            }
            false
        });
        self.editing.retain(|awaited| {
            if &awaited.session != session {
                return true;
            }
            if !returned.iter().any(|prompt| prompt.id == awaited.prompt.id) {
                returned.push(awaited.prompt.clone());
            }
            false
        });
        returned
    }

    /// Owes the reader `prompt` back once `session` withdraws it, where it is
    /// not owed already.
    pub(crate) fn await_withdrawal(&mut self, session: &SessionReference, prompt: InitialPrompt) {
        if self
            .withdrawing
            .iter()
            .any(|held| held.prompt.id == prompt.id)
        {
            return;
        }
        self.withdrawing.push(OwedWithdrawal {
            session: session.clone(),
            prompt,
        });
    }

    /// Records that this client asked `session` to cancel `prompt` for editing,
    /// so it will replace the draft (pushing any current draft to history) once
    /// the Session confirms `PromptStatus::Cancelled`.
    pub(crate) fn await_edit(&mut self, session: &SessionReference, prompt: InitialPrompt) {
        if self.editing.iter().any(|held| held.prompt.id == prompt.id) {
            return;
        }
        self.editing.push(OwedEdit {
            session: session.clone(),
            prompt,
        });
    }

    pub(crate) fn mark_edited_prompt(&mut self) {
        self.edited_prompt = true;
    }

    pub(crate) fn take_edited_prompt(&mut self) -> bool {
        std::mem::take(&mut self.edited_prompt)
    }

    /// Takes a Prompt on its way where `snapshot`, `session`, holds it, to
    /// be followed to the end, whatever the Session first shows of it, since
    /// one already withdrawn may be owed back. A Prompt that began the
    /// Session is followed there too.
    pub(crate) fn take_reported(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
    ) -> Option<PendingSubmission> {
        let reported = self
            .pending
            .iter()
            .map(|pending| pending.prompt.id)
            .find(|id| snapshot.prompts.iter().any(|prompt| prompt.id == *id))?;
        let pending = self.take_pending(reported)?;
        self.follow_reported(&pending.target, &pending.prompt, session);
        Some(pending)
    }

    /// Takes each refused Prompt `snapshot`, `session`, holds after all,
    /// following each there.
    pub(crate) fn take_reported_refusals(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
    ) -> Vec<FailedSubmission> {
        let reported = self
            .failed
            .keys()
            .copied()
            .filter(|prompt_id| {
                snapshot
                    .prompts
                    .iter()
                    .any(|prompt| prompt.id == *prompt_id)
            })
            .collect::<Vec<_>>();
        let mut taken = Vec::with_capacity(reported.len());
        for prompt_id in reported {
            let failed = self
                .failed
                .remove(&prompt_id)
                .expect("failed submission identity was just observed");
            self.follow_reported(&failed.target, &failed.prompt, session);
            taken.push(failed);
        }
        taken
    }

    /// Lets go of each Prompt followed to `session` its `snapshot` has
    /// delivered or withdrawn, and answers, in the order admitted, those owed
    /// back to the composer they were written in. No one asked for any of
    /// them back, so each goes to the client that wrote it:
    ///
    /// - one withdrawn because the requested Compaction it was held behind
    ///   never completed (ADR 0041), or because the Turn it was written to
    ///   steer ended without taking it (ADR 0087), which the Prompt says
    ///   itself, so this client need not have seen it wait;
    /// - one whose Server went away since the Session was last read afresh,
    ///   found by the fresh reading `fresh` says this is withdrawn, queued or
    ///   steering, or not held at all: a stop withdraws every Prompt still
    ///   waiting, as cancelled with no reason named, and a crash may lose one
    ///   storage had not yet taken. Found still waiting, it is shown as
    ///   reported and followed on.
    ///
    /// A plain cancel an update reports was asked for by a reader, whether or
    /// not the Server has gone away since: the next Server withdraws what a
    /// stop left as it restores or first reads the Session, before anything of
    /// it is read, so its withdrawals only ever reach a Client in a fresh
    /// reading. So an update settles as it always did, delivered or withdrawn,
    /// and only a fresh reading gives back what a stop withdrew.
    ///
    /// One this client also asked to withdraw comes back by that withdrawal
    /// alone, but for a steer its Turn ended without taking, which comes back
    /// here, to its writer, whoever interrupted.
    pub(crate) fn settle_followed(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
        fresh: bool,
    ) -> Vec<ReturnedPrompt> {
        let stranded = fresh && self.losses.unread_since_loss(session);
        let withdrawing = &self.withdrawing;
        let editing = &self.editing;
        settle_held(
            &mut self.followed,
            |followed| (&followed.session, &followed.prompt),
            session,
            snapshot,
            |followed, reading| {
                let owed = match reading {
                    Some(Prompt {
                        withdrawal: Some(PromptWithdrawal::TurnEndedFirst { .. }),
                        ..
                    }) => return true,
                    Some(Prompt {
                        withdrawal: Some(PromptWithdrawal::CompactionUnfinished { .. }),
                        ..
                    }) => true,
                    Some(prompt) => stranded && prompt.status == PromptStatus::Cancelled,
                    None => stranded,
                };
                owed && !awaits_withdrawal(withdrawing, followed.prompt.id)
                    && !awaits_edit(editing, followed.prompt.id)
            },
        )
    }

    /// Lets go of each edit awaited from `session` its `snapshot` has settled,
    /// answering those the Session confirmed cancelled (and not withdrawn
    /// because their Turn ended first, which `settle_followed` returns with its
    /// own notice) so each moves into the composer, pushing whatever was being
    /// typed into Prompt history. One that was delivered instead is dropped
    /// without touching the draft.
    pub(crate) fn settle_edits(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
        fresh: bool,
    ) -> Vec<InitialPrompt> {
        let stranded = fresh && self.losses.unread_since_loss(session);
        settle_held(
            &mut self.editing,
            |awaited| (&awaited.session, &awaited.prompt),
            session,
            snapshot,
            |_, reading| match reading {
                Some(Prompt {
                    withdrawal: Some(PromptWithdrawal::TurnEndedFirst { .. }),
                    ..
                }) => false,
                Some(prompt) => prompt.status == PromptStatus::Cancelled,
                None => stranded,
            },
        )
        .into_iter()
        .map(|returned| returned.prompt)
        .collect()
    }

    /// Lets go of each withdrawal owed from `session` its `snapshot` has
    /// settled, and answers those it cancelled, which are the reader's back,
    /// and those a fresh reading, as `fresh` says this is, finds not held at
    /// all after their Server went away: the withdrawal asked for never
    /// landed, and the next Server does not hold the Prompt to withdraw. A
    /// steer withdrawn because its Turn ended without taking it is its
    /// writer's, not the interrupter's (ADR 0087), and answers nothing here.
    pub(crate) fn settle_withdrawals(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
        fresh: bool,
    ) -> Vec<InitialPrompt> {
        let stranded = fresh && self.losses.unread_since_loss(session);
        let editing = &self.editing;
        settle_held(
            &mut self.withdrawing,
            |awaited| (&awaited.session, &awaited.prompt),
            session,
            snapshot,
            |awaited, reading| {
                let owed = match reading {
                    Some(Prompt {
                        withdrawal: Some(PromptWithdrawal::TurnEndedFirst { .. }),
                        ..
                    }) => false,
                    Some(prompt) => prompt.status == PromptStatus::Cancelled,
                    // Gone from the Session, as a crash lost it from storage.
                    None => stranded,
                };
                owed && !awaits_edit(editing, awaited.prompt.id)
            },
        )
        .into_iter()
        .map(|returned| returned.prompt)
        .collect()
    }

    /// The steers this Client sent `session` and follows, in the order sent,
    /// then the one on its way there.
    pub(crate) fn steers_to(&self, session: &SessionReference) -> Vec<&InitialPrompt> {
        let mut steers = self
            .followed
            .iter()
            .filter(|followed| {
                &followed.session == session && followed.delivery == PromptDelivery::Steer
            })
            .map(|followed| &followed.prompt)
            .collect::<Vec<_>>();
        if let Some(pending) = self.pending.iter().find(|pending| {
            pending.target == SubmissionTarget::AdmitPrompt(session.clone(), PromptDelivery::Steer)
        }) {
            steers.push(&pending.prompt);
        }
        steers
    }

    /// The Prompt on its way to be queued in `session`, where one is.
    pub(crate) fn queueing_to(&self, session: &SessionReference) -> Option<&InitialPrompt> {
        self.pending
            .iter()
            .find(|pending| {
                pending.target
                    == SubmissionTarget::AdmitPrompt(session.clone(), PromptDelivery::Queue)
            })
            .map(|pending| &pending.prompt)
    }

    /// Re-keys every in-flight, refused, followed, withdrawing, and lost
    /// submission state in one atomic pass when Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        fn rekey_target(target: &mut SubmissionTarget, renames: &crate::remotes::RemoteRenames) {
            if let SubmissionTarget::AdmitPrompt(session, _) = target {
                renames.apply_reference(session);
            }
        }
        if renames.is_empty() {
            return;
        }
        for pending in &mut self.pending {
            renames.apply_draft_key(&mut pending.source);
            rekey_target(&mut pending.target, renames);
            if let Some(preparation) = &mut pending.preparation {
                renames.apply_origin(&mut preparation.origin);
            }
            if let Some(creation) = &mut pending.creation {
                renames.apply_origin(&mut creation.origin);
            }
        }
        self.owed_refusals = std::mem::take(&mut self.owed_refusals)
            .into_iter()
            .map(|(mut key, refusal)| {
                renames.apply_draft_key(&mut key);
                (key, refusal)
            })
            .collect();
        if let Some(origin) = &mut self.unreachable_said_of {
            renames.apply_origin(origin);
        }
        if let Some(retry) = &mut self.pending_remote_retry {
            renames.apply_origin(&mut retry.origin);
        }
        if let Some(claim) = &mut self.provisional
            && let ClaimState::WaitingForRemote { remote, .. } = &mut claim.state
            && let Some(renamed) = renames.renamed_name(remote)
        {
            *remote = renamed.to_owned();
        }
        for failed in self.failed.values_mut() {
            renames.apply_draft_key(&mut failed.source);
            rekey_target(&mut failed.target, renames);
        }
        for followed in &mut self.followed {
            renames.apply_reference(&mut followed.session);
        }
        for withdrawing in &mut self.withdrawing {
            renames.apply_reference(&mut withdrawing.session);
        }
        for editing in &mut self.editing {
            renames.apply_reference(&mut editing.session);
        }
        renames.rekey_origin_set(&mut self.losses.gone);
        renames.rekey_reference_set(&mut self.losses.read_since);
    }
}

/// Lets go of each of `held` waiting in `session`, as `waits_in` reads it,
/// that `snapshot` no longer holds waiting, and answers, in their order,
/// those `owed` says go back to the reader, given how `snapshot` reads each.
fn settle_held<T>(
    held: &mut Vec<T>,
    waits_in: impl Fn(&T) -> (&SessionReference, &InitialPrompt),
    session: &SessionReference,
    snapshot: &SessionSnapshot,
    owed: impl Fn(&T, Option<&Prompt>) -> bool,
) -> Vec<ReturnedPrompt> {
    let mut returned = Vec::new();
    held.retain(|entry| {
        let (waiting_in, prompt) = waits_in(entry);
        if waiting_in != session {
            return true;
        }
        let reading = snapshot.prompts.iter().find(|read| read.id == prompt.id);
        if reading.is_some_and(|read| read.status == PromptStatus::Pending) {
            return true;
        }
        if owed(entry, reading) {
            returned.push(ReturnedPrompt {
                prompt: prompt.clone(),
                withdrawal: reading.and_then(|read| read.withdrawal),
            });
        }
        false
    });
    returned
}

/// Whether `prompt_id` is one of the withdrawals `withdrawing` holds owed.
fn awaits_withdrawal(withdrawing: &[OwedWithdrawal], prompt_id: PromptId) -> bool {
    withdrawing
        .iter()
        .any(|awaited| awaited.prompt.id == prompt_id)
}

/// Whether `prompt_id` is one of the edits `editing` holds owed.
fn awaits_edit(editing: &[OwedEdit], prompt_id: PromptId) -> bool {
    editing.iter().any(|awaited| awaited.prompt.id == prompt_id)
}

/// A Prompt as it was submitted, read off the Session holding it.
pub(crate) fn initial_prompt(prompt: &Prompt) -> InitialPrompt {
    InitialPrompt {
        id: prompt.id,
        text: prompt.text.clone(),
        references: prompt.references.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
    }
}
