//! Prompt admission, ordering, delivery, and the queue mutations a client drives.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::anyhow;

use crate::protocol::{
    Activity, ActivityId, AdmitPromptRequest, AgentId, AgentIdentity, AgentSelection,
    ApprovalPosture, ApprovalPostureApplication, AttachmentBinding, AttachmentDescriptor, Author,
    ComposerReference, CreateSessionRequest, InitialPrompt, Message, MessageId, MessageRole,
    MessageStatus, ModelAvailability, Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus,
    ReferenceBinding, Session, SessionApprovalPosture, SessionCatalogChange, SessionChange,
    SessionId, SessionRevision, SessionSnapshot, SessionStatus, SessionUpdate, SkillInvocation,
    TextSpan, Turn, TurnId, TurnStatus,
};

use crate::storage::StorageSink;

use super::{
    SessionLiveState, SessionRecord, SessionStore, SessionStoreState, StoreOutcome,
    SummaryMetadata,
    compactions::{held_prompt_withdrawal, holding_turn},
    posture::{Asker, PastCeiling, PeerBeginning},
    projection::{active_turn_id, owes_a_turn},
    sidekick_reports::SentPrompt,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CreateSessionError {
    EmptyPrompt,
    InvalidWorkspace,
    PromptConflict,
    /// The identity the Session was to have is another Session's.
    SessionConflict,
    /// What it would begin as is past the asking Peer's ceiling.
    PastCeiling(PastCeiling),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AdmitPromptError {
    EmptyPrompt,
    SessionNotFound,
    /// The Session is a Subagent's, and a Subagent's Session is never offered
    /// a Prompt: its conversation is the Provider's to drive.
    SubagentSession,
    PromptConflict,
    /// The Session runs past the asking Peer's ceiling.
    PastCeiling(PastCeiling),
    /// The Prompt could not be recorded in the Session, for the reason given,
    /// so it was not admitted.
    Unrecorded(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptMutationError {
    SessionNotFound,
    PromptNotFound,
    PromptNotPending,
    /// The Session is running the Turn a Compaction request began, which
    /// takes no steer (ADR 0041), so a queued Prompt has nothing to be
    /// promoted into and stays queued.
    CompactionInProgress,
    /// The Session's Provider takes no steer into a Turn already working, as
    /// an ACP Provider does not (ADR 0087), so a queued Prompt promoted while
    /// one works has nothing to be promoted into and stays queued.
    SteerUnsupported,
    /// The Session runs past the asking Peer's ceiling, so the Prompt stays
    /// queued.
    PastCeiling(PastCeiling),
    /// The promotion could not be recorded in the Session, for the reason
    /// given, so the Prompt stays queued.
    Unrecorded(String),
}

/// Whether a Session's Provider takes a steer into a Turn already working.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SteerSupport {
    Supported,
    /// It does not, as an ACP Provider does not (ADR 0087): a Prompt written
    /// while a Turn works queues behind it.
    Unsupported,
}

/// What a promotion of a pending Prompt would be judged as now.
pub(crate) enum PromotionCandidate {
    /// It steers already, and a promotion changes nothing.
    AlreadySteering(Prompt),
    /// It is queued, and a steer admitted now would be delivered as
    /// `delivery`: steering the working Turn, or beginning a Turn of its own
    /// (`Queue`). `snapshot` is the Session it was read from.
    Queued {
        prompt: Prompt,
        delivery: PromptDelivery,
        snapshot: Box<SessionSnapshot>,
    },
}

/// A Prompt promoted to steer, and what its Provider is owed for it, as an
/// admission says it: a Turn of its own, a steer of the working Turn, or
/// nothing more, where it steered already.
pub(crate) struct Promotion {
    pub(crate) prompt: Prompt,
    pub(crate) disposition: PromptAdmissionDisposition,
}

pub(crate) struct PromptAdmission {
    pub(crate) prompt: Prompt,
    pub(crate) disposition: PromptAdmissionDisposition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptAdmissionDisposition {
    StartImmediately,
    SteerActive,
    /// A steer that joins the steers a completed Turn left waiting, to steer
    /// the Turn the first of them begins: nothing is asked of its Provider
    /// until that Turn works (ADR 0087).
    SteerNext,
    RemainPending,
}

/// What starting a delivered Turn with its Provider takes. It names the Turn
/// rather than carrying a copy of it: the commit that delivers a Turn stamps
/// when it started, so a copy taken before that commit would disagree with the
/// Turn every other reader sees.
pub(crate) struct DeliveredTurn {
    pub(crate) prompt: Prompt,
    pub(crate) turn_id: TurnId,
    pub(crate) agent: Option<AgentIdentity>,
    /// How many steers a completed Turn left waiting this Turn's delivery
    /// bound to it, each owed a steer of it once it works (ADR 0087).
    pub(crate) carried_steers_bound: usize,
}

pub(crate) enum DeliveredTurnStatus {
    Active,
    Failed { message: String },
}

pub(crate) fn earliest_pending_prompt<'a>(
    prompts: impl IntoIterator<Item = &'a Prompt>,
    delivery: PromptDelivery,
) -> Option<&'a Prompt> {
    prompts
        .into_iter()
        .filter(|prompt| prompt.status == PromptStatus::Pending && prompt.delivery == delivery)
        .min_by_key(|prompt| prompt.admission_order)
}

/// Fixed-size cryptographic fingerprint of a prompt's immutable request payload
/// (`text`, the span and URL of each reference, `skill_invocations`, and
/// `attachments`), stored on [`PromptOwner`] so the server-wide prompt index
/// never retains cloned prompt text or binding lists across uptime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PromptPayloadHash(blake3::Hash);

impl PromptPayloadHash {
    fn of(
        text: &str,
        references: &[ReferenceBinding],
        skill_invocations: &[SkillInvocation],
        attachments: &[AttachmentBinding],
    ) -> Self {
        let mut hasher = blake3::Hasher::new();
        hash_str(&mut hasher, text);
        // Matches `crate::protocol::same_references`: only span and target URL
        // are part of reference equality for prompt retry matching. Destructure
        // exhaustively so adding a new field forces an explicit decision here.
        hash_len(&mut hasher, references.len());
        for reference in references {
            let ReferenceBinding { span, target } = reference;
            let ComposerReference {
                url,
                item: _,
                display_key: _,
                title: _,
                state: _,
            } = target;
            hash_span(&mut hasher, *span);
            hash_str(&mut hasher, url);
        }
        hash_len(&mut hasher, skill_invocations.len());
        for invocation in skill_invocations {
            let SkillInvocation {
                skill_id,
                name,
                scope,
                span,
            } = invocation;
            hash_str(&mut hasher, skill_id.as_str());
            hash_str(&mut hasher, name);
            hash_opt_str(&mut hasher, scope.as_deref());
            hash_span(&mut hasher, *span);
        }
        hash_len(&mut hasher, attachments.len());
        for attachment in attachments {
            let AttachmentBinding {
                attachment_id,
                label,
                span,
            } = attachment;
            hash_str(&mut hasher, attachment_id.as_str());
            hash_str(&mut hasher, label);
            hash_span(&mut hasher, *span);
        }
        Self(hasher.finalize())
    }
}

impl From<&InitialPrompt> for PromptPayloadHash {
    fn from(prompt: &InitialPrompt) -> Self {
        Self::of(
            &prompt.text,
            &prompt.references,
            &prompt.skill_invocations,
            &prompt.attachments,
        )
    }
}

impl From<&Prompt> for PromptPayloadHash {
    fn from(prompt: &Prompt) -> Self {
        Self::of(
            &prompt.text,
            &prompt.references,
            &prompt.skill_invocations,
            &prompt.attachments,
        )
    }
}

/// Fixed-size cryptographic fingerprint of a prompt's [`Author`], keeping
/// [`PromptOwner`] free of cloned author strings.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct PromptAuthorHash(blake3::Hash);

impl PromptAuthorHash {
    pub(super) fn of(author: &Author) -> Self {
        let mut hasher = blake3::Hasher::new();
        match author {
            Author::Sidekick { session_id, title } => {
                hasher.update(&[0]);
                hasher.update(session_id.as_uuid().as_bytes());
                hash_str(&mut hasher, title);
            }
            Author::PeerSidekick {
                peer,
                fingerprint,
                act,
            } => {
                hasher.update(&[1]);
                hash_str(&mut hasher, peer);
                hash_str(&mut hasher, fingerprint);
                match act {
                    Some(act_id) => {
                        hasher.update(&[1]);
                        hasher.update(act_id.as_uuid().as_bytes());
                    }
                    None => {
                        hasher.update(&[0]);
                    }
                }
            }
            Author::Unknown => {
                hasher.update(&[2]);
            }
        }
        Self(hasher.finalize())
    }
}

fn hash_len(hasher: &mut blake3::Hasher, len: usize) {
    hasher.update(&(len as u64).to_le_bytes());
}

fn hash_str(hasher: &mut blake3::Hasher, value: &str) {
    hash_len(hasher, value.len());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut blake3::Hasher, value: Option<&str>) {
    match value {
        Some(value) => {
            hasher.update(&[1]);
            hash_str(hasher, value);
        }
        None => {
            hasher.update(&[0]);
        }
    }
}

fn hash_span(hasher: &mut blake3::Hasher, span: TextSpan) {
    let TextSpan { start, end } = span;
    hasher.update(&start.to_le_bytes());
    hasher.update(&end.to_le_bytes());
}

/// The Session a Prompt belongs to, alongside everything a retry of the request
/// that introduced it must match to be recognized as the same Prompt rather
/// than a conflicting one.
pub(super) struct PromptOwner {
    pub(super) session_id: SessionId,
    pub(super) payload: PromptPayloadHash,
    pub(super) origin: PromptOrigin,
    /// Whether this process admitted the prompt (rather than merely decoding it
    /// from storage on hydration). Admitted prompt owners stay indexed across
    /// eviction per ADR-0022; storage-decoded owners are pruned on eviction and
    /// reloaded from storage on demand.
    pub(super) admitted_here: bool,
}

/// Creation-only request fields kept boxed inside [`PromptOrigin::SessionCreation`]
/// so follow-up [`PromptOrigin::Admission`] entries carry zero heap allocations.
pub(super) struct CreationOwner {
    requested_execution_directory: PathBuf,
    canonical_execution_directory: PathBuf,
    agent_selection: Option<AgentSelection>,
    approval_posture: Option<ApprovalPosture>,
}

impl CreationOwner {
    fn matches_choices(&self, request: &CreateSessionRequest) -> bool {
        self.agent_selection == request.agent_selection
            && self.approval_posture == request.approval_posture
    }
}

pub(super) enum PromptOrigin {
    SessionCreation(Box<CreationOwner>),
    Admission {
        delivery: PromptDelivery,
        /// Fingerprint of who sent the prompt on the user's behalf, which an
        /// admission retry must name alike to be the same prompt.
        author: Option<PromptAuthorHash>,
    },
}

#[derive(Clone, Copy)]
enum CreationRetry {
    Ordinary,
    Prepared,
}

/// The delivery a Prompt admitted right now would actually receive.
///
/// A Steer joins the active Turn, but a Session running no Turn has nothing
/// to join, and a Continuation is settled by the next delivered Prompt rather
/// than steered. In both cases the Prompt begins a Turn of its own, which is a
/// queued delivery whatever the client asked for. Skill validation must judge
/// that effective delivery: a Provider that steers no Skills still starts
/// them.
pub(crate) fn effective_delivery(
    snapshot: &SessionSnapshot,
    requested: PromptDelivery,
) -> PromptDelivery {
    if requested == PromptDelivery::Steer && steerable_turn(snapshot).is_some() {
        PromptDelivery::Steer
    } else {
        PromptDelivery::Queue
    }
}

/// The active Turn a steer would join, if the Session is running one.
///
/// A Continuation is settled by the next delivered Prompt rather than
/// steered, so it is never the answer.
fn steerable_turn(snapshot: &SessionSnapshot) -> Option<TurnId> {
    let turn_id = active_turn_id(snapshot).ok().flatten()?;
    snapshot
        .turns
        .iter()
        .find(|turn| turn.id == turn_id && turn.accepts_steer())
        .map(|turn| turn.id)
}

impl SessionStoreState {
    /// Withdraws every Prompt persisted still pending with no Turn, whether it
    /// was admitted to begin a Turn, to steer one, or to wait in the queue. A
    /// Prompt is owed its delivery by the process that admitted it — nothing
    /// durable carries that debt across a stop, and no reader can be asked to
    /// wait on an Agent that will never be asked to answer — so restoring one
    /// is withdrawing it, exactly as interrupting it would have (ADR 0024). A
    /// queued Prompt is no exception: the Turn it waited behind is settled as
    /// failed at this same restoration, where no Provider runs to deliver
    /// anything after it, and delivering it here would have a Server begin
    /// Turns by itself as it starts or as a Session is first read, for work
    /// that did not finish. Its writer chooses again. Each is withdrawn
    /// `cancelled` with no reason named, but for one held behind a requested
    /// Compaction, manual or scheduled, which is withdrawn saying behind
    /// which, as Shaman stopping gracefully mid-Compaction withdraws it: the
    /// restart leaves the Compaction unfinished and nothing to deliver the
    /// Prompt (ADR 0041, 0073). Withdrawing it only marks it so; its text is
    /// recovered only by a client still holding it, since nothing that
    /// survives the stop carries it back to a composer.
    ///
    /// The exception is the Prompt a stored Worktree preparation can still
    /// bring to its Session's first Turn: that intention is the durable record
    /// of a Prompt still owed a Turn, and rejoining the preparation is what
    /// delivers it. Any other Prompt waiting in that Session is withdrawn as
    /// anywhere else, since nothing durable owes it anything. Once the
    /// preparation has recorded the Session it admitted, the delivery was
    /// this process's to make and nothing survives it.
    ///
    /// Deferred Sessions are passed over rather than reported: their histories
    /// have not been read yet, and hydrating one is what brings it here.
    pub(super) fn withdraw_stranded_prompts(
        &mut self,
        storage: &StorageSink,
        sessions: impl IntoIterator<Item = SessionId>,
    ) {
        for session_id in sessions {
            if self.is_deferred(session_id) {
                continue;
            }
            let Some(record) = self.sessions.get(&session_id) else {
                continue;
            };
            let rejoinable = self
                .resumable_preparations
                .contains(&session_id)
                .then(|| withheld_preparation_prompt(&record.snapshot))
                .flatten()
                .map(|prompt| prompt.id);
            let holding = holding_turn(&record.snapshot);
            let stranded = record
                .snapshot
                .prompts
                .iter()
                .filter(|prompt| {
                    prompt.status == PromptStatus::Pending
                        && Some(prompt.id) != rejoinable
                        && !record
                            .snapshot
                            .turns
                            .iter()
                            .any(|turn| turn.prompt_id == Some(prompt.id))
                })
                .map(|prompt| match holding {
                    Some(turn_id) if prompt.delivery == PromptDelivery::Steer => {
                        held_prompt_withdrawal(prompt.id, turn_id)
                    }
                    _ => SessionChange::PromptStatusChanged {
                        prompt_id: prompt.id,
                        status: PromptStatus::Cancelled,
                    },
                })
                .collect::<Vec<_>>();
            if stranded.is_empty() {
                continue;
            }
            if let Err(error) = self.commit(storage, session_id, stranded) {
                tracing::warn!("Restored Prompt could not be withdrawn: {error}");
            }
        }
    }
}

impl SessionStore {
    /// Reads the first line of the one durable delivery promise carried by an
    /// unadmitted Worktree preparation for the Reclaim audit log.
    pub(crate) async fn preparation_prompt_first_line(
        &self,
        session_id: SessionId,
    ) -> Result<Option<String>, String> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|error| error.to_string())?;
        Ok(self.snapshot(session_id).and_then(|snapshot| {
            withheld_preparation_prompt(&snapshot)
                .map(|prompt| prompt.text.lines().next().unwrap_or_default().to_owned())
        }))
    }

    /// Ends that delivery promise while preserving the Session and its Prompt
    /// history. Retirement is durable because cancellation is committed before
    /// the preparation intent is deleted.
    pub(crate) async fn retire_preparation_prompt(
        &self,
        session_id: SessionId,
    ) -> Result<(), String> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let prompt = state
            .sessions
            .get(&session_id)
            .and_then(|record| withheld_preparation_prompt(&record.snapshot))
            .cloned();
        if let Some(prompt) = &prompt {
            state
                .commit(
                    &self.storage,
                    session_id,
                    vec![SessionChange::PromptStatusChanged {
                        prompt_id: prompt.id,
                        status: PromptStatus::Cancelled,
                    }],
                )
                .map_err(|error| error.to_string())?;
        }
        state.resumable_preparations.remove(&session_id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn create(
        &self,
        request: CreateSessionRequest,
    ) -> Result<StoreOutcome<SessionSnapshot>, CreateSessionError> {
        let path = crate::paths::canonical(&request.execution_directory.path)
            .unwrap_or_else(|_| request.execution_directory.path.clone());
        self.create_in(
            request,
            crate::protocol::ResolvedWorkspace::directory(path),
            Vec::new(),
            None,
            None,
            false,
            None,
        )
    }

    /// [`Self::admit_asked_by`], asked by no Peer.
    #[cfg(test)]
    pub(crate) fn admit(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
        described: Vec<AttachmentDescriptor>,
        author: Option<Author>,
    ) -> Result<StoreOutcome<PromptAdmission>, AdmitPromptError> {
        self.admit_asked_by(session_id, request, described, author, None)
    }

    /// [`Self::promote_asked_by`], asked by no Peer.
    #[cfg(test)]
    pub(crate) fn promote(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        steering: SteerSupport,
    ) -> Result<Promotion, PromptMutationError> {
        self.promote_asked_by(session_id, prompt_id, steering, None)
    }

    /// Finds the Session an already admitted creation request made. This is
    /// the idempotency record once a completed Worktree preparation no longer
    /// needs its durable intent.
    #[cfg(test)]
    pub(crate) fn existing_creation(
        &self,
        request: &CreateSessionRequest,
    ) -> Result<Option<SessionSnapshot>, CreateSessionError> {
        self.existing_creation_with(request, CreationRetry::Ordinary)
    }

    /// Finds an admitted Session after its Worktree preparation intent has
    /// been deleted. Provider discovery may have resolved an implicit Agent
    /// Selection differently since admission, so the original Prompt content
    /// and execution location remain the durable idempotency facts here.
    pub(crate) fn existing_prepared_creation(
        &self,
        request: &CreateSessionRequest,
    ) -> Result<Option<SessionSnapshot>, CreateSessionError> {
        self.existing_creation_with(request, CreationRetry::Prepared)
    }

    fn existing_creation_with(
        &self,
        request: &CreateSessionRequest,
        retry: CreationRetry,
    ) -> Result<Option<SessionSnapshot>, CreateSessionError> {
        let payload = PromptPayloadHash::from(&request.prompt);
        self.existing_creation_with_hash(request, payload, retry)
    }

    fn existing_creation_with_hash(
        &self,
        request: &CreateSessionRequest,
        payload: PromptPayloadHash,
        retry: CreationRetry,
    ) -> Result<Option<SessionSnapshot>, CreateSessionError> {
        let canonical = {
            let state = self
                .state
                .lock()
                .expect("Session store lock is not poisoned");
            let Some(owner) = state.prompts.get(&request.prompt.id) else {
                return Ok(None);
            };
            if !owner.matches_creation_payload(request, payload) {
                return Err(CreateSessionError::PromptConflict);
            }
            match &owner.origin {
                PromptOrigin::SessionCreation(creation) => {
                    if matches!(retry, CreationRetry::Ordinary)
                        && !creation.matches_choices(request)
                    {
                        return Err(CreateSessionError::PromptConflict);
                    }
                    if creation.requested_execution_directory == request.execution_directory.path {
                        return Ok(Some(snapshot_for_owner(&state, owner)));
                    }
                    creation.canonical_execution_directory.clone()
                }
                PromptOrigin::Admission { .. } if matches!(retry, CreationRetry::Prepared) => {
                    let record = state
                        .sessions
                        .get(&owner.session_id)
                        .expect("Prompt owner always references its Session");
                    if !(record.snapshot.session.parent.is_none()
                        && record.snapshot.prompts.iter().any(|prompt| {
                            prompt.id == request.prompt.id
                                && prompt.admission_order == PromptOrder::INITIAL
                        }))
                    {
                        return Err(CreateSessionError::PromptConflict);
                    }
                    record.snapshot.session.execution_directory.path.clone()
                }
                PromptOrigin::Admission { .. } => return Err(CreateSessionError::PromptConflict),
            }
        };
        let execution_path = crate::paths::canonical(&request.execution_directory.path)
            .map_err(|_| CreateSessionError::PromptConflict)?;
        if execution_path != canonical {
            return Err(CreateSessionError::PromptConflict);
        }
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let owner = state
            .prompts
            .get(&request.prompt.id)
            .expect("caller's in-use hydration guard keeps the Prompt owner indexed");
        Ok(Some(snapshot_for_owner(&state, owner)))
    }

    pub(crate) fn persist_prepared_session(&self, id: SessionId) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        let record = state
            .sessions
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("Prepared Session no longer exists"))?;
        // Observation or grouping may have advanced metadata while destination
        // validation awaited. Persist the current record under its store lock.
        let save = record.take_save()?;
        self.storage.location_changed(
            save,
            record.snapshot.session.clone(),
            crate::storage::LocationLanding::keeping(record.moved_from.as_deref().cloned()),
            record.snapshot.revision,
        )?;
        Ok(())
    }

    /// Creates a Session in `location` whose first Prompt binds the
    /// Attachments `described` describes: what admission answered for each
    /// binding the Prompt carries. A Session a Worktree preparation intended
    /// takes the identity it was intended under. `author` names who began it
    /// on the user's behalf, where the user did not: its first Prompt, and
    /// the Message that Prompt becomes, name it as their author.
    /// `beginning` says what a Peer asks to begin, where one does: see
    /// [`super::SessionStoreState::opening_posture`].
    // Each is something different its one caller holds apart.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_in(
        &self,
        request: CreateSessionRequest,
        mut location: crate::protocol::ResolvedWorkspace,
        described: Vec<AttachmentDescriptor>,
        intended_session: Option<SessionId>,
        author: Option<Author>,
        title_pending: bool,
        beginning: Option<PeerBeginning<'_>>,
    ) -> Result<StoreOutcome<SessionSnapshot>, CreateSessionError> {
        if request.prompt.text.trim().is_empty() {
            return Err(CreateSessionError::EmptyPrompt);
        }

        // A Prompt id is claimed for the life of the server, so a retry always
        // finds the Session that Prompt already made — including one whose
        // Prompt was withdrawn by an interrupt, which answers with that
        // Session and its Cancelled Prompt rather than making a second Session
        // or starting the withdrawn work again. Asking for that work again is
        // a new Prompt, which is what a client's retry after a withdrawal
        // submits (ADR 0024).
        let payload = PromptPayloadHash::from(&request.prompt);
        if let Some(snapshot) =
            self.existing_creation_with_hash(&request, payload, CreationRetry::Ordinary)?
        {
            return Ok(StoreOutcome::Existing(snapshot));
        }

        let execution_path = crate::paths::canonical(&request.execution_directory.path)
            .map_err(|_| CreateSessionError::InvalidWorkspace)?;
        if !execution_path.is_dir() {
            return Err(CreateSessionError::InvalidWorkspace);
        }

        let beginning =
            beginning.map(|beginning| (beginning, self.settings.borrow().settings.clone()));
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(owner) = state.prompts.get(&request.prompt.id) {
            if owner.matches_canonical_creation(&request, payload, &execution_path) {
                return Ok(StoreOutcome::Existing(snapshot_for_owner(&state, owner)));
            }
            return Err(CreateSessionError::PromptConflict);
        }
        // Before anything is made for it. What its retry is matched by stays
        // what was asked, whatever it is held to.
        let opening_posture = match &beginning {
            Some((beginning, settings)) => state
                .opening_posture(request.approval_posture.as_ref(), beginning, settings)
                .map_err(CreateSessionError::PastCeiling)?,
            None => request.approval_posture.clone(),
        };

        // Discovery and Skill validation happen before admission. A path may
        // have been retargeted meanwhile; never pair another directory's
        // Repository association with the directory the Agent will execute in.
        if location
            .execution_directory
            .as_ref()
            .map(|directory| &directory.path)
            != Some(&execution_path)
        {
            return Err(CreateSessionError::InvalidWorkspace);
        }
        // The Workspace it is begun in is known from now on, by the root it is
        // presented by, whether or not this Session outlives it; and
        // whatever another identity was entered for its directory, or for
        // where that Workspace is presented, is superseded, its Icon and
        // Description passing to the Workspace where it has none.
        self.enter_workspace(
            &mut state,
            &location.workspace.id,
            Some(&location.workspace),
            crate::storage::WorkspaceProvenance::Session,
        );
        let inherited =
            self.retire_superseded(&mut state, &location.workspace, Some(&execution_path), None);
        let workspace_id = location.workspace.id.clone();
        // The table is authoritative for a Workspace's Icon and Description;
        // a freshly resolved `location.workspace` never carries either of its
        // own, so this is the one place a newly created Session's Workspace
        // picks them up. It is what lets a second Session in a Workspace that
        // already carries both skip the Workspace Errand outright, its own
        // `workspace.icon` and `workspace.description` already `Some` the
        // moment `Derivation::derive` looks at them.
        state.dress_workspace(&mut location.workspace);
        let title = request.prompt.text.trim().to_owned();
        // An identity chosen for it is the Session's only where no other
        // Session holds it; one already begun with this Prompt answered above.
        if let Some(intended) = intended_session
            && state.sessions.contains_key(&intended)
        {
            return Err(CreateSessionError::SessionConflict);
        }
        let session_id = intended_session.unwrap_or_default();
        // The Session is Working from this moment: its Prompt is admitted to
        // begin a Turn, and the elapsed time every surface reads is attributed
        // from here rather than from whenever the Provider answers (ADR 0024).
        let timestamp = state.next_timestamp();
        let prompt = Prompt {
            id: request.prompt.id,
            text: request.prompt.text.clone(),
            references: request.prompt.references.clone(),
            skill_invocations: request.prompt.skill_invocations.clone(),
            attachments: request.prompt.attachments.clone(),
            delivery: PromptDelivery::Steer,
            admission_order: PromptOrder::INITIAL,
            status: PromptStatus::Pending,
            withdrawal: None,
            taken: None,
            author: author.clone(),
            refused_in: None,
        };
        let prompt_id = prompt.id;
        let mut attachments = Vec::with_capacity(described.len());
        crate::session_projection::describe_attachments(&mut attachments, described);
        let linked_issues = created_links(&request.linked_issues, timestamp);
        let linked_pull_requests =
            super::pull_request_links::beginning_links(&request.linked_pull_requests, timestamp);
        let snapshot = SessionSnapshot {
            linked_issues: linked_issues.clone(),
            linked_pull_requests: linked_pull_requests.clone(),
            title: title.clone(),
            title_pending,
            // A Session begins with none: the Icon beside its Title arrives
            // only once an Errand has derived one, and a Session that never
            // gets one draws just as cleanly.
            icon: None,
            session: Session {
                pending_move: None,
                checkout: location.checkout,
                context_fill: None,
                prompt_cache: None,
                id: session_id,
                execution_directory: crate::protocol::ExecutionDirectory {
                    path: execution_path.clone(),
                },
                workspace: location.workspace,
                agent_selection: request.agent_selection.clone(),
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: opening_posture.map(|value| SessionApprovalPosture {
                    value,
                    pinned: true,
                    application: ApprovalPostureApplication::Applied,
                    clamped: false,
                }),
                status: SessionStatus::Active,
                working_since: Some(timestamp),
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: vec![prompt],
            turns: Vec::new(),
            messages: Vec::new(),
            activities: Vec::new(),
            transcript: Vec::new(),
            // A Session begins having delegated nothing, so there is nothing
            // below it to roll up.
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: crate::protocol::SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            running_subagents: 0,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            attachments,
            queued_delegations: 0,
        };
        let summary = SummaryMetadata {
            checkout_state: None,
            // And it begins active: a Session created by a Prompt is work
            // beginning, which is the opposite of work set aside.
            settled_at: None,
            standing_inputs: Default::default(),
            // And with nothing consumed: no Turn has run to report anything.
            total_usage: None,
            created_at: timestamp,
            updated_at: timestamp,
        };
        state.prompts.insert(
            request.prompt.id,
            PromptOwner {
                session_id,
                payload,
                origin: PromptOrigin::SessionCreation(Box::new(CreationOwner {
                    requested_execution_directory: request.execution_directory.path,
                    canonical_execution_directory: execution_path,
                    agent_selection: request.agent_selection,
                    approval_posture: request.approval_posture,
                })),
                admitted_here: true,
            },
        );
        state.sessions.insert(
            session_id,
            Box::new(SessionRecord {
                snapshot: snapshot.clone(),
                summary,
                updates: Default::default(),
                live: Some(Box::new(SessionLiveState {
                    context_breakdown: super::HeldContextBreakdown::Absent,
                    turn_start_admissions: HashMap::from([(prompt_id, timestamp)]),
                    ..Default::default()
                })),
                next_prompt_order: PromptOrder(2),
                // A top-level Session owns its actor by having no parent.
                brokered: false,
                issue_context: None,
                moved_from: None,
                heard_peers: beginning
                    .iter()
                    .map(|(beginning, _)| beginning.selection.peer.to_owned())
                    .collect(),
                pull_request_context: None,
                server_watches: Default::default(),
                // Storage has never held it, so its first save writes it
                // whole.
                unsaved: crate::storage::Unsaved::created(),
                used_at: std::time::Instant::now(),
            }),
        );
        state.publish_catalog_change(SessionCatalogChange::Created { session_id });
        drop(state);
        if inherited {
            // What a superseded entry carried now dresses the Workspace, so
            // every Session already grouped there wears it too.
            self.regroup_workspace(&workspace_id);
        }
        Ok(StoreOutcome::Created(snapshot))
    }

    /// Admits a Prompt binding the Attachments `described` describes: what
    /// admission answered for each binding the Prompt carries. `author` names
    /// who sent it on the user's behalf, where the user did not; the Prompt and
    /// the Message it becomes carry it. `peer` is the fingerprint of the Peer
    /// asking, where one does, which is refused where the Session runs past
    /// its ceiling; as is a Sidekick here, held to the ceilings of the Peers it
    /// has taken words of (ADR-0107).
    pub(crate) fn admit_asked_by(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
        described: Vec<AttachmentDescriptor>,
        author: Option<Author>,
        peer: Option<&str>,
    ) -> Result<StoreOutcome<PromptAdmission>, AdmitPromptError> {
        if request.prompt.text.trim().is_empty() {
            return Err(AdmitPromptError::EmptyPrompt);
        }

        let payload = PromptPayloadHash::from(&request.prompt);
        let author_hash = author.as_ref().map(PromptAuthorHash::of);
        let asker = Asker::of(peer, author.as_ref());

        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(owner) = state.prompts.get(&request.prompt.id) {
            if owner.matches_admission(session_id, request.delivery, payload, author_hash) {
                let prompt = state
                    .sessions
                    .get(&session_id)
                    .and_then(|record| {
                        record
                            .snapshot
                            .prompts
                            .iter()
                            .find(|prompt| prompt.id == request.prompt.id)
                    })
                    .expect("Prompt owner always references its Prompt")
                    .clone();
                return Ok(StoreOutcome::Existing(PromptAdmission {
                    prompt,
                    disposition: PromptAdmissionDisposition::RemainPending,
                }));
            }
            return Err(AdmitPromptError::PromptConflict);
        }

        match state.sessions.get(&session_id) {
            None => return Err(AdmitPromptError::SessionNotFound),
            Some(record) if record.snapshot.session.is_subagent() => {
                return Err(AdmitPromptError::SubagentSession);
            }
            Some(_) => {}
        }
        state
            .refuse_work_past_ceiling(session_id, asker, &self.settings)
            .map_err(AdmitPromptError::PastCeiling)?;
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        let admission_order = record.next_prompt_order;
        let next_prompt_order = PromptOrder(
            admission_order
                .0
                .checked_add(1)
                .expect("Prompt admission order space is not exhausted"),
        );
        let active_turn = active_turn_id(&record.snapshot)
            .expect("stored Sessions preserve the one-active-Turn invariant");
        let (disposition, steer_target) = match (active_turn, request.delivery) {
            (None, _) => (PromptAdmissionDisposition::StartImmediately, None),
            // A steer with no steerable Turn to join begins a Turn of its own
            // rather than waiting behind the Continuation that is running.
            (Some(_), PromptDelivery::Steer) => match steerable_turn(&record.snapshot) {
                Some(turn_id) => (PromptAdmissionDisposition::SteerActive, Some(turn_id)),
                None => (PromptAdmissionDisposition::StartImmediately, None),
            },
            (Some(_), PromptDelivery::Queue) => (PromptAdmissionDisposition::RemainPending, None),
            // Refused as the Prompt is admitted; queued were it ever not.
            (Some(_), PromptDelivery::Unknown) => (PromptAdmissionDisposition::RemainPending, None),
        };
        let prompt = Prompt {
            id: request.prompt.id,
            text: request.prompt.text.clone(),
            references: request.prompt.references.clone(),
            skill_invocations: request.prompt.skill_invocations.clone(),
            attachments: request.prompt.attachments.clone(),
            delivery: request.delivery,
            admission_order,
            status: PromptStatus::Pending,
            withdrawal: None,
            taken: None,
            author: author.clone(),
            refused_in: None,
        };
        // A steer with no Turn to steer, admitted while a completed Turn's
        // steers wait to begin the next, joins them and steers that Turn
        // in the order written, owed no Turn of its own (ADR 0087).
        let carried = steer_target.is_none() && record.joins_carried_steers(&prompt);
        let disposition = if carried {
            PromptAdmissionDisposition::SteerNext
        } else {
            disposition
        };
        // Work has arrived for this Session, so it is no longer set aside. The
        // marker goes before the commit, so the summary that commit persists is
        // the active one and the announcement follows the Prompt it belongs to.
        let reactivation = record.reactivate(session_id);
        // An admission owed its own Turn begins Working with the commit that
        // admits it, so the commit stamps the admission moment it derives
        // that reading from (ADR 0024).
        let turn_start = matches!(disposition, PromptAdmissionDisposition::StartImmediately)
            .then_some(prompt.id);
        // Every client learns what an Attachment is before any Prompt binds
        // it, and only once for the life of the Session.
        let undescribed = described
            .into_iter()
            .filter(|descriptor| record.snapshot.attachment(&descriptor.id).is_none())
            .collect::<Vec<_>>();
        let mut changes = Vec::with_capacity(2);
        if !undescribed.is_empty() {
            changes.push(SessionChange::AttachmentsDescribed {
                attachments: undescribed,
            });
        }
        changes.push(SessionChange::PromptAdded {
            prompt: prompt.clone(),
        });
        // And it is owed Reports of the work the Prompt sets going, from the
        // step that admits it, before any Turn can take it — while its own
        // Session is held to be told.
        if let Some(sidekick) = author
            .as_ref()
            .and_then(Author::sidekick_session)
            .filter(|sidekick| state.sessions.contains_key(sidekick))
        {
            state
                .sessions
                .get_mut(&session_id)
                .expect("Session existence was checked while holding the store lock")
                .live_mut()
                .sidekick_prompts
                .push(SentPrompt::new(sidekick, prompt.id));
        }
        state.note_heard(session_id, peer);
        // A commit that fails is refused rather than unwound under the lock:
        // a panic here would leave every later reader of the store failing.
        if let Err(error) = state.commit_admission(&self.storage, session_id, changes, turn_start) {
            return Err(AdmitPromptError::Unrecorded(format!("{error:#}")));
        }
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        record.next_prompt_order = next_prompt_order;
        if let Some(turn_id) = steer_target {
            record.live_mut().steer_targets.insert(prompt.id, turn_id);
        }
        if carried {
            record.carry_behind(prompt.id);
        }
        state.prompts.insert(
            request.prompt.id,
            PromptOwner {
                session_id,
                payload,
                origin: PromptOrigin::Admission {
                    delivery: request.delivery,
                    author: author_hash,
                },
                admitted_here: true,
            },
        );
        if let Some(change) = reactivation {
            state.publish_catalog_change(change);
        }
        Ok(StoreOutcome::Created(PromptAdmission {
            prompt,
            disposition,
        }))
    }

    pub(crate) fn deliver_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        agent_id: Option<AgentId>,
        delivered_turn_status: DeliveredTurnStatus,
    ) -> anyhow::Result<Option<DeliveredTurn>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        self.deliver_prompt_under_lock(
            &mut state,
            session_id,
            prompt_id,
            agent_id,
            delivered_turn_status,
        )
    }

    /// [`Self::deliver_prompt`], for one already holding the store's lock.
    pub(super) fn deliver_prompt_under_lock(
        &self,
        state: &mut SessionStoreState,
        session_id: SessionId,
        prompt_id: PromptId,
        agent_id: Option<AgentId>,
        delivered_turn_status: DeliveredTurnStatus,
    ) -> anyhow::Result<Option<DeliveredTurn>> {
        let (prompt, agent) = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if active_turn_id(&record.snapshot)?.is_some() {
                return Ok(None);
            }
            let prompt = record
                .snapshot
                .prompts
                .iter()
                .find(|prompt| prompt.id == prompt_id)
                .ok_or_else(|| anyhow!("Prompt delivery referenced an unknown Prompt"))?;
            if prompt.status != PromptStatus::Pending {
                return Ok(None);
            }
            let agent = agent_id.and_then(|agent| {
                record
                    .snapshot
                    .session
                    .agent_selection
                    .clone()
                    .map(|selection| AgentIdentity { agent, selection })
            });
            (prompt.clone(), agent)
        };
        let (turn_status, failure_message) = match delivered_turn_status {
            DeliveredTurnStatus::Active => (TurnStatus::Active, None),
            DeliveredTurnStatus::Failed { message } => (TurnStatus::Failed, Some(message)),
        };
        let (mut delivered, mut changes) = prepare_prompt_delivery(prompt, agent, turn_status);
        if let Some(message) = failure_message {
            changes.push(SessionChange::ActivityAdded {
                activity: Activity::Error {
                    id: ActivityId::new(),
                    turn_id: delivered.turn_id,
                    text: message,
                },
            });
            // A Turn failed as it is delivered takes none of the steers a
            // completed Turn left to steer it (ADR 0087).
            changes.extend(
                state
                    .sessions
                    .get(&session_id)
                    .expect("Session existence was checked while holding the store lock")
                    .carried_steer_withdrawals(prompt_id, delivered.turn_id),
            );
        }
        changes.extend(state.owed_remote_notices(session_id, delivered.turn_id));
        state.commit_delivery(
            &self.storage,
            session_id,
            delivered.turn_id,
            std::slice::from_ref(&delivered.prompt),
            changes,
        )?;
        state.forget_owed_remote_notices(session_id);
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        if let Some(live) = record.live.as_deref_mut() {
            live.steer_targets.remove(&prompt_id);
        }
        delivered.carried_steers_bound = record.bind_carried_steers(prompt_id, delivered.turn_id);
        if let Some(live) = record.live.as_deref_mut()
            && live.selection_retry_prompt == Some(prompt_id)
        {
            live.selection_retry_prompt = None;
        }
        Ok(Some(delivered))
    }

    /// Whether `prompt_id` still waits in `session_id` as it was admitted:
    /// neither delivered nor withdrawn.
    pub(crate) fn is_prompt_pending(&self, session_id: SessionId, prompt_id: PromptId) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.sessions.get(&session_id).is_some_and(|record| {
            record
                .snapshot
                .prompts
                .iter()
                .any(|prompt| prompt.id == prompt_id && prompt.status == PromptStatus::Pending)
        })
    }

    /// Whether `session_id` still owes a Turn to a Prompt admitted to begin
    /// one: held behind a Compaction's Turn, say, or admitted while nothing
    /// ran.
    pub(crate) fn owes_a_turn_start(&self, session_id: SessionId) -> bool {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .get(&session_id)
            .is_some_and(|record| owes_a_turn(&record.snapshot, record.turn_start_admissions()))
    }

    pub(crate) fn next_pending_steer(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
    ) -> anyhow::Result<Option<Prompt>> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        record.next_pending_steer(turn_id)
    }

    /// Records `prompt_id` delivered into `turn_id`, which its Provider has
    /// taken as a steer. The actor asks for steers earliest first, but a
    /// promotion may bind an earlier Prompt while a later one is on its way
    /// to the Provider, so what the Provider took is recorded whatever its
    /// order, and the earlier one is steered after it.
    pub(crate) fn deliver_steer(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        prompt_id: PromptId,
    ) -> anyhow::Result<Option<Prompt>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let prompt = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            let Some(prompt) = record.pending_steer(turn_id, prompt_id)? else {
                return Ok(None);
            };
            prompt.clone()
        };
        let mut changes = Vec::with_capacity(2);
        append_steer_delivery_changes(&mut changes, &prompt, turn_id);
        changes.push(taken(prompt_id, turn_id));
        state.commit_delivery(
            &self.storage,
            session_id,
            turn_id,
            std::slice::from_ref(&prompt),
            changes,
        )?;
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        if let Some(live) = record.live.as_deref_mut() {
            live.steer_targets.remove(&prompt_id);
        }
        let mut delivered = prompt;
        delivered.status = PromptStatus::Delivered;
        Ok(Some(delivered))
    }

    /// Records that the Provider of `turn_id` refused the steer `prompt_id`
    /// for the reason `message` says: the Error stands in the Turn, and the
    /// Prompt waits for the Turn to end, marked refused, its writer free to
    /// take it back meanwhile (ADR 0087).
    pub(crate) fn report_steer_failure(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        prompt_id: PromptId,
        message: String,
    ) -> anyhow::Result<Option<SessionUpdate>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if record.pending_steer(turn_id, prompt_id)?.is_none() {
                return Ok(None);
            }
        }
        // It stays bound to the Turn, which it waits for to end, and is
        // not asked again (ADR 0087).
        state
            .commit(
                &self.storage,
                session_id,
                vec![
                    SessionChange::ActivityAdded {
                        activity: Activity::Error {
                            id: ActivityId::new(),
                            turn_id,
                            text: message,
                        },
                    },
                    SessionChange::PromptRefused { prompt_id, turn_id },
                ],
            )
            .map(Some)
    }

    /// Records that `turn_id` cannot take the steer `prompt_id`, its Provider
    /// taking no steer into a working Turn (ADR 0087): the Prompt waits for
    /// the Turn to end, marked refused, as one its Provider refused does, but
    /// with no Error in the Turn, since nothing went wrong. It reaches a Turn
    /// so only by a race, or from a Peer that offers steering every Provider.
    pub(crate) fn hold_unsteerable(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        prompt_id: PromptId,
    ) -> anyhow::Result<Option<SessionUpdate>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if record.pending_steer(turn_id, prompt_id)?.is_none() {
                return Ok(None);
            }
        }
        state
            .commit(
                &self.storage,
                session_id,
                vec![SessionChange::PromptRefused { prompt_id, turn_id }],
            )
            .map(Some)
    }

    /// Records a steer Shaman itself would not hand its Provider: its
    /// Worktree recreated under the working Agent, or a Skill it binds no
    /// longer valid there. Unlike a steer its Provider refused, which waits
    /// for its Turn to end (ADR 0087), it fails where it stands: its durable
    /// Message and safe bindings remain beside the visible Error, and its
    /// terminal status keeps the continuation boundary from later claiming
    /// it was delivered.
    pub(crate) fn fail_skill_steer(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        prompt_id: PromptId,
        message: String,
    ) -> anyhow::Result<Option<SessionUpdate>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let prompt = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            let Some(prompt) = record.pending_steer(turn_id, prompt_id)? else {
                return Ok(None);
            };
            prompt.clone()
        };
        let update = state.commit(
            &self.storage,
            session_id,
            vec![
                SessionChange::PromptStatusChanged {
                    prompt_id,
                    status: PromptStatus::Failed,
                },
                SessionChange::MessageAdded {
                    message: delivered_message(&prompt, turn_id),
                },
                SessionChange::ActivityAdded {
                    activity: Activity::Error {
                        id: ActivityId::new(),
                        turn_id,
                        text: message,
                    },
                },
            ],
        )?;
        if let Some(live) = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock")
            .live
            .as_deref_mut()
        {
            live.steer_targets.remove(&prompt_id);
        }
        Ok(Some(update))
    }

    pub(crate) fn continuation_boundary(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
    ) -> anyhow::Result<Vec<Prompt>> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let delivered = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if active_turn_id(&record.snapshot)? != Some(turn_id) {
                return Err(anyhow!("Turn is not the active Turn for this Session"));
            }
            let mut prompts = record
                .snapshot
                .prompts
                .iter()
                .filter(|prompt| {
                    prompt.status == PromptStatus::Pending
                        && prompt.delivery == PromptDelivery::Steer
                        && !record
                            .live()
                            .is_some_and(|live| live.turn_start_admissions.contains_key(&prompt.id))
                })
                .cloned()
                .collect::<Vec<_>>();
            prompts.sort_unstable_by_key(|prompt| record.steer_order(prompt));
            prompts
        };
        if delivered.is_empty() {
            return Ok(delivered);
        }

        let mut changes = Vec::with_capacity(delivered.len() * 2);
        for prompt in &delivered {
            changes.extend([
                SessionChange::PromptStatusChanged {
                    prompt_id: prompt.id,
                    status: PromptStatus::Delivered,
                },
                SessionChange::MessageAdded {
                    message: delivered_message(prompt, turn_id),
                },
                taken(prompt.id, turn_id),
            ]);
        }
        state.commit_delivery(&self.storage, session_id, turn_id, &delivered, changes)?;
        Ok(delivered
            .into_iter()
            .map(|mut prompt| {
                prompt.status = PromptStatus::Delivered;
                prompt
            })
            .collect())
    }

    /// How a promotion ("Steer now") of `prompt_id` would be judged were it
    /// carried out now, read without changing anything, so the checks an
    /// admission makes of a steer can be made before it is
    /// ([`Self::promote_asked_by`]).
    pub(crate) fn promotion_candidate(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        steering: SteerSupport,
    ) -> Result<PromotionCandidate, PromptMutationError> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or(PromptMutationError::SessionNotFound)?;
        Ok(match promotable(&record.snapshot, prompt_id, steering)? {
            Promotable::Steering(prompt) => PromotionCandidate::AlreadySteering(prompt.clone()),
            Promotable::Queued(prompt) => PromotionCandidate::Queued {
                prompt: prompt.clone(),
                delivery: effective_delivery(&record.snapshot, PromptDelivery::Steer),
                snapshot: Box::new(record.snapshot.clone()),
            },
        })
    }

    /// Promotes the queued `prompt_id` to steer, as the admission of a steer
    /// made at this moment would take it: bound to the working Turn where
    /// one takes a steer; joined behind the steers a completed Turn left
    /// waiting to begin the next, to steer that Turn and owed nothing more,
    /// where they wait and it binds no Skill (ADR 0087); and otherwise —
    /// under a Continuation, or with no Turn at all — owed a Turn of its own
    /// from this commit, as a steer admitted then is, or from when it was
    /// first owed one, where it was owed one already. Under the Turn a
    /// requested Compaction began it is refused and
    /// stays queued (ADR 0041), and so it is under any working Turn where
    /// `steering` says its Provider takes no steer (ADR 0087). One already a
    /// steer is answered as it stands, and nothing more is owed for it. Like
    /// an admission, it brings back a Session the user had set aside.
    ///
    /// Judged afresh under the store's lock: what the checks read before it
    /// may have moved on, and the Provider actor repeats them as it steers.
    /// `peer` is the fingerprint of the Peer asking, where one does, which is
    /// refused as [`Self::admit_asked_by`] refuses it.
    pub(crate) fn promote_asked_by(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        steering: SteerSupport,
        peer: Option<&str>,
    ) -> Result<Promotion, PromptMutationError> {
        let asker = Asker::of(peer, None);
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or(PromptMutationError::SessionNotFound)?;
        let mut prompt = match promotable(&record.snapshot, prompt_id, steering)? {
            Promotable::Steering(prompt) => {
                return Ok(Promotion {
                    prompt: prompt.clone(),
                    disposition: PromptAdmissionDisposition::RemainPending,
                });
            }
            Promotable::Queued(prompt) => prompt.clone(),
        };
        state
            .refuse_work_past_ceiling(session_id, asker, &self.settings)
            .map_err(PromptMutationError::PastCeiling)?;
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        // Under a working Turn that takes a steer the Prompt is bound to it,
        // whatever it was owed before: one queued while no Turn ran was owed
        // a Turn of its own as it was admitted, and stops being owed one as
        // it is bound, so the start its admission asked for comes to nothing.
        // With no such Turn, one owed a Turn already keeps the moment it was
        // first owed one, and its start is asked for again all the same: the
        // actor may hold the queue's starts by their delivery rather than by
        // the Prompt — behind a Move waiting, say — which this changes, and a
        // start for a Prompt delivered meanwhile begins nothing.
        let steer_target = steerable_turn(&record.snapshot);
        // With no such Turn, while steers a completed Turn left wait to begin
        // the next, it joins them as a steer admitted then would, and is owed
        // a Turn of its own no longer (ADR 0087).
        let carried = steer_target.is_none()
            && record.joins_carried_steers(&Prompt {
                delivery: PromptDelivery::Steer,
                ..prompt.clone()
            });
        let disposition = match steer_target {
            Some(_) => PromptAdmissionDisposition::SteerActive,
            None if carried => PromptAdmissionDisposition::SteerNext,
            None => PromptAdmissionDisposition::StartImmediately,
        };
        let owed_since = match disposition {
            PromptAdmissionDisposition::SteerActive | PromptAdmissionDisposition::SteerNext => {
                record
                    .live
                    .as_deref_mut()
                    .and_then(|live| live.turn_start_admissions.remove(&prompt_id))
            }
            _ => None,
        };
        let turn_start = (disposition == PromptAdmissionDisposition::StartImmediately
            && !record
                .live()
                .is_some_and(|live| live.turn_start_admissions.contains_key(&prompt_id)))
        .then_some(prompt_id);
        let reactivation = record.reactivate(session_id);
        state.note_heard(session_id, peer);
        if let Err(error) = state.commit_admission(
            &self.storage,
            session_id,
            vec![SessionChange::PromptDeliveryChanged {
                prompt_id,
                delivery: PromptDelivery::Steer,
            }],
            turn_start,
        ) {
            // Nothing landed, so the Prompt is still owed what it was.
            if let (Some(owed_since), Some(record)) =
                (owed_since, state.sessions.get_mut(&session_id))
            {
                record
                    .live_mut()
                    .turn_start_admissions
                    .insert(prompt_id, owed_since);
            }
            return Err(PromptMutationError::Unrecorded(format!("{error:#}")));
        }
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        if let Some(turn_id) = steer_target {
            record.live_mut().steer_targets.insert(prompt_id, turn_id);
        }
        // It became a steer now, and stands among the steers so (#837).
        let steered_since = record.next_prompt_order;
        record.next_prompt_order = PromptOrder(
            steered_since
                .0
                .checked_add(1)
                .expect("Prompt admission order space is not exhausted"),
        );
        record
            .live_mut()
            .steered_since
            .insert(prompt_id, steered_since);
        if carried {
            record.carry_behind(prompt_id);
        }
        if let Some(change) = reactivation {
            state.publish_catalog_change(change);
        }
        prompt.delivery = PromptDelivery::Steer;
        Ok(Promotion {
            prompt,
            disposition,
        })
    }

    /// Takes `prompt_id` back from where it waits, at its writer's asking:
    /// a queued Prompt, or a steer its Provider refused that waits for the
    /// working Turn to end. Any other steer is refused, and one cancelled
    /// already answers as it stands.
    pub(crate) fn cancel(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt, PromptMutationError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut prompt = state
            .sessions
            .get(&session_id)
            .ok_or(PromptMutationError::SessionNotFound)?
            .snapshot
            .prompts
            .iter()
            .find(|prompt| prompt.id == prompt_id)
            .ok_or(PromptMutationError::PromptNotFound)?
            .clone();
        if prompt.status == PromptStatus::Cancelled {
            return Ok(prompt);
        }
        // Of the steers, only one its Provider refused may be taken back
        // while it waits for that Turn to end: the Agent may already hold
        // any other (ADR 0087).
        let record = &state.sessions[&session_id];
        let active = active_turn_id(&record.snapshot)
            .expect("stored Sessions preserve the one-active-Turn invariant");
        let takeable = prompt.status == PromptStatus::Pending
            && (prompt.delivery == PromptDelivery::Queue || prompt.waits_refused(active));
        if !takeable {
            return Err(PromptMutationError::PromptNotPending);
        }
        state
            .commit(
                &self.storage,
                session_id,
                vec![SessionChange::PromptStatusChanged {
                    prompt_id,
                    status: PromptStatus::Cancelled,
                }],
            )
            .expect("Prompt cancellation preserves Session invariants");
        let record = state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock");
        if let Some(live) = record.live.as_deref_mut() {
            if live.selection_retry_prompt == Some(prompt_id) {
                live.selection_retry_prompt = None;
            }
            live.steer_targets.remove(&prompt_id);
        }
        prompt.status = PromptStatus::Cancelled;
        Ok(prompt)
    }
}

