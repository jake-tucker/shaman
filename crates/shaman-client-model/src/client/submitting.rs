//! What a reader asks of a Session from its composer, as the model sequences
//! it over the drafts, the open Session and the views it holds.

use std::path::Path;

use shaman_protocol::{
    AdmitPromptRequest, ApprovalPosture, ApprovalPostureApplication, CreateSessionRequest,
    ExecutionDirectory, ExecutionDirectoryStatus, InitialPrompt, Origin, PreparationPrompt, Prompt,
    PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionApprovalPosture,
    SessionErrorCode, SessionId, SessionReference, SessionSnapshot, TurnStatus, Workspace,
};

use super::ClientModel;
use crate::{
    draft::{DraftKey, ReturnedTo},
    entrance::{Applied, ClientTransition, SubmissionOutcome},
    events::SessionEvent,
    landing::CHOOSE_WORKSPACE,
    remotes::machine_label,
    session::SessionEventTaken,
    submission::{
        ClaimState, CreationAttempt, CreationTaken, LandingPlace, PreparationAttempt,
        PreparationFailure, Prepared, ProvisionalSession, QueuedPrompt, SubmissionTarget,
        initial_prompt,
    },
    transcript::PendingPrompt,
};

/// Whether `code` reports that a Remote could not be reached or stopped answering mid-request.
pub(crate) fn is_remote_unreachable_code(code: Option<SessionErrorCode>) -> bool {
    matches!(
        code,
        Some(
            SessionErrorCode::PairingConnectionFailed
                | SessionErrorCode::PairingOutcomeUnknown
                | SessionErrorCode::RelayCapReached
                | SessionErrorCode::RelayLoginNeeded
                | SessionErrorCode::RelayDifferentAccounts
                | SessionErrorCode::ServerUnreachable
        )
    )
}

impl ClientModel {
    /// What the composer line says, where it says anything.
    pub fn composer_line(&self) -> Option<&str> {
        self.submissions.composer_line().or_else(|| {
            self.drafts
                .get(&self.draft_in_view())
                .and_then(|draft| draft.recovery_label())
        })
    }

    /// Says `text` in the composer line, in place of whatever it said.
    pub fn say(&mut self, text: impl Into<String>) {
        self.submissions.say(text);
    }

    /// Says `text` of the Landing: in its composer line where it is in view,
    /// and otherwise as the reader next comes to it, never beneath the
    /// composer of the Session they are in.
    pub fn say_at_landing(&mut self, text: impl Into<String>) {
        if self.open.route().is_none() {
            self.say(text);
        } else {
            self.landing.unsaid = Some(text.into());
        }
    }

    /// Says `text` in the composer line where there is something to say, and
    /// nothing otherwise.
    pub fn set_composer_line(&mut self, text: Option<String>) {
        self.submissions.set_line(text);
    }

    /// Stops saying anything in the composer line.
    pub fn clear_composer_line(&mut self) {
        self.submissions.clear_line();
    }

    /// The Provisional Session the main view draws, where a claim stands.
    pub fn provisional(&self) -> Option<&ProvisionalSession> {
        self.submissions.provisional()
    }

    /// The origin-qualified reference a standing claim is keyed by. It names
    /// nothing on any Server: the identity is this client's own.
    pub fn provisional_reference(&self) -> Option<SessionReference> {
        Some(self.on_landing_origin(self.provisional()?.session_id()))
    }

    /// Whether a Prompt is on its way and not yet answered.
    #[cfg(test)]
    pub(crate) fn submission_pending(&self) -> bool {
        self.submissions.has_pending()
    }

    /// The draft the composer the main view shows is kept under.
    pub fn draft_in_view(&self) -> DraftKey {
        self.open
            .route()
            .cloned()
            .map_or(DraftKey::Landing, DraftKey::Session)
    }

    /// Whether the Worktree the Landing intends has already been made for the
    /// Session being created, the Landing standing in `execution_directory`.
    /// The reader is standing in it, so the intent has nothing left to say
    /// about what a submit would do.
    pub fn intent_already_prepared(&self, execution_directory: Option<&Path>) -> bool {
        self.provisional()
            .and_then(ProvisionalSession::prepared)
            .is_some_and(|prepared| {
                execution_directory == Some(prepared.destination.path.as_path())
            })
    }