/// A pending Prompt a promotion may take.
enum Promotable<'a> {
    /// It steers already.
    Steering(&'a Prompt),
    /// It is queued, and nothing a Compaction request began holds it so.
    Queued(&'a Prompt),
}

/// The Prompt `prompt_id` of `snapshot`, where a promotion may take it: still
/// pending, and either steering already or queued where no requested
/// Compaction's Turn runs (ADR 0041).
fn promotable(
    snapshot: &SessionSnapshot,
    prompt_id: PromptId,
    steering: SteerSupport,
) -> Result<Promotable<'_>, PromptMutationError> {
    let prompt = snapshot
        .prompts
        .iter()
        .find(|prompt| prompt.id == prompt_id)
        .ok_or(PromptMutationError::PromptNotFound)?;
    if prompt.status != PromptStatus::Pending {
        return Err(PromptMutationError::PromptNotPending);
    }
    if prompt.delivery == PromptDelivery::Steer {
        return Ok(Promotable::Steering(prompt));
    }
    if holding_turn(snapshot).is_some() {
        return Err(PromptMutationError::CompactionInProgress);
    }
    if steering == SteerSupport::Unsupported && steerable_turn(snapshot).is_some() {
        return Err(PromptMutationError::SteerUnsupported);
    }
    Ok(Promotable::Queued(prompt))
}