    /// Submits the draft in view, to be delivered as `delivery` where it goes
    /// to a Session, from a Landing standing as `landing` says.
    ///
    /// A Client has resolved the draft's Skills against what it knows of its
    /// Catalog first, and carried out a command the draft spells itself.
    pub(crate) fn submit(
        &mut self,
        delivery: PromptDelivery,
        landing: &LandingPlace,
    ) -> (ClientTransition, SubmissionOutcome) {
        let nothing = (ClientTransition::Continue, SubmissionOutcome::Nothing);
        if self.intercept_invite(self.draft_in_view()) {
            return nothing;
        }
        // A Subagent's Session refuses Prompts, and its view offers no way to
        // write one; this guard keeps that true whatever surface asks.
        if self
            .open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.is_subagent())
        {
            return nothing;
        }
        // What is on its way holds back only what would follow it to the same
        // place, never what the reader sends elsewhere meanwhile.
        if self.submissions.on_its_way_from(&self.draft_in_view()) {
            return nothing;
        }
        let target_origin = self.draft_in_view().origin(&self.landing_origin).clone();
        if self.connection.is_unreachable(&target_origin) {
            // An act refused inside the 1-second grace reveals the standing
            // unreachable line at once; the draft stays intact and nothing is
            // sent.
            self.connection.present_recovery(&target_origin);
            return nothing;
        }
        // What stands in the composer's place, or over it, says why a Remote
        // takes nothing from this side, and the draft stays.
        if !self.access_on(&target_origin).operates() || self.open_above_ceiling().is_some() {
            return nothing;
        }
        // A claim refused for what this side may not do has given its Prompt
        // back to the draft, which claims it again once it may.
        let gives_back = self
            .provisional()
            .is_some_and(ProvisionalSession::is_forbidden)
            && !self.drafts.is_empty(&DraftKey::Landing);
        if gives_back
            || self
                .provisional()
                .is_some_and(ProvisionalSession::can_manual_retry)
        {
            return self.retry_provisional_session(landing);
        }
        if self
            .provisional()
            .is_some_and(|claim| claim.waiting_for_remote().is_some())
        {
            return nothing;
        }
        // A Prompt is delivered to a Session, and a Session still loading is
        // not one yet. The draft stands where the reader wrote it and the
        // delivery waits, rather than racing a snapshot that may not come.
        if self.open.is_loading() {
            return nothing;
        }
        // Nor is a Session begun from a Landing still waiting on its
        // Workspace: it would begin in the Workspace the reader has left, or
        // somewhere the Server has yet to say. The draft stands and waits for
        // the answer, which leaves sending it to the reader, and the Landing
        // says so as work waiting on an Unreachable Remote does. A Prompt to
        // an open Session waits on nothing of the Landing's.
        let key = self.draft_in_view();
        if key == DraftKey::Landing
            && let Some(name) = &landing.resolving
        {
            self.say(format!(
                "{name} is still resolving; this waits until its server answers"
            ));
            return nothing;
        }
        // A Session begun from an issue needs no words of the reader's own.
        let unwritten = self.drafts.text(&key).trim().is_empty();
        let from_issue = (unwritten && key == DraftKey::Landing)
            .then(|| self.landing.beginning_prompt())
            .flatten();
        if unwritten && from_issue.is_none() {
            self.say("Prompt must contain non-whitespace text");
            return nothing;
        }
        // A draft holding an image its Provider takes none of keeps it, and
        // waits for the reader to remove it or choose another Provider: the
        // standing warning says so, with nothing said over it.
        if self.held_images_warning().is_some() {
            self.clear_composer_line();
            return nothing;
        }
        // New-Worktree preparation has the Server rebind what the Landing's
        // draft binds. A Session's draft takes no preparation.
        if let Some(error) = self.drafts.get(&key).and_then(|draft| draft.skill_issue())
            && (matches!(key, DraftKey::Session(_))
                || landing.new_worktree.as_ref().is_none_or(|intent| {
                    landing.execution_directory.as_ref() == Some(&intent.source.path)
                }))
        {
            self.say(error.to_owned());
            return (
                ClientTransition::Continue,
                SubmissionOutcome::SkillRefused { asks_again: true },
            );
        }
        if !matches!(key, DraftKey::Session(_))
            && landing.new_worktree.is_none()
            && landing.execution_directory.is_none()
        {
            self.say_where_to_begin();
            return nothing;
        }
        // A Remote the Landing never stood on has yet to say where that is,
        // and would begin the Session wherever its own Server runs.
        if !matches!(key, DraftKey::Session(_))
            && landing.new_worktree.is_none()
            && landing.execution_directory.as_deref() == Some(Path::new("."))
            && !self.landing.remembers(&self.landing_origin)
        {
            self.say(format!(
                "{} hasn't said where this would begin; choose a workspace to begin in",
                machine_label(&self.landing_origin)
            ));
            return nothing;
        }
        if !matches!(key, DraftKey::Session(_))
            && let ExecutionDirectoryStatus::Unavailable { reason } = &landing.execution_status
        {
            self.say(format!("Execution directory unavailable: {reason}"));
            return nothing;
        }
        let mut prompt = self.drafts.begin_submission(key.clone());
        if let Some(from_issue) = from_issue {
            prompt.text = from_issue;
        }
        self.clear_composer_line();
        if let DraftKey::Session(session) = &key {
            // A Provider taking no steer has its working Turn's Prompts wait
            // in the queue, however the reader sent them.
            let delivery = if delivery == PromptDelivery::Steer
                && self.active_turn_id().is_some()
                && !self.open_session_steers()
            {
                PromptDelivery::Queue
            } else {
                delivery
            };
            self.submissions.send(
                key.clone(),
                SubmissionTarget::AdmitPrompt(session.clone(), delivery),
                prompt.clone(),
            );
            return (
                ClientTransition::AdmitPrompt {
                    session: session.clone(),
                    request: AdmitPromptRequest { prompt, delivery },
                },
                SubmissionOutcome::Admitted,
            );
        }
        self.submissions
            .send(key, SubmissionTarget::CreateSession, prompt.clone());
        (
            self.begin_provisional_session(prompt, landing),
            SubmissionOutcome::Claimed { retried: false },
        )
    }

    /// Carries the reader into their own claim on the Session they have just
    /// asked for, before the Server has answered anything about it.
    ///
    /// The claim stands in the route's place rather than beside it, so nothing
    /// that reads the route — the Sidebar's highlight, the composer the keys
    /// write into, what a Prompt would be delivered to — takes the Provisional
    /// Session for a Session that exists. The draft stays under the Landing's
    /// own composer, which is where the migration onto the created Session's
    /// key reads it from.
    fn begin_provisional_session(
        &mut self,
        prompt: InitialPrompt,
        landing: &LandingPlace,
    ) -> ClientTransition {
        self.keys.close();
        self.clear_composer_line();
        let chosen_posture = self.landing_approval_posture();
        self.landing.sent_with(prompt.id, None);
        self.submissions.claim(
            prompt.clone(),
            landing.new_worktree.is_some(),
            chosen_posture,
            self.landing.issues().to_vec(),
            self.landing.pull_requests(),
        );
        self.renew_transcript();
        self.creation(prompt, landing)
    }

    /// Asks for the refused Session again.
    ///
    /// An empty composer means the very Prompt that was refused — the one place
    /// an empty submit is not an error — and anything typed replaces it: a new
    /// Prompt, drawn in the old one's place. Either way the request context the
    /// reader submitted under is reused, so a retry cannot quietly land
    /// somewhere else, and the refusal gives way to the Working Indicator.
    fn retry_provisional_session(
        &mut self,
        landing: &LandingPlace,
    ) -> (ClientTransition, SubmissionOutcome) {
        let key = DraftKey::Landing;
        let typed = !self.drafts.text(&key).trim().is_empty();
        if typed && let Some(error) = self.drafts.get(&key).and_then(|draft| draft.skill_issue()) {
            self.say(error.to_owned());
            return (
                ClientTransition::Continue,
                SubmissionOutcome::SkillRefused { asks_again: false },
            );
        }
        let prompt = if typed {
            self.drafts.begin_submission(key.clone())
        } else {
            self.provisional()
                .expect("a retry answers the claim that was refused")
                .prompt()
                .clone()
        };
        let refused = self.provisional().map(|claim| claim.prompt().id);
        self.landing.sent_with(prompt.id, refused);
        self.submissions.reclaim(prompt.clone());
        self.renew_transcript();
        self.clear_composer_line();
        self.submissions
            .send(key, SubmissionTarget::CreateSession, prompt.clone());
        (
            self.creation(prompt, landing),
            SubmissionOutcome::Claimed { retried: true },
        )
    }

    /// Asks again for the Session the refused claim stands for, with its own
    /// Prompt, under the context the reader is in, the draft left as it is:
    /// a retry pressed on the refusal itself, which the reader's typing
    /// meanwhile does not change.
    pub(crate) fn retry_claim(
        &mut self,
        landing: &LandingPlace,
    ) -> (ClientTransition, SubmissionOutcome) {
        let nothing = (ClientTransition::Continue, SubmissionOutcome::Nothing);
        if self.submissions.on_its_way_from(&DraftKey::Landing) {
            return nothing;
        }
        let origin = self.landing_origin.clone();
        if self.connection.is_unreachable(&origin) {
            self.connection.present_recovery(&origin);
            return nothing;
        }
        if !self.access_on(&origin).operates() {
            return nothing;
        }
        let Some(prompt) = self
            .provisional()
            .filter(|claim| claim.can_manual_retry())
            .map(|claim| claim.prompt().clone())
        else {
            return nothing;
        };
        self.submissions.reclaim(prompt.clone());
        self.renew_transcript();
        self.clear_composer_line();
        self.submissions.send(
            DraftKey::Landing,
            SubmissionTarget::CreateSession,
            prompt.clone(),
        );
        (
            self.creation(prompt, landing),
            SubmissionOutcome::Claimed { retried: true },
        )
    }

    /// Says what is to be chosen before a Session can begin, the Landing having
    /// no directory for it to work in.
    fn say_where_to_begin(&mut self) {
        self.say(if self.landing_stands_nowhere() {
            CHOOSE_WORKSPACE
        } else {
            "Choose a working copy before starting a session"
        });
    }

    /// Asks for the Session this Prompt is written for: the Worktree already
    /// prepared for it, a new one where that intent stands, or the Execution
    /// Directory the reader is working in.
    ///
    /// Both the first submission and every retry come through here, so a retry
    /// is asked under the context the reader is in rather than one they have
    /// left, and a Worktree already made for this Prompt is never made twice.
    fn creation(&mut self, prompt: InitialPrompt, landing: &LandingPlace) -> ClientTransition {
        // The Worktree this claim's Prompt was prepared for is where it is
        // asked for again, wherever the reader has moved since: a retry is the
        // same request, and a claim that prepared a Worktree never prepares a
        // second one to strand the first.
        let prepared = self
            .provisional()
            .and_then(ProvisionalSession::prepared)
            .filter(|prepared| prepared.ready)
            .cloned();
        if let Some(prepared) = prepared {
            let (attempt, request) = self.ask_creation(CreateSessionRequest {
                linked_issues: self.claimed_issues(),
                linked_pull_requests: self.claimed_pull_requests(),
                session_id: self.claimed_session_id(),
                preparation_id: Some(prepared.id),
                agent_selection: self.landing_agent_selection().cloned(),
                execution_directory: prepared.destination,
                prompt,
                approval_posture: self.creation_approval_posture(),
            });
            return ClientTransition::CreateSession { attempt, request };
        }
        if let Some(intent) = &landing.new_worktree {
            // The intent is asked as it stands with the Prompt written into
            // it, which a Client keeps as its intent from then on.
            let mut request = intent.clone();
            // The owning Server names the Worktree from the Prompt as bound,
            // leaving out its Skill markers and Attachment labels itself.
            request.prompt = PreparationPrompt {
                linked_issues: self.claimed_issues(),
                linked_pull_requests: self.claimed_pull_requests(),
                text: prompt.text.clone(),
                skill_invocations: prompt.skill_invocations.clone(),
                attachments: prompt.attachments.clone(),
            };
            if let Some(selection) = self.landing_agent_selection() {
                request.provider = selection.provider.clone();
            }
            // The Session begun in the Worktree is the claim's, by its identity.
            request.intended_session = self.claimed_session_id();
            let attempt = PreparationAttempt::fresh();
            self.submissions.await_preparation(
                attempt,
                request.clone(),
                self.landing_origin.clone(),
            );
            return ClientTransition::PrepareCheckout {
                attempt,
                prompt_id: prompt.id,
                request,
            };
        }
        let Some(path) = landing.execution_directory.clone() else {
            self.say_where_to_begin();
            return ClientTransition::Continue;
        };
        let (attempt, request) = self.ask_creation(CreateSessionRequest {
            linked_issues: self.claimed_issues(),
            linked_pull_requests: self.claimed_pull_requests(),
            session_id: self.claimed_session_id(),
            preparation_id: None,
            agent_selection: self.landing_agent_selection().cloned(),
            execution_directory: ExecutionDirectory { path },
            prompt,
            approval_posture: self.creation_approval_posture(),
        });
        ClientTransition::CreateSession { attempt, request }
    }

    /// The Approval Posture override to carry on `CreateSessionRequest`: the
    /// standing claim's chosen posture (so retries resend the exact same
    /// posture), or the Landing's current override.
    fn creation_approval_posture(&self) -> Option<ApprovalPosture> {
        self.provisional()
            .and_then(ProvisionalSession::approval_posture)
            .or_else(|| self.landing_approval_posture())
    }

    /// The issues the claim begins its Session from, as they were attached
    /// when it was made, so every retry links the same.
    fn claimed_issues(&self) -> Vec<shaman_protocol::IssueLinkRequest> {
        self.provisional()
            .map(|claim| claim.linked_issues().to_vec())
            .unwrap_or_default()
    }

    /// The pull requests the claim begins its Session from, as
    /// [`Self::claimed_issues`] has its issues.
    fn claimed_pull_requests(&self) -> Vec<shaman_protocol::SessionPullRequestLink> {
        self.provisional()
            .map(|claim| claim.linked_pull_requests().to_vec())
            .unwrap_or_default()
    }

    /// Asks for the Session `request` asks for, of the Landing's
    /// Origin, remembering it to ask again where the run asking it
    /// ends before it is answered.
    fn ask_creation(
        &mut self,
        request: CreateSessionRequest,
    ) -> (CreationAttempt, CreateSessionRequest) {
        let origin = self.landing_origin.clone();
        self.submissions.ask_creation(request, &origin)
    }

    /// The identity the Session a claim asks for is to have: the claim's own,
    /// chosen before asking, so a creation whose answer a lost Server never
    /// sent can be read after, and asked again, without beginning a second
    /// Session.
    fn claimed_session_id(&self) -> Option<SessionId> {
        self.provisional().map(ProvisionalSession::session_id)
    }

    /// The creation attempt currently in flight, where one is.
    pub fn current_creation_attempt(&self) -> Option<CreationAttempt> {
        self.submissions.current_creation_attempt()
    }

    /// Whether the preparation `attempt` for `prompt_id` is the one the Prompt
    /// on its way awaits, which a Client asks before it moves its Landing into
    /// the Worktree prepared.
    pub fn awaits_preparation(&self, attempt: PreparationAttempt, prompt_id: PromptId) -> bool {
        self.submissions.awaits_preparation(attempt, prompt_id)
    }

    /// Takes the Worktree prepared for the Prompt on its way, which the
    /// Prompt awaits. Where the preparation reports an error the claim is
    /// refused, keeping the retained Worktree for the next attempt to resume;
    /// otherwise the Session is asked for in it, from the Landing's Agent
    /// Selection.
    pub(crate) fn take_preparation(
        &mut self,
        prompt_id: PromptId,
        prepared: Prepared,
        error: Option<String>,
    ) -> (ClientTransition, Option<ProvisionalSession>) {
        let destination = prepared.destination.clone();
        let id = prepared.id;
        self.submissions.take_preparation(prepared);
        if let Some(error) = error {
            return (
                ClientTransition::Continue,
                self.refuse_creation(prompt_id, error, false),
            );
        }
        let prompt = self
            .submissions
            .beginning_prompt()
            .expect("a preparation awaited has its pending submission")
            .clone();
        self.submissions.begin_creating();
        let (attempt, request) = self.ask_creation(CreateSessionRequest {
            linked_issues: self.claimed_issues(),
            linked_pull_requests: self.claimed_pull_requests(),
            session_id: self.claimed_session_id(),
            preparation_id: Some(id),
            agent_selection: self.landing_agent_selection().cloned(),
            execution_directory: destination,
            prompt,
            approval_posture: self.creation_approval_posture(),
        });
        (ClientTransition::CreateSession { attempt, request }, None)
    }

    /// Takes the failure of the preparation `attempt` for `prompt_id`, as
    /// `failure` says why. One cut off with the Client's own Server, which
    /// every request goes through, is held to be asked again once that
    /// Server answers, whichever Server it was asked of: that one takes the
    /// preparation up where it was left, and nothing is given back
    /// meanwhile. It was cut off where no Server was reached to answer it,
    /// whether or not this Client has heard yet that its Server went, as its
    /// failure may come first; or where it failed in any way while that
    /// Server was away.
    pub(crate) fn take_preparation_failure(
        &mut self,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        failure: PreparationFailure,
    ) -> Applied {
        if self.submissions.claim_waiting_for_remote(prompt_id) {
            return Applied {
                answered: true,
                ..Applied::default()
            };
        }
        if !self.submissions.awaits_preparation(attempt, prompt_id) {
            return Applied::default();
        }
        if (failure.server_not_reached || self.own_server_away())
            && self.submissions.interrupt_preparation(Some(attempt))
        {
            return Applied {
                answered: true,
                ..Applied::default()
            };
        }
        let origin = self.landing_origin.clone();
        if origin.remote_name().is_some()
            && self.connection.is_unreachable(&origin)
            && self
                .submissions
                .catch_remote_beginning(&origin, Some(prompt_id))
        {
            self.renew_transcript();
            return Applied {
                answered: true,
                ..Applied::default()
            };
        }
        Applied {
            answered: true,
            released: if failure.forbidden {
                self.forbid_creation(prompt_id, failure.error)
            } else {
                self.refuse_creation(prompt_id, failure.error, false)
            },
            ..Applied::default()
        }
    }

    /// Takes the Server's refusal of the Session `attempt` for `prompt_id` asked for.
    pub(crate) fn take_creation_failure(
        &mut self,
        attempt: CreationAttempt,
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    ) -> Applied {
        if self.submissions.claim_waiting_for_remote(prompt_id) {
            return Applied {
                answered: true,
                ..Applied::default()
            };
        }
        if !self.submissions.awaits_creation(attempt, prompt_id) {
            return Applied::default();
        }
        let origin = self.landing_origin.clone();
        if origin.remote_name().is_some()
            && (is_remote_unreachable_code(code) || self.connection.is_unreachable(&origin))
            && self
                .submissions
                .catch_remote_beginning(&origin, Some(prompt_id))
        {
            self.renew_transcript();
            return Applied {
                answered: true,
                ..Applied::default()
            };
        }
        Applied {
            answered: true,
            released: if code.is_some_and(SessionErrorCode::is_peer_refusal) {
                self.forbid_creation(prompt_id, error)
            } else {
                self.refuse_creation(
                    prompt_id,
                    error,
                    code == Some(SessionErrorCode::InvalidSkillInvocation),
                )
            },
            ..Applied::default()
        }
    }

    /// Takes the Server's word that `session` admitted `prompt_id`.
    pub(crate) fn take_admission(&mut self, session: &SessionReference, prompt_id: PromptId) {
        if !self.submissions.awaits_admission(session, prompt_id) {
            return;
        }
        // The reader has walked away from the Session, but the steer is still
        // this client's: it is followed there for when they come back.
        if let Some(pending) = self
            .submissions
            .take_admitted_elsewhere(prompt_id, self.open.reference())
        {
            self.drafts.admission_reconciled(
                pending.source.clone(),
                pending.source,
                &pending.prompt,
            );
            return;
        }
        self.reconcile_pending_submission();
    }

    /// Takes the Server's refusal of `prompt_id` asked of `session`.
    pub(crate) fn take_admission_failure(
        &mut self,
        session: &SessionReference,
        prompt_id: PromptId,
        error: String,
    ) -> Applied {
        if !self.submissions.awaits_admission(session, prompt_id) {
            return Applied::default();
        }
        Applied {
            answered: true,
            released: self.fail_pending_submission(prompt_id, error),
            ..Applied::default()
        }
    }

    /// Gives back the Prompt on its way, `prompt_id`, with `error` for why:
    /// its draft is restored to be sent again under its identity, and the
    /// refusal kept for a Session that may yet report it. Answers the claim it
    /// let go of.
    pub(crate) fn fail_pending_submission(
        &mut self,
        prompt_id: PromptId,
        error: String,
    ) -> Option<ProvisionalSession> {
        if !self.submissions.is_on_its_way(prompt_id) {
            return None;
        }
        // A Provisional Session stands for a Server's answer about a Session.
        // Anything else that stops a submission on its way — a Worktree that
        // could not be prepared, Skills to reselect in a destination — is about
        // the draft, so the reader goes back to the Landing holding it rather
        // than standing in a view whose composer means retry.
        let abandoned = if self
            .provisional()
            .is_some_and(|claim| claim.prompt().id == prompt_id)
        {
            self.abandon_provisional_session()
        } else {
            None
        };
        let in_view = self.draft_in_view();
        let failed = self
            .submissions
            .fail(prompt_id, error, &in_view)
            .expect("the Prompt on its way was just observed");
        self.drafts.admission_failed(failed.source, &failed.prompt);
        abandoned
    }

    /// Takes the Server's refusal of a Session this client asked for.
    ///
    /// A claim still standing for it keeps the view: the user Message stays, the
    /// Working Indicator gives way to the refusal. Ordinary failures leave an
    /// empty composer whose Enter retries the Prompt; a destination Skill
    /// mismatch restores that Prompt for editing unless the reader has already
    /// typed a newer replacement. A reader who has left is answered at the
    /// Landing instead, with the draft the refusal hands back. Answers the
    /// claim it let go of.
    pub(crate) fn refuse_creation(
        &mut self,
        prompt_id: PromptId,
        error: String,
        restore_for_editing: bool,
    ) -> Option<ProvisionalSession> {
        if !self.submissions.refuses_claim(prompt_id) {
            return self.fail_pending_submission(prompt_id, error);
        }
        let prompt = self.submissions.refuse_claim(error);
        if restore_for_editing && self.drafts.is_empty(&DraftKey::Landing) {
            self.drafts.admission_failed(DraftKey::Landing, &prompt);
        }
        self.renew_transcript();
        None
    }

    /// Takes a Remote's refusal, for what this side may not do there, of a
    /// Session this Client asked for: the claim keeps the view and says why,
    /// offering no retry, and its Prompt is the draft's again.
    fn forbid_creation(
        &mut self,
        prompt_id: PromptId,
        error: String,
    ) -> Option<ProvisionalSession> {
        let claimed = self.submissions.refuses_claim(prompt_id);
        let released = self.refuse_creation(prompt_id, error, true);
        if claimed {
            self.submissions.forbid_claim();
        }
        released
    }

    /// Gives up a Provisional Session, which a newer route does without pulling
    /// the client back: the creation goes on, and its answer no longer decides
    /// where the reader is. A refused Prompt is the reader's again: its text
    /// goes back to the Landing as a draft, to be resubmitted as the very
    /// Prompt it was.
    pub(crate) fn abandon_provisional_session(&mut self) -> Option<ProvisionalSession> {
        let abandoned = self.release_claim()?;
        if abandoned.refused() || matches!(abandoned.state(), ClaimState::WaitingForRemote { .. }) {
            self.drafts
                .admission_failed(DraftKey::Landing, abandoned.prompt());
        }
        Some(abandoned)
    }

    /// Lets go of a claim and the view it kept, however it ended: given up by
    /// the reader, or answered by the Session it was a claim on. Nothing keyed
    /// by its local identity outlives it.
    pub(crate) fn release_claim(&mut self) -> Option<ProvisionalSession> {
        let reference = self.provisional_reference();
        let released = self.submissions.release_claim()?;
        if let Some(reference) = reference {
            self.drop_view(&reference);
        }
        self.renew_transcript();
        Some(released)
    }

    /// Gives up the claim while it still prepares its Worktree, as the
    /// reader's confirmed interrupt does: no Prompt is admitted, and its text
    /// returns to the Landing's draft. Any checkout under way may finish, and
    /// its late answer no longer has a submission to answer. Answers the claim
    /// let go of, where one was preparing.
    pub(crate) fn withdraw_preparing_claim(&mut self) -> Option<ProvisionalSession> {
        let reference = self.provisional_reference();
        let claim = self.submissions.withdraw_preparing_claim()?;
        if let Some(reference) = reference {
            self.drop_view(&reference);
        }
        self.renew_transcript();
        self.drafts.return_prompt(DraftKey::Landing, claim.prompt());
        Some(claim)
    }

    /// Whether `event`, arriving on the open Session's stream, lets go of the
    /// claim standing: any claim is answered by a snapshot arriving, whether
    /// or not it is the one the claim was for. A Client with work of its own
    /// on letting go of a claim does it before handing the event over, while
    /// the Landing is still the one in view.
    pub fn session_event_releases_claim(&self, event: &SessionEvent) -> bool {
        matches!(event, SessionEvent::Snapshot(_))
            && !self.open.events_blocked()
            && self.provisional().is_some()
    }

    /// Takes the Session the Server made, where it answers the claim the
    /// client drew for it or a creation the reader walked away from: the first
    /// step of taking a created Session, before it lands as the open one.
    ///
    /// A claim is answered by the Session carrying its Prompt and by no other:
    /// a creation that names a different one is not this claim's answer, so
    /// the claim stands and the interrupt it holds waits for the Session it
    /// was meant for.
    pub fn take_created_session(&mut self, snapshot: &SessionSnapshot) -> CreationTaken {
        let answers_claim = self.provisional().is_some_and(|claim| {
            snapshot
                .prompts
                .iter()
                .any(|prompt| prompt.id == claim.prompt().id)
        });
        if self.provisional().is_some() && !answers_claim {
            return CreationTaken::AnswersAnotherClaim;
        }
        let released = self.release_claim();
        self.landing.spend_beginning(snapshot);
        // The Landing's one-Session posture override is spent only now that the
        // Server has answered with the Session.
        self.landing.clear_approval_posture(&self.landing_origin);
        // Without a claim, the only creation this client could have walked away
        // from is the submission still waiting on an answer. A Session arriving
        // for anything else — a client that never drew a claim for it — is
        // opened as it always was.
        if released.is_none()
            && let Some(pending) = self
                .submissions
                .take_creation_made(&self.on_landing_origin(snapshot.session.id), snapshot)
        {
            // The Session is theirs and reaches the Sidebar through the
            // catalog, but the submission that made it settles where its draft
            // stands rather than under a Session they are not in.
            self.drafts.admission_reconciled(
                pending.source.clone(),
                pending.source,
                &pending.prompt,
            );
            return CreationTaken::Detached;
        }
        self.unblock_session_events();
        CreationTaken::Open { released }
    }

    /// Sends the interrupt the claim a created Session answered held for it,
    /// where it held one: the last step of taking a created Session, once it
    /// has landed as the open one.
    pub fn send_held_interrupt(&mut self, claim: Option<&ProvisionalSession>) -> ClientTransition {
        if let Some(claim) = claim.filter(|claim| claim.interrupt_intent())
            && let Some(session) = self.open.reference().cloned()
        {
            self.await_withdrawal(&session, Some(claim.prompt().id));
            return ClientTransition::InterruptSession { session };
        }
        ClientTransition::Continue
    }

    /// Remembers the one undelivered Prompt an interrupt just asked to withdraw,
    /// so this client — the one that interrupted — is the one its text comes
    /// back to when the Session says it was cancelled.
    ///
    /// An interrupt withdraws the Prompt the Session is Working for, which is
    /// the one admitted to begin a Turn and named by no Turn yet: a queued
    /// Prompt is left where it is, and one a Turn has already taken is being
    /// delivered rather than waiting. Where more than one could answer that
    /// description, this client's own is the one it is owed, and the earliest
    /// admitted otherwise — never more than one, and never in place of a
    /// withdrawal already awaited.
    pub(crate) fn await_withdrawal(&mut self, session: &SessionReference, own: Option<PromptId>) {
        let Some(snapshot) = self.open.snapshot() else {
            return;
        };
        let mut candidates = snapshot
            .prompts
            .iter()
            .filter(|prompt| {
                prompt.status == PromptStatus::Pending && prompt.delivery == PromptDelivery::Steer
            })
            .filter(|prompt| {
                !snapshot
                    .turns
                    .iter()
                    .any(|turn| turn.prompt_id == Some(prompt.id))
            })
            .collect::<Vec<_>>();
        candidates.sort_unstable_by_key(|prompt| prompt.admission_order);
        let owned = |id: PromptId| own == Some(id) || self.submissions.wrote(session, id);
        let Some(awaited) = candidates
            .iter()
            .find(|prompt| owned(prompt.id))
            .or(candidates.first())
            .map(|prompt| initial_prompt(prompt))
        else {
            return;
        };
        self.submissions.await_withdrawal(session, awaited);
    }

    /// Settles what this Client asked of the open Session against what has
    /// just landed of it, as `taken` says: an Agent Selection it confirmed
    /// gives way to the Session's own where that may have changed, the Prompt
    /// on its way and those refused are found admitted, the Prompts it follows
    /// delivered or given back, the Prompts it asked withdrawn handed back,
    /// and the drafts kept of Prompts delivered let go of.
    pub(crate) fn reconcile_submissions(&mut self, taken: &SessionEventTaken) {
        if !taken.landed {
            return;
        }
        if taken.agent_selection_changed {
            self.selections.session_selection_landed();
        }
        self.reconcile_pending_submission();
        self.reconcile_failed_submissions();
        let fresh = taken.hydrated.is_some();
        self.reconcile_followed_prompts(fresh);
        self.reconcile_withdrawn_prompts(fresh);
        self.reconcile_edits(fresh);
        if fresh && let Some(session) = self.open.reference().cloned() {
            self.submissions.read_afresh(&session);
            self.judged_since_loss(&session);
        }
        self.forget_delivered_drafts();
    }

    fn reconcile_pending_submission(&mut self) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let mut reported = Vec::new();
        while let Some(pending) = self.submissions.take_reported(&session, snapshot) {
            reported.push(pending);
        }
        for pending in reported {
            self.drafts.admission_reconciled(
                pending.source,
                DraftKey::Session(session.clone()),
                &pending.prompt,
            );
            self.clear_composer_line();
        }
    }

    fn reconcile_failed_submissions(&mut self) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let destination = DraftKey::Session(session.clone());
        for failed in self.submissions.take_reported_refusals(&session, snapshot) {
            if self.drafts.late_admission_reconciled(
                failed.source,
                destination.clone(),
                &failed.prompt,
            ) {
                self.clear_composer_line();
            }
        }
    }

    /// Settles the Prompts this Client follows in the open Session against
    /// what just landed of it, read afresh where `fresh`.
    fn reconcile_followed_prompts(&mut self, fresh: bool) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let returned = self.submissions.settle_followed(&session, snapshot, fresh);
        if returned.is_empty() {
            return;
        }
        let mut steer_turn_end: Option<TurnEndReason> = None;
        let mut steers_to_draft = 0usize;
        let mut steers_to_history = 0usize;
        for entry in returned {
            let destination = self
                .drafts
                .return_withdrawn_prompt(DraftKey::Session(session.clone()), &entry.prompt);
            if let Some(PromptWithdrawal::TurnEndedFirst { turn_id }) = entry.withdrawal {
                let status = self
                    .open
                    .snapshot()
                    .and_then(|snapshot| snapshot.turns.iter().find(|turn| turn.id == turn_id))
                    .map(|turn| turn.status);
                steer_turn_end = Some(TurnEndReason::merge(
                    steer_turn_end,
                    TurnEndReason::from_turn_status(status),
                ));
                match destination {
                    ReturnedTo::Draft => steers_to_draft += 1,
                    ReturnedTo::History => steers_to_history += 1,
                }
            }
        }
        if let Some(reason) = steer_turn_end {
            self.say(returned_steers_composer_line(
                reason,
                steers_to_draft,
                steers_to_history,
            ));
        }
    }

    /// Settles the withdrawals this Client is owed from the open Session
    /// against what just landed of it, read afresh where `fresh`.
    fn reconcile_withdrawn_prompts(&mut self, fresh: bool) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        for prompt in self
            .submissions
            .settle_withdrawals(&session, snapshot, fresh)
        {
            self.drafts
                .return_withdrawn_prompt(DraftKey::Session(session.clone()), &prompt);
        }
    }

    /// Settles the edits this Client asked of the open Session against what
    /// just landed of it, moving each cancelled Prompt into the composer
    /// (pushing whatever was being typed into Prompt history) only once the
    /// Server confirms cancellation.
    fn reconcile_edits(&mut self, fresh: bool) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let restored = self.submissions.settle_edits(&session, snapshot, fresh);
        if restored.is_empty() {
            return;
        }
        for prompt in restored {
            self.drafts
                .edit_queued_prompt(DraftKey::Session(session.clone()), &prompt);
        }
        self.keys.close();
        self.submissions.mark_edited_prompt();
    }

    /// Whether the most recent landing restored an awaited edit into the
    /// composer, consumed once.
    pub(crate) fn take_edited_prompt(&mut self) -> bool {
        self.submissions.take_edited_prompt()
    }

    /// Lets the open Session's composer go of the folded draft it keeps for
    /// each Prompt the Session has delivered. Asked after the Prompts the
    /// Session gave back have been returned, which read those drafts.
    fn forget_delivered_drafts(&mut self) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let delivered = snapshot
            .prompts
            .iter()
            .filter(|prompt| prompt.status == PromptStatus::Delivered)
            .map(|prompt| prompt.id)
            .collect::<std::collections::HashSet<_>>();
        self.drafts
            .forget_delivered(&DraftKey::Session(session), |id| delivered.contains(id));
    }

    /// The Prompts this Session draws in the Transcript's position as the user
    /// Messages they will become: the steers waiting to be delivered, but for
    /// one its Provider refused, which waits in the queue for the working
    /// Turn to end (ADR 0087).
    ///
    /// A Prompt admitted to begin a Turn and not yet delivered is one of them
    /// for every client, read off the Session itself, so no reader waits on the
    /// Agent to see what was asked. The client that submitted one draws it from
    /// its own hand first, before the Server has confirmed anything; the two
    /// readings are the same Prompt, so the identity decides and never the
    /// source. A Prompt a Sidekick sent is read off the Session like any
    /// other, and carries its author, so it is drawn as the Sidekick's from
    /// the moment it is admitted.
    pub fn pending_prompts(&self, session_id: SessionId) -> Vec<PendingPrompt> {
        let session = self.named_in_view(session_id);
        let open = self
            .open
            .projection()
            .filter(|projection| projection.session_id() == session_id)
            .map(|projection| projection.snapshot());
        let refused = open.map(refused_steers).unwrap_or_default();
        let mut prompts = self
            .submissions
            .steers_to(&session)
            .into_iter()
            .filter(|prompt| !refused.iter().any(|steer| steer.id == prompt.id))
            .map(|prompt| PendingPrompt::users(prompt.clone()))
            .collect::<Vec<_>>();
        let admitted = open
            .into_iter()
            .flat_map(|snapshot| {
                snapshot.prompts.iter().filter(|prompt| {
                    prompt.status == PromptStatus::Pending
                        && prompt.delivery == PromptDelivery::Steer
                        && !snapshot
                            .turns
                            .iter()
                            .any(|turn| turn.prompt_id == Some(prompt.id))
                })
            })
            .filter(|prompt| !refused.iter().any(|steer| steer.id == prompt.id))
            .filter(|prompt| !prompts.iter().any(|drawn| drawn.prompt.id == prompt.id))
            .map(|prompt| PendingPrompt {
                prompt: initial_prompt(prompt),
                author: prompt.author.clone(),
            })
            .collect::<Vec<_>>();
        prompts.extend(admitted);
        prompts
    }

    /// The Prompts waiting in the open Session `session_id`'s queue: each
    /// steer its Provider refused, waiting for the working Turn to end,
    /// first, then those queued to begin Turns of their own, each in the
    /// order admitted, then the one this Client is queueing there and has
    /// not seen admitted.
    pub fn queued_prompts(&self, session_id: SessionId) -> Vec<QueuedPrompt<'_>> {
        let session_reference = self.named_in_view(session_id);
        let provider_steers = self.open_session_steers();
        let mut queued = self
            .open
            .projection()
            .filter(|session| session.session_id() == session_id)
            .map(|session| {
                let snapshot = session.snapshot();
                let mut prompts = snapshot
                    .prompts
                    .iter()
                    .filter(|prompt| {
                        prompt.status == PromptStatus::Pending
                            && prompt.delivery == PromptDelivery::Queue
                    })
                    .collect::<Vec<_>>();
                prompts.sort_unstable_by_key(|prompt| prompt.admission_order);
                let refused = refused_steers(snapshot);
                refused
                    .iter()
                    .copied()
                    .chain(prompts)
                    .map(|prompt| QueuedPrompt {
                        id: prompt.id,
                        text: &prompt.text,
                        author: prompt.author.as_ref(),
                        refused: refused.iter().any(|steer| steer.id == prompt.id),
                        admitted: true,
                        provider_steers,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(pending) = self
            .submissions
            .queueing_to(&session_reference)
            .filter(|pending| !queued.iter().any(|entry| entry.id == pending.id))
        {
            queued.push(QueuedPrompt {
                id: pending.id,
                text: &pending.text,
                author: None,
                refused: false,
                admitted: false,
                provider_steers,
            });
        }
        queued
    }

    /// Promotes the admitted queued Prompt `prompt_id` in the open Session to
    /// steer the working Turn, answering nothing where it is not in the queue,
    /// not yet admitted, or is a refused steer (which steers already).
    pub(crate) fn promote_queued_prompt(
        &mut self,
        prompt_id: PromptId,
    ) -> Option<(SessionReference, PromptId)> {
        let session = self.open.reference().cloned()?;
        let can_promote = self
            .queued_prompts(session.session_id)
            .iter()
            .any(|prompt| prompt.id == prompt_id && prompt.steerable());
        if !can_promote {
            self.say_no_steer();
            return None;
        }
        if let Some(above) = self.open_above_ceiling() {
            self.say(above.words);
            return None;
        }
        self.keys.close();
        self.clear_composer_line();
        Some((session, prompt_id))
    }

    /// Cancels the admitted queued Prompt or refused steer `prompt_id` in the
    /// open Session, answering nothing where it is not admitted in the queue.
    pub(crate) fn cancel_queued_prompt(
        &mut self,
        prompt_id: PromptId,
    ) -> Option<(SessionReference, PromptId)> {
        let session = self.open.reference().cloned()?;
        let can_cancel = self
            .queued_prompts(session.session_id)
            .iter()
            .any(|prompt| prompt.id == prompt_id && prompt.admitted);
        if !can_cancel {
            return None;
        }
        self.keys.close();
        self.clear_composer_line();
        Some((session, prompt_id))
    }

    /// Asks the open Session to cancel the admitted queued Prompt or refused
    /// steer `prompt_id` so that, once the Server confirms cancellation, its
    /// text and bindings replace the composer's draft (pushing whatever was
    /// being typed into Prompt history). Leaving the draft untouched until
    /// confirmation keeps a failed cancel or race with delivery from
    /// displacing the reader's draft or breaking return-on-stop tracking.
    pub(crate) fn edit_queued_prompt(
        &mut self,
        prompt_id: PromptId,
    ) -> Option<(SessionReference, PromptId)> {
        let session = self.open.reference().cloned()?;
        if self.submissions.awaits_edit(&session, prompt_id) {
            return None;
        }
        let snapshot = self.open.snapshot()?;
        let active = snapshot
            .turns
            .iter()
            .find(|turn| turn.status == TurnStatus::Active)
            .map(|turn| turn.id);
        let prompt = snapshot.prompts.iter().find(|prompt| {
            prompt.id == prompt_id
                && prompt.status == PromptStatus::Pending
                && (prompt.delivery == PromptDelivery::Queue || prompt.waits_refused(active))
        })?;
        let initial = initial_prompt(prompt);
        self.submissions.await_edit(&session, initial);
        self.keys.close();
        self.clear_composer_line();
        Some((session, prompt_id))
    }

    /// The Session the Provisional Session draws as, built from what this
    /// client knows and held nowhere: a claim it renders from rather than a
    /// Session anything may act on. It stands where the Landing stands, in
    /// `workspace` and `execution_directory`, and describes the Attachments
    /// its Prompt binds by what this client uploaded, as the Session will once
    /// it arrives.
    pub fn provisional_snapshot(
        &self,
        workspace: &Workspace,
        execution_directory: Option<&Path>,
    ) -> Option<SessionSnapshot> {
        let provisional = self.provisional()?;
        Some(SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: provisional.prompt().text.trim().to_owned(),
            title_pending: matches!(provisional.state(), ClaimState::Claimed { .. }),
            icon: None,
            session: shaman_protocol::Session {
                pending_move: None,
                context_fill: None,
                prompt_cache: None,
                id: provisional.session_id(),
                workspace: workspace.clone(),
                execution_directory: ExecutionDirectory {
                    path: execution_directory
                        .map_or_else(|| workspace.path.clone(), Path::to_path_buf),
                },
                checkout: None,
                agent_selection: self.landing_agent_selection().cloned(),
                agent_selection_availability: shaman_protocol::ModelAvailability::Available,
                approval_posture: provisional.approval_posture().map(|value| {
                    SessionApprovalPosture {
                        value,
                        pinned: true,
                        application: ApprovalPostureApplication::Applied,
                        clamped: false,
                    }
                }),
                status: shaman_protocol::SessionStatus::Active,
                working_since: None,
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: shaman_protocol::SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: Vec::new(),
            messages: Vec::new(),
            activities: Vec::new(),
            transcript: Vec::new(),
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: shaman_protocol::SessionRevision(0),
            watches: Vec::new(),
            attachments: self.drafts.uploaded(&provisional.prompt().attachments),
            waiting_on_subagents: None,
            current_model: None,
            queued_delegations: 0,
        })
    }

    /// The Prompts on their way to `origin`, each to a Session there or to
    /// begin one.
    pub(crate) fn submissions_pending_to(&self, origin: &Origin) -> Vec<PromptId> {
        self.submissions.pending_to(origin, &self.landing_origin)
    }

    /// The Prompt on its way to begin a Session, where one is.
    pub(crate) fn beginning_prompt_id(&self) -> Option<PromptId> {
        self.submissions.beginning_prompt().map(|prompt| prompt.id)
    }
}

/// How the Turn a withdrawn steer was written for settled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TurnEndReason {
    Failed,
    Stopped,
    FailedOrStopped,
}

impl TurnEndReason {
    fn from_turn_status(status: Option<TurnStatus>) -> Self {
        match status {
            Some(TurnStatus::Failed) => Self::Failed,
            Some(TurnStatus::Interrupted | TurnStatus::Completed) => Self::Stopped,
            Some(TurnStatus::Active | TurnStatus::Unknown) | None => Self::FailedOrStopped,
        }
    }

    fn merge(existing: Option<Self>, next: Self) -> Self {
        match existing {
            None => next,
            Some(prev) if prev == next => prev,
            Some(_) => Self::FailedOrStopped,
        }
    }

    const fn clause(self) -> &'static str {
        match self {
            Self::Failed => "the turn failed first",
            Self::Stopped => "the turn was stopped first",
            Self::FailedOrStopped => "the turn failed or was stopped first",
        }
    }
}

/// The one sentence the composer line says when one or more steers come back
/// because the Turn they were written to steer failed or was stopped first.
fn returned_steers_composer_line(
    reason: TurnEndReason,
    to_draft: usize,
    to_history: usize,
) -> String {
    let clause = reason.clause();
    let total = to_draft + to_history;
    match (total, to_draft, to_history) {
        (1, 1, 0) => format!("Your prompt was not sent because {clause}."),
        (1, 0, 1) => {
            format!("Your prompt was not sent because {clause}; it is in your prompt history.")
        }
        (_, 1, 1) => format!(
            "Your prompts were not sent because {clause}; the other is in your prompt history."
        ),
        (_, 1, _) => format!(
            "Your prompts were not sent because {clause}; the rest are in your prompt history."
        ),
        _ => {
            format!("Your prompts were not sent because {clause}; they are in your prompt history.")
        }
    }
}

/// The steers `snapshot`'s Provider refused that wait for its working Turn
/// to end, in the order they were written (ADR 0087).
fn refused_steers(snapshot: &SessionSnapshot) -> Vec<&Prompt> {
    let active = snapshot
        .turns
        .iter()
        .find(|turn| turn.status == TurnStatus::Active)
        .map(|turn| turn.id);
    let mut refused = snapshot
        .prompts
        .iter()
        .filter(|prompt| prompt.waits_refused(active))
        .collect::<Vec<_>>();
    refused.sort_unstable_by_key(|prompt| prompt.admission_order);
    refused
}