fn withheld_preparation_prompt(snapshot: &SessionSnapshot) -> Option<&Prompt> {
    if !snapshot.turns.is_empty() {
        return None;
    }
    snapshot.prompts.iter().find(|prompt| {
        prompt.status == PromptStatus::Pending && prompt.delivery == PromptDelivery::Steer
    })
}

impl SessionRecord {
    fn next_pending_steer(&self, turn_id: TurnId) -> anyhow::Result<Option<Prompt>> {
        if active_turn_id(&self.snapshot)? != Some(turn_id) {
            return Ok(None);
        }
        Ok(self
            .snapshot
            .prompts
            .iter()
            .filter(|prompt| {
                prompt.status == PromptStatus::Pending
                    && prompt.delivery == PromptDelivery::Steer
                    && self
                        .live()
                        .and_then(|live| live.steer_targets.get(&prompt.id))
                        == Some(&turn_id)
                    && prompt.refused_in != Some(turn_id)
            })
            .min_by_key(|prompt| self.steer_order(prompt))
            .cloned())
    }

    fn pending_steer(
        &self,
        turn_id: TurnId,
        prompt_id: PromptId,
    ) -> anyhow::Result<Option<Prompt>> {
        if active_turn_id(&self.snapshot)? != Some(turn_id) {
            return Ok(None);
        }
        let prompt = self
            .snapshot
            .prompts
            .iter()
            .find(|prompt| prompt.id == prompt_id)
            .ok_or_else(|| anyhow!("Steering referenced an unknown Prompt"))?;
        if prompt.status != PromptStatus::Pending {
            return Ok(None);
        }
        if prompt.delivery != PromptDelivery::Steer {
            return Err(anyhow!("Steering referenced a queued Prompt"));
        }
        if self
            .live()
            .and_then(|live| live.steer_targets.get(&prompt_id))
            != Some(&turn_id)
        {
            return Err(anyhow!(
                "Steering referenced a Prompt admitted outside the active Turn"
            ));
        }
        Ok(Some(prompt.clone()))
    }
}

fn append_steer_delivery_changes(
    changes: &mut Vec<SessionChange>,
    prompt: &Prompt,
    turn_id: TurnId,
) {
    changes.extend([
        SessionChange::PromptStatusChanged {
            prompt_id: prompt.id,
            status: PromptStatus::Delivered,
        },
        SessionChange::MessageAdded {
            message: delivered_message(prompt, turn_id),
        },
    ]);
}

/// The user Message `prompt` stands as once it is delivered into `turn_id`:
/// its text with the Skills and Attachments it binds, and who sent it on the
/// user's behalf where the user did not.
fn delivered_message(prompt: &Prompt, turn_id: TurnId) -> Message {
    Message {
        id: MessageId::new(),
        turn_id,
        role: MessageRole::User,
        status: MessageStatus::Completed,
        content: prompt.text.clone(),
        model: None,
        references: prompt.references.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
        pictures: Vec::new(),
        truncated: false,
        author: prompt.author.clone(),
    }
}

/// That the Turn `turn_id` took the delivered Prompt `prompt_id`: the Turn
/// begun for it, or the working Turn its Agent took it into as a steer.
fn taken(prompt_id: PromptId, turn_id: TurnId) -> SessionChange {
    SessionChange::PromptTaken {
        prompt_id,
        taking: crate::protocol::PromptTaking {
            turn_id,
            taken_at: None,
        },
    }
}

pub(super) fn prepare_prompt_delivery(
    prompt: Prompt,
    agent: Option<AgentIdentity>,
    turn_status: TurnStatus,
) -> (DeliveredTurn, Vec<SessionChange>) {
    let turn_id = TurnId::new();
    let changes = vec![
        SessionChange::PromptStatusChanged {
            prompt_id: prompt.id,
            status: PromptStatus::Delivered,
        },
        SessionChange::TurnAdded {
            turn: Turn {
                id: turn_id,
                prompt_id: Some(prompt.id),
                compaction_requested: None,
                agent: agent.clone(),
                status: turn_status,
                // The commit that lands this delivery stamps both, and settles
                // the Turn in the same breath when it arrives already settled.
                started_at: None,
                settled_at: None,
                last_output_at: None,
                usage: None,
                cost: None,
                cost_basis: None,
                cost_details: None,
                model_shares: Vec::new(),
            },
        },
        SessionChange::MessageAdded {
            message: delivered_message(&prompt, turn_id),
        },
        taken(prompt.id, turn_id),
    ];
    (
        DeliveredTurn {
            prompt,
            turn_id,
            agent,
            carried_steers_bound: 0,
        },
        changes,
    )
}

fn snapshot_for_owner(state: &SessionStoreState, owner: &PromptOwner) -> SessionSnapshot {
    state
        .sessions
        .get(&owner.session_id)
        .expect("Prompt owner always references its Session")
        .snapshot
        .clone()
}

impl PromptOwner {
    fn matches_creation_payload(
        &self,
        request: &CreateSessionRequest,
        payload: PromptPayloadHash,
    ) -> bool {
        self.payload == payload
            && request
                .session_id
                .is_none_or(|chosen| chosen == self.session_id)
    }

    fn canonical_creation_directory(
        &self,
        request: &CreateSessionRequest,
        payload: PromptPayloadHash,
    ) -> Option<PathBuf> {
        let PromptOrigin::SessionCreation(creation) = &self.origin else {
            return None;
        };
        if !self.matches_creation_payload(request, payload) || !creation.matches_choices(request) {
            return None;
        }
        Some(creation.canonical_execution_directory.clone())
    }

    fn matches_canonical_creation(
        &self,
        request: &CreateSessionRequest,
        payload: PromptPayloadHash,
        workspace: &Path,
    ) -> bool {
        self.canonical_creation_directory(request, payload)
            .is_some_and(|canonical| canonical == workspace)
    }

    fn matches_admission(
        &self,
        session_id: SessionId,
        delivery: PromptDelivery,
        payload: PromptPayloadHash,
        author: Option<PromptAuthorHash>,
    ) -> bool {
        self.session_id == session_id
            && matches!(
                &self.origin,
                PromptOrigin::Admission {
                    delivery: held_delivery,
                    author: held_author,
                } if *held_delivery == delivery && *held_author == author
            )
            && self.payload == payload
    }
}

/// The Issue Links a Session begun from `requested` issues holds from its
/// first moment, each as `requested` was filled in from its tracker before
/// the Session was made, and recorded as linked by its creation, an issue asked
/// twice linked once.
fn created_links(
    requested: &[crate::protocol::IssueLinkRequest],
    linked_at: crate::protocol::SessionTimestamp,
) -> Vec<crate::protocol::SessionIssueLink> {
    let mut links: Vec<crate::protocol::SessionIssueLink> = Vec::new();
    for request in requested {
        let issue = request.issue.normalized();
        if !links.iter().any(|held| held.issue.same_issue(&issue)) {
            links.push(crate::protocol::SessionIssueLink {
                display_key: request
                    .display_key
                    .clone()
                    .unwrap_or_else(|| issue.key.clone()),
                title: request.title.clone().unwrap_or_default(),
                url: request.url.clone().unwrap_or_default(),
                issue,
                source: crate::protocol::IssueLinkSource::Created,
                linked_at,
            });
        }
    }
    links
}

#[cfg(test)]
mod promotion_tests {
    use crate::{
        protocol::{
            AdmitPromptRequest, CreateSessionRequest, ExecutionDirectory, InitialPrompt,
            PromptDelivery, PromptId,
        },
        protocol::{AgentId, AgentIdentity, AgentSelection, ModelId, ProviderId, SessionId},
        sessions::{
            DeliveredTurnStatus, PromptAdmissionDisposition, PromptMutationError,
            ProviderTurnOutcome, SessionStore, SteerSupport, StoreOutcome, TrailingCommandOutput,
        },
        storage::{RestoredSessions, StorageRepository, StorageWriter},
    };

    fn agent() -> AgentIdentity {
        AgentIdentity {
            agent: AgentId::new("controlled-agent"),
            selection: AgentSelection {
                provider: ProviderId::new("controlled"),
                model: ModelId::new("test"),
                options: Vec::new(),
            },
        }
    }

    /// A store holding a Session begun asking `first`, whose Prompt is owed
    /// a Turn and has none yet.
    async fn begun(
        workspace: &std::path::Path,
        first: &str,
    ) -> (StorageWriter, SessionStore, SessionId, PromptId) {
        let repository = StorageRepository::open(workspace).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        );
        let StoreOutcome::Created(created) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.to_owned(),
                },
                prompt: asking(first),
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("the Session is begun");
        };
        let first = created.prompts[0].id;
        (writer, store, created.session.id, first)
    }

    fn queue(store: &SessionStore, session_id: SessionId, text: &str) -> PromptId {
        let StoreOutcome::Created(queued) = store
            .admit(
                session_id,
                AdmitPromptRequest {
                    prompt: asking(text),
                    delivery: PromptDelivery::Queue,
                },
                Vec::new(),
                None,
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted");
        };
        queued.prompt.id
    }

    /// Delivers `prompt` to begin a Turn and completes that Turn.
    fn worked(store: &SessionStore, session_id: SessionId, prompt: PromptId) {
        let turn = store
            .deliver_prompt(session_id, prompt, None, DeliveredTurnStatus::Active)
            .unwrap()
            .expect("the Prompt begins a Turn")
            .turn_id;
        store
            .finish_provider_turn(
                session_id,
                turn,
                ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
    }

    fn stamp(store: &SessionStore, session_id: SessionId, prompt: PromptId) -> Option<u64> {
        store.state.lock().unwrap().sessions[&session_id]
            .live()
            .and_then(|live| live.turn_start_admissions.get(&prompt))
            .map(|stamp| stamp.0)
    }

    fn bound(store: &SessionStore, session_id: SessionId, prompt: PromptId) -> bool {
        store.state.lock().unwrap().sessions[&session_id]
            .live()
            .is_some_and(|live| live.steer_targets.contains_key(&prompt))
    }

    /// A Prompt owed a Turn of its own, promoted under a Continuation, which
    /// takes no steer, is bound to nothing and keeps the moment it was first
    /// owed a Turn, and its start is asked for: it begins a Turn of its own.
    #[tokio::test]
    async fn a_prompt_owed_a_turn_promoted_under_a_continuation_begins_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store, session_id, first) = begun(&workspace, "A begins").await;
        let owed = queue(&store, session_id, "B queued with no Turn");
        let first_stamp = stamp(&store, session_id, owed).expect("B is owed a Turn");
        worked(&store, session_id, first);
        store.begin_continuation(session_id, agent()).unwrap();

        let promotion = store
            .promote(session_id, owed, SteerSupport::Supported)
            .unwrap();
        assert_eq!(
            promotion.disposition,
            PromptAdmissionDisposition::StartImmediately
        );
        assert!(
            !bound(&store, session_id, owed),
            "a Continuation takes no steer"
        );
        assert_eq!(stamp(&store, session_id, owed), Some(first_stamp));
        writer.shutdown().await.unwrap();
    }

    /// Under the Turn a requested Compaction began, a promotion is refused
    /// whatever the Prompt is owed, and changes nothing. A queued Prompt owed
    /// a Turn cannot stand there — a Compaction is refused a Session at work,
    /// which an owed Prompt keeps it, and one queued while it runs is owed
    /// none — so the stamp is set by hand to show the refusal comes first.
    #[tokio::test]
    async fn a_promotion_under_a_requested_compaction_is_refused_whatever_the_prompt_is_owed() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store, session_id, first) = begun(&workspace, "A begins").await;
        worked(&store, session_id, first);
        store.begin_requested_compaction(session_id, None).unwrap();
        let queued = queue(&store, session_id, "B queued behind the Compaction");
        assert_eq!(
            stamp(&store, session_id, queued),
            None,
            "queued while a Turn runs"
        );
        store
            .state
            .lock()
            .unwrap()
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .live_mut()
            .turn_start_admissions
            .insert(queued, crate::protocol::SessionTimestamp(1));

        assert_eq!(
            store
                .promote(session_id, queued, SteerSupport::Supported)
                .err(),
            Some(PromptMutationError::CompactionInProgress)
        );
        assert!(!bound(&store, session_id, queued));
        assert_eq!(stamp(&store, session_id, queued), Some(1));
        let snapshot = store.snapshot(session_id).unwrap();
        let read = snapshot.prompts.iter().find(|p| p.id == queued).unwrap();
        assert_eq!(read.delivery, PromptDelivery::Queue, "it stays queued");
        writer.shutdown().await.unwrap();
    }

    /// Under a working Turn whose Provider takes no steer (ADR 0087), a
    /// promotion is refused and changes nothing; with no Turn working it
    /// begins a Turn of its own, as it does for any Provider.
    #[tokio::test]
    async fn a_promotion_is_refused_under_a_working_turn_whose_provider_takes_no_steer() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store, session_id, first) = begun(&workspace, "A begins").await;
        let working = store
            .deliver_prompt(session_id, first, None, DeliveredTurnStatus::Active)
            .unwrap()
            .expect("the Prompt begins a Turn")
            .turn_id;
        let queued = queue(&store, session_id, "B queued behind A");

        assert_eq!(
            store
                .promotion_candidate(session_id, queued, SteerSupport::Unsupported)
                .err(),
            Some(PromptMutationError::SteerUnsupported)
        );
        assert_eq!(
            store
                .promote(session_id, queued, SteerSupport::Unsupported)
                .err(),
            Some(PromptMutationError::SteerUnsupported)
        );
        assert!(!bound(&store, session_id, queued));
        let snapshot = store.snapshot(session_id).unwrap();
        let read = snapshot.prompts.iter().find(|p| p.id == queued).unwrap();
        assert_eq!(read.delivery, PromptDelivery::Queue, "it stays queued");

        store
            .finish_provider_turn(
                session_id,
                working,
                ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
        let promotion = store
            .promote(session_id, queued, SteerSupport::Unsupported)
            .expect("with no Turn working, nothing is steered");
        assert_eq!(
            promotion.disposition,
            PromptAdmissionDisposition::StartImmediately
        );
        writer.shutdown().await.unwrap();
    }

    fn asking(text: &str) -> InitialPrompt {
        InitialPrompt {
            id: PromptId::new(),
            text: text.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        }
    }

    /// A Prompt queued while no Turn runs is owed a Turn of its own as it is
    /// admitted. Promoted, it keeps the moment it was first owed one, and its
    /// start is asked for again, by the Prompt: the actor may hold the start
    /// its admission sent by its delivery, which the promotion changes.
    #[tokio::test]
    async fn promoting_a_prompt_already_owed_a_turn_keeps_its_first_stamp_and_asks_for_its_start() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let repository = StorageRepository::open(&workspace).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        );
        let StoreOutcome::Created(created) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.clone(),
                },
                prompt: asking("A begins the Session"),
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("the Session is begun");
        };
        let session_id = created.session.id;
        let StoreOutcome::Created(queued) = store
            .admit(
                session_id,
                AdmitPromptRequest {
                    prompt: asking("B queued with no Turn"),
                    delivery: PromptDelivery::Queue,
                },
                Vec::new(),
                None,
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted");
        };
        assert_eq!(
            queued.disposition,
            PromptAdmissionDisposition::StartImmediately
        );
        let stamp = |store: &SessionStore| {
            store.state.lock().unwrap().sessions[&session_id]
                .live()
                .and_then(|live| live.turn_start_admissions.get(&queued.prompt.id))
                .copied()
        };
        let first = stamp(&store).expect("B is owed a Turn");

        let promotion = store
            .promote(session_id, queued.prompt.id, SteerSupport::Supported)
            .unwrap();
        assert_eq!(promotion.prompt.delivery, PromptDelivery::Steer);
        assert_eq!(
            promotion.disposition,
            PromptAdmissionDisposition::StartImmediately,
            "its start is asked for by the Prompt"
        );
        assert_eq!(stamp(&store), Some(first), "the first stamp stands");
        writer.shutdown().await.unwrap();
    }
}
