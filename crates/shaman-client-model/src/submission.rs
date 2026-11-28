//! What a reader asks of a Session from its composer, as one Client holds it
//! until the Session says what became of it: the Prompt on its way, those
//! refused and waiting to be found admitted after all, the steers it sent and
//! follows to the end, the Prompts it asked a Session to withdraw and is owed
//! back, and the Provisional Session it draws from the Landing's first Prompt
//! until the Server answers with the Session it made. What a Session gives
//! back goes to the draft it was written in, by the rule a withdrawn Prompt
//! has: into the draft where it is empty, otherwise into that composer's
//! Prompt history.
//!
//! The composer line is held here too: the one place a Client says what the
//! composer cannot do as things stand, or what became of something asked of
//! it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use shaman_protocol::{
    AdmitPromptRequest, CreateSessionRequest, ExecutionDirectory, ExecutionDirectoryStatus,
    InitialPrompt, PreparationId, PreparationPrompt, PrepareCheckoutRequest, Prompt,
    PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionErrorCode, SessionId,
    SessionReference, SessionSnapshot, Workspace,
};

use crate::{
    client::ClientModel, draft::DraftKey, session::SessionProjection, transcript::PendingPrompt,
};

#[cfg(test)]
mod tests;

/// One spawned preparation of a Worktree, distinct from the stable Prompt and
/// Preparation identities so an interrupted task cannot answer a retry. A
/// Client carries it to the task and back as the 128 bits it is.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PreparationAttempt(u128);

impl PreparationAttempt {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    /// The attempt a Client carried as these 128 bits.
    pub const fn from_u128(bits: u128) -> Self {
        Self(bits)
    }

    /// The 128 bits a Client carries the attempt as.
    pub const fn as_u128(self) -> u128 {
        self.0
    }
}

/// Where the Landing stands as a Prompt is submitted from it: what the
/// Provisional Session it begins draws its location from, and what a Session
/// begun from it is asked for. The Landing's location stays the Client's
/// until its surface moves to the model, so a Client hands it in.
#[derive(Clone, Debug)]
pub struct LandingStand {
    /// The Execution Directory the Landing works in, where it names one.
    pub execution_directory: Option<PathBuf>,
    /// Whether that directory can be worked in, as its Server last said.
    pub execution_status: ExecutionDirectoryStatus,
    /// The Worktree the Landing intends a Session to begin in, where it does.
    pub new_worktree: Option<PrepareCheckoutRequest>,
    /// The Workspace the Landing waits on its Server to resolve, by the name
    /// a reader knows it by.
    pub resolving: Option<String>,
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
    prepared: Option<PreparedFor>,
    standing: ClaimStanding,
    phase: ProvisionalSessionPhase,
}

/// Where a Provisional Session stands, which is one reading rather than two:
/// a claim cannot be both waiting on an answer and refused, and an interrupt
/// can only be owed by a claim that is still waiting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaimStanding {
    /// Asked for and not answered — Working, as far as this client can say.
    /// `interrupt_intent` is a confirmed interrupt with nowhere to go yet: it
    /// waits here and travels with the Session's arrival.
    Claimed { interrupt_intent: bool },
    /// Refused by the Server, the reason standing where the Working Indicator
    /// was until the reader retries.
    Refused { error: String },
}

/// What a Provisional Session that is still claimed waits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProvisionalSessionPhase {
    PreparingWorktree,
    CreatingSession,
}

/// What a Server said of the Worktree it prepared for a Provisional Session.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub id: PreparationId,
    pub destination: ExecutionDirectory,
    /// Whether the Worktree is ready for the Session to begin in.
    pub ready: bool,
}

/// A Worktree already made for a Session that has not been created yet.
#[derive(Clone, Debug)]
struct PreparedFor {
    id: PreparationId,
    destination: ExecutionDirectory,
    ready: bool,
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

    /// Where the claim stands.
    pub fn standing(&self) -> &ClaimStanding {
        &self.standing
    }

    /// What the claim waits on.
    pub fn phase(&self) -> ProvisionalSessionPhase {
        self.phase
    }

    /// Whether the Server refused the Session claimed.
    pub fn refused(&self) -> bool {
        matches!(self.standing, ClaimStanding::Refused { .. })
    }

    /// Whether the reader confirmed an interrupt the claim holds until its
    /// Session arrives.
    pub const fn interrupt_intent(&self) -> bool {
        matches!(
            self.standing,
            ClaimStanding::Claimed {
                interrupt_intent: true
            }
        )
    }

    /// Records a confirmed interrupt, and answers whether this claim had not
    /// already taken one — a second confirmation asks for nothing new.
    fn hold_interrupt(&mut self) -> bool {
        match &mut self.standing {
            ClaimStanding::Claimed { interrupt_intent } if !*interrupt_intent => {
                *interrupt_intent = true;
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct PendingSubmission {
    source: DraftKey,
    target: SubmissionTarget,
    prompt: InitialPrompt,
    preparation_attempt: Option<PreparationAttempt>,
}

#[derive(Clone, Debug)]
struct FailedSubmission {
    source: DraftKey,
    target: SubmissionTarget,
    prompt: InitialPrompt,
}

/// A refused creation the reader had already walked away from, kept until the
/// Landing they wrote it in is drawn again.
///
/// Distinct from [`FailedSubmission`], which is a refusal waiting to be
/// reconciled against a Session that may yet report the Prompt: this one names
/// no Session, is answered by the Landing alone, and carries the words the
/// reader is owed.
#[derive(Clone, Debug)]
struct DeferredRefusal {
    error: String,
    prompt: InitialPrompt,
}

/// A Prompt one client is holding on a Session's behalf: a steer it has
/// admitted and drawn before the Session reports it, or one it has asked the
/// Session to withdraw and owes the reader back. Both are the same shape
/// because both are the same fact — this client, that Session, that Prompt —
/// read at different moments.
#[derive(Clone, Debug)]
struct HeldPrompt {
    session: SessionReference,
    prompt: InitialPrompt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SubmissionTarget {
    CreateSession,
    AdmitPrompt(SessionReference, PromptDelivery),
}

/// A Prompt waiting to begin a Turn of its own, as the composer lists it.
#[derive(Clone, Copy, Debug)]
pub struct QueuedPrompt<'a> {
    pub id: PromptId,
    pub text: &'a str,
    /// Who sent it on the user's behalf; `None` for the user's own.
    pub author: Option<&'a shaman_protocol::Author>,
}

/// What a Client holds of what its reader asked of Sessions.
#[derive(Clone, Debug, Default)]
pub(crate) struct Submissions {
    pending: Option<PendingSubmission>,
    failed: HashMap<PromptId, FailedSubmission>,
    /// The steers this Client admitted, followed until their Session delivers
    /// or withdraws them.
    steers: Vec<HeldPrompt>,
    /// The undelivered Prompts this client asked a Session to withdraw. Their
    /// text is this reader's to get back, which is why it is remembered here
    /// rather than derived from a Session every viewer reads the same.
    withdrawing: Vec<HeldPrompt>,
    /// A refusal owed to the Landing rather than to whatever the reader has
    /// since opened. A creation the reader walked away from still answers, and
    /// its answer belongs where the draft it hands back is: both wait here
    /// until the Landing is next drawn.
    deferred_refusal: Option<DeferredRefusal>,
    /// This client's own claim on a Session it has asked for and not been
    /// answered about, present exactly while the Provisional Session is the
    /// main view. It stands in place of a route rather than beside one: the
    /// route is what a Server has confirmed, and nothing here has been.
    provisional: Option<ProvisionalSession>,
    /// What the composer line says.
    composer_line: Option<String>,
}

/// What submitting the draft in view came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Submitted {
    /// Nothing was asked of a Server; where the draft was refused, the
    /// composer line says why.
    Nothing,
    /// Refused for a Skill the draft binds, which the composer line names.
    /// `asks_again` where the draft is a Session's, whose Skills a Client
    /// may ask its Server to read again.
    SkillRefused { asks_again: bool },
    /// The Prompt goes to the open Session.
    Admit {
        session: SessionReference,
        request: AdmitPromptRequest,
    },
    /// The Prompt claims a Provisional Session — afresh, or again where the
    /// Server refused the one standing — and asks for it.
    Claimed {
        /// Whether the claim was one already standing that the Server refused.
        retried: bool,
        creation: Creation,
    },
}

/// What a Provisional Session asks of its Server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Creation {
    /// Prepare the Worktree the Session is to begin in.
    PrepareCheckout {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        request: PrepareCheckoutRequest,
    },
    /// Create the Session.
    CreateSession(CreateSessionRequest),
    /// Nothing: the Landing names nowhere to work, which the composer line
    /// says.
    Nowhere,
}

/// What the Server's answer to a Session this Client asked for came to.
#[derive(Clone, Debug)]
pub enum CreationTaken {
    /// It answers some other claim than the one standing, which goes on
    /// waiting for its own.
    NotTheClaims,
    /// It answers a creation the reader had walked away from, which settles
    /// where its draft stands and opens nothing.
    Detached,
    /// It is the Session to open, in place of the claim it answered, now let
    /// go of, where one stood.
    Open {
        released: Option<ProvisionalSession>,
    },
}

/// What a refusal of a Session this Client asked for came to: the claim it
/// let go of, where it gave the reader back to the Landing.
#[derive(Clone, Debug)]
pub(crate) struct Refusal {
    pub released: Option<ProvisionalSession>,
}

/// What the Worktree prepared for a Provisional Session came to.
#[derive(Clone, Debug)]
pub(crate) enum PreparationTaken {
    /// The Session is asked for in it.
    Create(CreateSessionRequest),
    /// The preparation reported an error, which refused the claim.
    Refused {
        released: Option<ProvisionalSession>,
    },
}

impl ClientModel {
    /// What the composer line says, where it says anything.
    pub fn composer_line(&self) -> Option<&str> {
        self.submissions.composer_line.as_deref()
    }

    /// Says `text` in the composer line, in place of whatever it said.
    pub fn say(&mut self, text: impl Into<String>) {
        self.submissions.composer_line = Some(text.into());
    }

    /// Says `text` in the composer line where there is something to say, and
    /// nothing otherwise.
    pub fn set_composer_line(&mut self, text: Option<String>) {
        self.submissions.composer_line = text;
    }

    /// Stops saying anything in the composer line.
    pub fn clear_composer_line(&mut self) {
        self.submissions.composer_line = None;
    }

    /// The Provisional Session the main view draws, where a claim stands.
    pub fn provisional(&self) -> Option<&ProvisionalSession> {
        self.submissions.provisional.as_ref()
    }

    /// The origin-qualified reference a standing claim is keyed by. It names
    /// nothing on any Server: the identity is this client's own.
    pub fn provisional_reference(&self) -> Option<SessionReference> {
        Some(self.in_outlook(self.submissions.provisional.as_ref()?.session_id))
    }

    /// Whether a Prompt is on its way and not yet answered.
    #[cfg(test)]
    pub(crate) fn submission_pending(&self) -> bool {
        self.submissions.pending.is_some()
    }

    /// The Prompt on its way, where one is.
    pub fn pending_prompt_id(&self) -> Option<PromptId> {
        self.submissions
            .pending
            .as_ref()
            .map(|pending| pending.prompt.id)
    }

    /// Whether the Prompt on its way is one begun from the Landing, or one
    /// going to a Session on `origin`.
    pub fn submission_pending_to(&self, origin: &shaman_protocol::Outlook) -> Option<PromptId> {
        self.submissions
            .pending
            .as_ref()
            .filter(|pending| match &pending.target {
                SubmissionTarget::CreateSession => true,
                SubmissionTarget::AdmitPrompt(session, _) => session.origin == *origin,
            })
            .map(|pending| pending.prompt.id)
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
        self.submissions
            .provisional
            .as_ref()
            .and_then(|claim| claim.prepared.as_ref())
            .is_some_and(|prepared| {
                execution_directory == Some(prepared.destination.path.as_path())
            })
    }

    /// Submits the draft in view, to be delivered as `delivery` where it goes
    /// to a Session, from a Landing standing as `landing` says.
    ///
    /// A Client has resolved the draft's Skills against what it knows of its
    /// Catalog first, and carried out a command the draft spells itself.
    pub(crate) fn submit(&mut self, delivery: PromptDelivery, landing: &LandingStand) -> Submitted {
        // A Subagent's Session refuses Prompts, and its view offers no way to
        // write one; this guard keeps that true whatever surface asks.
        if self
            .open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.parent.is_some())
        {
            return Submitted::Nothing;
        }
        if self.submissions.pending.is_some() {
            return Submitted::Nothing;
        }
        if self
            .submissions
            .provisional
            .as_ref()
            .is_some_and(ProvisionalSession::refused)
        {
            return self.retry_provisional_session(landing);
        }
        // A Prompt is delivered to a Session, and a Session still loading is
        // not one yet. The draft stands where the reader wrote it and the
        // delivery waits, rather than racing a snapshot that may not come.
        if self.open.is_loading() {
            return Submitted::Nothing;
        }
        // Nor is a Session begun from a Landing still waiting on its
        // Workspace: it would begin in the Workspace the reader has left, or
        // somewhere the Server has yet to say. The draft stands and waits for
        // the answer, which leaves sending it to the reader, and the Landing
        // says so as work waiting on an Unreachable Remote does.
        if let Some(name) = &landing.resolving {
            self.say(format!(
                "{name} is still resolving; this waits until its server answers"
            ));
            return Submitted::Nothing;
        }
        let key = self.draft_in_view();
        if self.drafts.text(&key).trim().is_empty() {
            self.say("Prompt must contain non-whitespace text");
            return Submitted::Nothing;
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
            return Submitted::SkillRefused { asks_again: true };
        }
        if !matches!(key, DraftKey::Session(_))
            && landing.new_worktree.is_none()
            && landing.execution_directory.is_none()
        {
            self.say("Choose a working copy before starting a session");
            return Submitted::Nothing;
        }
        if !matches!(key, DraftKey::Session(_))
            && let ExecutionDirectoryStatus::Unavailable { reason } = &landing.execution_status
        {
            self.say(format!("Execution directory unavailable: {reason}"));
            return Submitted::Nothing;
        }
        let prompt = self.drafts.begin_submission(key.clone());
        self.submissions.failed.remove(&prompt.id);
        self.clear_composer_line();
        if let DraftKey::Session(session) = &key {
            self.submissions.pending = Some(PendingSubmission {
                source: key.clone(),
                target: SubmissionTarget::AdmitPrompt(session.clone(), delivery),
                prompt: prompt.clone(),
                preparation_attempt: None,
            });
            return Submitted::Admit {
                session: session.clone(),
                request: AdmitPromptRequest { prompt, delivery },
            };
        }
        self.submissions.pending = Some(PendingSubmission {
            source: key,
            target: SubmissionTarget::CreateSession,
            prompt: prompt.clone(),
            preparation_attempt: None,
        });
        Submitted::Claimed {
            retried: false,
            creation: self.begin_provisional_session(prompt, landing),
        }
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
        landing: &LandingStand,
    ) -> Creation {
        self.clear_composer_line();
        let phase = if landing.new_worktree.is_some() {
            ProvisionalSessionPhase::PreparingWorktree
        } else {
            ProvisionalSessionPhase::CreatingSession
        };
        self.submissions.provisional = Some(ProvisionalSession {
            session_id: SessionId::new(),
            prompt: prompt.clone(),
            prepared: None,
            phase,
            standing: ClaimStanding::Claimed {
                interrupt_intent: false,
            },
        });
        self.creation(prompt, landing)
    }

    /// Asks for the refused Session again.
    ///
    /// An empty composer means the very Prompt that was refused — the one place
    /// an empty submit is not an error — and anything typed replaces it: a new
    /// Prompt, drawn in the old one's place. Either way the request context the
    /// reader submitted under is reused, so a retry cannot quietly land
    /// somewhere else, and the refusal gives way to the Working Indicator.
    fn retry_provisional_session(&mut self, landing: &LandingStand) -> Submitted {
        let key = DraftKey::Landing;
        let typed = !self.drafts.text(&key).trim().is_empty();
        if typed && let Some(error) = self.drafts.get(&key).and_then(|draft| draft.skill_issue()) {
            self.say(error.to_owned());
            return Submitted::SkillRefused { asks_again: false };
        }
        let prompt = if typed {
            self.drafts.begin_submission(key.clone())
        } else {
            self.submissions
                .provisional
                .as_ref()
                .expect("a retry answers the claim that was refused")
                .prompt
                .clone()
        };
        let claim = self
            .submissions
            .provisional
            .as_mut()
            .expect("a retry answers the claim that was refused");
        claim.prompt = prompt.clone();
        claim.standing = ClaimStanding::Claimed {
            interrupt_intent: false,
        };
        self.submissions.failed.remove(&prompt.id);
        self.clear_composer_line();
        self.submissions.pending = Some(PendingSubmission {
            source: key,
            target: SubmissionTarget::CreateSession,
            prompt: prompt.clone(),
            preparation_attempt: None,
        });
        Submitted::Claimed {
            retried: true,
            creation: self.creation(prompt, landing),
        }
    }

    /// Asks for the Session this Prompt is written for: the Worktree already
    /// prepared for it, a new one where that intent stands, or the Execution
    /// Directory the reader is working in.
    ///
    /// Both the first submission and every retry come through here, so a retry
    /// is asked under the context the reader is in rather than one they have
    /// left, and a Worktree already made for this Prompt is never made twice.
    fn creation(&mut self, prompt: InitialPrompt, landing: &LandingStand) -> Creation {
        // The Worktree this claim's Prompt was prepared for is where it is
        // asked for again, wherever the reader has moved since: a retry is the
        // same request, and a claim that prepared a Worktree never prepares a
        // second one to strand the first.
        let prepared = self
            .submissions
            .provisional
            .as_ref()
            .and_then(|claim| claim.prepared.clone())
            .filter(|prepared| prepared.ready);
        if let Some(prepared) = prepared {
            return Creation::CreateSession(CreateSessionRequest {
                session_id: None,
                preparation_id: Some(prepared.id),
                agent_selection: self.landing_agent_selection().cloned(),
                execution_directory: prepared.destination,
                prompt,
            });
        }
        if let Some(intent) = &landing.new_worktree {
            let mut request = intent.clone();
            // The owning Server names the Worktree from the Prompt as bound,
            // leaving out its Skill markers and Attachment labels itself.
            request.prompt = PreparationPrompt {
                text: prompt.text.clone(),
                skill_invocations: prompt.skill_invocations.clone(),
                attachments: prompt.attachments.clone(),
            };
            if let Some(selection) = self.landing_agent_selection() {
                request.provider = selection.provider.clone();
            }
            let attempt = PreparationAttempt::fresh();
            if let Some(pending) = self.submissions.pending.as_mut() {
                pending.preparation_attempt = Some(attempt);
            }
            return Creation::PrepareCheckout {
                attempt,
                prompt_id: prompt.id,
                request,
            };
        }
        let Some(path) = landing.execution_directory.clone() else {
            self.say("Choose a working copy before starting a session");
            return Creation::Nowhere;
        };
        Creation::CreateSession(CreateSessionRequest {
            session_id: None,
            preparation_id: None,
            agent_selection: self.landing_agent_selection().cloned(),
            execution_directory: ExecutionDirectory { path },
            prompt,
        })
    }

    /// Whether the preparation `attempt` for `prompt_id` is the one the Prompt
    /// on its way awaits.
    pub fn awaits_preparation(&self, attempt: PreparationAttempt, prompt_id: PromptId) -> bool {
        self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == prompt_id && pending.preparation_attempt == Some(attempt)
        })
    }

    /// Takes the Worktree prepared for the Prompt on its way, which a Client
    /// has found it awaits: the preparation `id`, made at `destination` and
    /// `ready` or not. Where the preparation reports an error the claim is
    /// refused, keeping the retained Worktree for the next attempt to resume;
    /// otherwise the Session is asked for in it, from the Landing's Agent
    /// Selection.
    pub(crate) fn take_preparation(
        &mut self,
        prompt_id: PromptId,
        prepared: Prepared,
        error: Option<String>,
    ) -> PreparationTaken {
        let Prepared {
            id,
            destination,
            ready,
        } = prepared;
        if let Some(claim) = self.submissions.provisional.as_mut() {
            claim.prepared = Some(PreparedFor {
                id,
                destination: destination.clone(),
                ready,
            });
        }
        if let Some(error) = error {
            // Preparation refusals have the same retry affordance as
            // creation refusals, but keep the retained Worktree proof above
            // so the next attempt resumes this exact checkout.
            return PreparationTaken::Refused {
                released: self.refuse_creation(prompt_id, error, false),
            };
        }
        let prompt = self
            .submissions
            .pending
            .as_ref()
            .expect("a preparation awaited has its pending submission")
            .prompt
            .clone();
        if let Some(claim) = self.submissions.provisional.as_mut() {
            claim.phase = ProvisionalSessionPhase::CreatingSession;
            if let Some(prepared) = &mut claim.prepared {
                prepared.ready = true;
            }
        }
        PreparationTaken::Create(CreateSessionRequest {
            session_id: None,
            preparation_id: Some(id),
            agent_selection: self.landing_agent_selection().cloned(),
            execution_directory: destination,
            prompt,
        })
    }

    /// Takes the failure of the preparation `attempt` for `prompt_id`, where
    /// it is the one awaited, and answers `None` where it was not.
    pub(crate) fn take_preparation_failure(
        &mut self,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        error: String,
    ) -> Option<Refusal> {
        let current = self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == prompt_id
                && pending.target == SubmissionTarget::CreateSession
                && pending.preparation_attempt == Some(attempt)
        });
        current.then(|| Refusal {
            released: self.refuse_creation(prompt_id, error, false),
        })
    }

    /// Takes the Server's refusal of the Session `prompt_id` asked for, where
    /// it is the one awaited, and answers `None` where it was not.
    pub(crate) fn take_creation_failure(
        &mut self,
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    ) -> Option<Refusal> {
        let awaited = self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == prompt_id && pending.target == SubmissionTarget::CreateSession
        });
        awaited.then(|| Refusal {
            released: self.refuse_creation(
                prompt_id,
                error,
                code == Some(SessionErrorCode::InvalidSkillInvocation),
            ),
        })
    }

    /// Takes the Server's word that `session` admitted `prompt_id`.
    pub(crate) fn take_admission(&mut self, session: &SessionReference, prompt_id: PromptId) {
        if self.awaits_admission(session, prompt_id) {
            self.acknowledge_pending_submission(prompt_id);
        }
    }

    /// Takes the Server's refusal of `prompt_id` asked of `session`, and
    /// answers what claim it let go of.
    pub(crate) fn take_admission_failure(
        &mut self,
        session: &SessionReference,
        prompt_id: PromptId,
        error: String,
    ) -> Option<ProvisionalSession> {
        if !self.awaits_admission(session, prompt_id) {
            return None;
        }
        self.fail_pending_submission(prompt_id, error)
    }

    fn awaits_admission(&self, session: &SessionReference, prompt_id: PromptId) -> bool {
        self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == prompt_id
                && matches!(
                    &pending.target,
                    SubmissionTarget::AdmitPrompt(target, _) if target == session
                )
        })
    }

    /// Gives back the Prompt on its way, `prompt_id`, with `error` for why:
    /// its draft is restored to be sent again under its identity, and the
    /// refusal kept for a Session that may yet report it. Answers the claim it
    /// let go of.
    pub fn fail_pending_submission(
        &mut self,
        prompt_id: PromptId,
        error: String,
    ) -> Option<ProvisionalSession> {
        let matches = self
            .submissions
            .pending
            .as_ref()
            .is_some_and(|pending| pending.prompt.id == prompt_id);
        if !matches {
            return None;
        }
        let pending = self
            .submissions
            .pending
            .take()
            .expect("matching pending submission exists");
        let created_session = pending.target == SubmissionTarget::CreateSession;
        // A Provisional Session stands for a Server's answer about a Session.
        // Anything else that stops a submission on its way — a Worktree that
        // could not be prepared, Skills to reselect in a destination — is about
        // the draft, so the reader goes back to the Landing holding it rather
        // than standing in a view whose composer means retry.
        let abandoned = if self
            .submissions
            .provisional
            .as_ref()
            .is_some_and(|claim| claim.prompt.id == prompt_id)
        {
            self.abandon_provisional_session()
        } else {
            None
        };
        self.drafts
            .admission_failed(pending.source.clone(), &pending.prompt);
        self.submissions.failed.insert(
            pending.prompt.id,
            FailedSubmission {
                source: pending.source,
                target: pending.target,
                prompt: pending.prompt.clone(),
            },
        );
        // A creation the reader walked away from answers to the Landing, where
        // the draft it just restored stands, rather than to whatever they
        // opened in the meantime.
        if created_session && self.open.route().is_some() {
            self.submissions.deferred_refusal = Some(DeferredRefusal {
                error,
                prompt: pending.prompt,
            });
            return abandoned;
        }
        self.say(error);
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
    fn refuse_creation(
        &mut self,
        prompt_id: PromptId,
        error: String,
        restore_for_editing: bool,
    ) -> Option<ProvisionalSession> {
        let refuses_claim = self
            .submissions
            .provisional
            .as_ref()
            .is_some_and(|claim| claim.prompt.id == prompt_id && !claim.refused())
            && self
                .submissions
                .pending
                .as_ref()
                .is_some_and(|pending| pending.prompt.id == prompt_id);
        if !refuses_claim {
            return self.fail_pending_submission(prompt_id, error);
        }
        let prompt = self
            .submissions
            .pending
            .take()
            .expect("the refused claim has its pending submission")
            .prompt;
        if restore_for_editing && self.drafts.is_empty(&DraftKey::Landing) {
            self.drafts.admission_failed(DraftKey::Landing, &prompt);
        }
        self.submissions
            .provisional
            .as_mut()
            .expect("the refused claim was just observed")
            .standing = ClaimStanding::Refused { error };
        None
    }

    /// Gives up a Provisional Session, which a newer route does without pulling
    /// the client back: the creation goes on, and its answer no longer decides
    /// where the reader is. A refused Prompt is the reader's again: its text
    /// goes back to the Landing as a draft, to be resubmitted as the very
    /// Prompt it was.
    pub fn abandon_provisional_session(&mut self) -> Option<ProvisionalSession> {
        let abandoned = self.release_claim()?;
        if abandoned.refused() {
            self.drafts
                .admission_failed(DraftKey::Landing, &abandoned.prompt);
        }
        Some(abandoned)
    }

    /// Lets go of a claim and the view it kept, however it ended: given up by
    /// the reader, or answered by the Session it was a claim on. Nothing keyed
    /// by its local identity outlives it.
    pub(crate) fn release_claim(&mut self) -> Option<ProvisionalSession> {
        let reference = self.provisional_reference();
        let released = self.submissions.provisional.take()?;
        if let Some(reference) = reference {
            self.drop_view(&reference);
        }
        Some(released)
    }

    /// Gives up the claim while it still prepares its Worktree, as the
    /// reader's confirmed interrupt does: no Prompt is admitted, and its text
    /// returns to the Landing's draft. Any checkout under way may finish, and
    /// its late answer no longer has a submission to answer. Answers the claim
    /// let go of, where one was preparing.
    pub(crate) fn withdraw_preparing_claim(&mut self) -> Option<ProvisionalSession> {
        if self
            .submissions
            .provisional
            .as_ref()
            .is_none_or(|claim| claim.phase != ProvisionalSessionPhase::PreparingWorktree)
        {
            return None;
        }
        let claim = self
            .release_claim()
            .expect("the preparing provisional session was just observed");
        if self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == claim.prompt.id
                && pending.target == SubmissionTarget::CreateSession
        }) {
            self.submissions.pending = None;
        }
        self.drafts.return_prompt(DraftKey::Landing, &claim.prompt);
        self.clear_composer_line();
        Some(claim)
    }

    /// Records the reader's confirmed interrupt on the claim, which has no
    /// Session to send it to yet, and answers whether it had not already
    /// taken one.
    pub(crate) fn hold_claim_interrupt(&mut self) -> bool {
        self.submissions
            .provisional
            .as_mut()
            .is_some_and(ProvisionalSession::hold_interrupt)
    }

    /// Whether a snapshot arriving on the open Session's stream as `event`
    /// lets go of the claim standing: any claim is answered by a Session
    /// arriving, whether or not it is the one the claim was for. A Client
    /// with work of its own on letting go of a claim does it before handing
    /// the event over, while the Landing is still the one in view.
    pub fn session_event_releases_claim(&self, event: &crate::events::SessionEvent) -> bool {
        matches!(event, crate::events::SessionEvent::Snapshot(_))
            && !self.open.events_blocked()
            && self.submissions.provisional.is_some()
    }

    /// Takes the Session the Server made, where it answers the claim the
    /// client drew for it or a creation the reader walked away from.
    ///
    /// A claim is answered by the Session carrying its Prompt and by no other:
    /// a creation that names a different one is not this claim's answer, so
    /// the claim stands and the interrupt it holds waits for the Session it
    /// was meant for.
    pub fn take_created_session(&mut self, snapshot: &SessionSnapshot) -> CreationTaken {
        let answers_claim = self.submissions.provisional.as_ref().is_some_and(|claim| {
            snapshot
                .prompts
                .iter()
                .any(|prompt| prompt.id == claim.prompt.id)
        });
        if self.submissions.provisional.is_some() && !answers_claim {
            return CreationTaken::NotTheClaims;
        }
        let released = self.release_claim();
        // Without a claim, the only creation this client could have walked away
        // from is the submission still waiting on an answer. A Session arriving
        // for anything else — a client that never drew a claim for it — is
        // opened as it always was.
        if released.is_none() && self.detach_creation(snapshot) {
            return CreationTaken::Detached;
        }
        CreationTaken::Open { released }
    }

    /// Lets go of a creation the reader walked away from before it was
    /// answered: the Session is theirs and reaches the Sidebar through the
    /// catalog, but the submission that made it settles where its draft stands
    /// rather than under a Session they are not in.
    fn detach_creation(&mut self, snapshot: &SessionSnapshot) -> bool {
        let settles = self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.target == SubmissionTarget::CreateSession
                && snapshot
                    .prompts
                    .iter()
                    .any(|prompt| prompt.id == pending.prompt.id)
        });
        if !settles {
            return false;
        }
        let pending = self
            .submissions
            .pending
            .take()
            .expect("the settling submission was just observed");
        self.drafts
            .admission_reconciled(pending.source.clone(), pending.source, &pending.prompt);
        true
    }

    /// The Prompt on its way was admitted, wherever the reader now stands.
    fn acknowledge_pending_submission(&mut self, prompt_id: PromptId) {
        let detached = self.submissions.pending.as_ref().is_some_and(|pending| {
            pending.prompt.id == prompt_id
                && matches!(
                    &pending.target,
                    SubmissionTarget::AdmitPrompt(session, _)
                        if self.open.reference() != Some(session)
                )
        });
        if !detached {
            self.reconcile_pending_submission();
            return;
        }
        let pending = self
            .submissions
            .pending
            .take()
            .expect("detached pending submission was just observed");
        // The reader has walked away from the Session, but the steer is still
        // this client's: it is followed there for when they come back.
        if let SubmissionTarget::AdmitPrompt(session, PromptDelivery::Steer) = &pending.target {
            self.follow_steer(session.clone(), pending.prompt.clone());
        }
        self.drafts
            .admission_reconciled(pending.source.clone(), pending.source, &pending.prompt);
        self.clear_composer_line();
    }

    /// Hands the reader the refusal owed to the Landing, now that it is the
    /// Landing they stand on, with the draft it gives back.
    pub fn deliver_deferred_refusal(&mut self) {
        if let Some(refusal) = self.submissions.deferred_refusal.take() {
            self.drafts
                .admission_failed(DraftKey::Landing, &refusal.prompt);
            self.say(refusal.error);
        }
    }

    /// Gives up the withdrawals this client was owed. A Prompt comes back to
    /// the composer of the Session it was written in while the reader is
    /// standing in it; once they have left, the answer is stale and the draft
    /// they write next is theirs alone.
    pub fn forget_awaited_withdrawals(&mut self) {
        self.submissions.withdrawing.clear();
    }

    /// Lets go of what this Client asked of `session`, which is gone: the
    /// steers it follows there, the Prompt on its way to it, and those it
    /// refused.
    pub fn forget_submissions_to(&mut self, session: &SessionReference) {
        self.forget_steers_to(session);
        if self.submissions.pending.as_ref().is_some_and(|submission| {
            matches!(
                &submission.target,
                SubmissionTarget::AdmitPrompt(target, _) if target == session
            )
        }) {
            self.submissions.pending = None;
        }
        self.submissions.failed.retain(|_, submission| {
            !matches!(
                &submission.target,
                SubmissionTarget::AdmitPrompt(target, _) if target == session
            )
        });
    }

    /// Stops following the steers sent to `session`.
    pub fn forget_steers_to(&mut self, session: &SessionReference) {
        self.submissions
            .steers
            .retain(|steer| &steer.session != session);
    }

    /// Lets go of the Prompt on its way and every steer this Client follows,
    /// as turning toward another Server does.
    pub fn forget_submissions_in_flight(&mut self) {
        self.submissions.pending = None;
        self.submissions.steers.clear();
    }

    fn follow_steer(&mut self, session: SessionReference, prompt: InitialPrompt) {
        if self
            .submissions
            .steers
            .iter()
            .any(|pending| pending.prompt.id == prompt.id)
        {
            return;
        }
        self.submissions.steers.push(HeldPrompt { session, prompt });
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
    pub fn await_withdrawal(&mut self, session: &SessionReference, own: Option<PromptId>) {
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
        let owned = |id: PromptId| {
            own == Some(id)
                || self
                    .submissions
                    .steers
                    .iter()
                    .any(|held| &held.session == session && held.prompt.id == id)
        };
        let Some(awaited) = candidates
            .iter()
            .find(|prompt| owned(prompt.id))
            .or(candidates.first())
            .map(|prompt| initial_prompt(prompt))
        else {
            return;
        };
        if self
            .submissions
            .withdrawing
            .iter()
            .any(|held| held.prompt.id == awaited.id)
        {
            return;
        }
        self.submissions.withdrawing.push(HeldPrompt {
            session: session.clone(),
            prompt: awaited,
        });
    }

    /// Settles what this Client asked of the open Session against what has
    /// just landed of it, as `taken` says: an Agent Selection it confirmed
    /// gives way to the Session's own where that may have changed, the Prompt
    /// on its way and those refused are found admitted, the steers it follows
    /// delivered or given back, the Prompts it asked withdrawn handed back,
    /// and the drafts kept of Prompts delivered let go of. A Client with work
    /// of its own on a Session landing does it between taking the event and
    /// this.
    pub fn reconcile_submissions(&mut self, taken: &crate::session::SessionEventTaken) {
        if !taken.landed {
            return;
        }
        if taken.agent_selection_changed {
            self.agent_selection_landed();
        }
        self.reconcile_pending_submission();
        self.reconcile_failed_submissions();
        self.reconcile_pending_steers();
        self.reconcile_withdrawn_prompts();
        self.forget_delivered_drafts();
    }

    fn open_snapshot_and_reference(&self) -> Option<(&SessionSnapshot, SessionReference)> {
        let snapshot = self.open.projection().map(SessionProjection::snapshot)?;
        let reference = self
            .open
            .reference()
            .cloned()
            .expect("a session snapshot carries its reference");
        Some((snapshot, reference))
    }

    fn reconcile_pending_submission(&mut self) {
        let Some(pending) = self.submissions.pending.as_ref() else {
            return;
        };
        let Some((snapshot, session)) = self.open_snapshot_and_reference() else {
            return;
        };
        if !snapshot
            .prompts
            .iter()
            .any(|prompt| prompt.id == pending.prompt.id)
        {
            return;
        }
        let destination = DraftKey::Session(session);
        let pending = self
            .submissions
            .pending
            .take()
            .expect("pending submission was just observed");
        // The steer is this client's to follow to the end, whatever the
        // Session first shows of it: one already withdrawn may be owed back.
        if let SubmissionTarget::AdmitPrompt(session, PromptDelivery::Steer) = &pending.target {
            self.follow_steer(session.clone(), pending.prompt.clone());
        }
        self.drafts
            .admission_reconciled(pending.source, destination, &pending.prompt);
        self.clear_composer_line();
    }

    fn reconcile_failed_submissions(&mut self) {
        let Some((snapshot, session)) = self.open_snapshot_and_reference() else {
            return;
        };
        let destination = DraftKey::Session(session);
        let reconciled = self
            .submissions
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
        for prompt_id in reconciled {
            let failed = self
                .submissions
                .failed
                .remove(&prompt_id)
                .expect("failed submission identity was just observed");
            if let SubmissionTarget::AdmitPrompt(session, PromptDelivery::Steer) = &failed.target {
                self.follow_steer(session.clone(), failed.prompt.clone());
            }
            if self.drafts.late_admission_reconciled(
                failed.source,
                destination.clone(),
                &failed.prompt,
            ) {
                self.clear_composer_line();
            }
        }
    }

    /// Lets go of each steer this client admitted once the Session has
    /// delivered or withdrawn it. One the Session withdrew because the
    /// requested Compaction it was held behind never completed comes back to
    /// the composer it was written in (ADR 0041): no one asked for that Prompt
    /// back, so it goes to the client that wrote it. The Prompt says so
    /// itself, so this client need not have seen it held.
    fn reconcile_pending_steers(&mut self) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let mut returned = Vec::new();
        self.submissions.steers.retain(|pending| {
            if pending.session != session {
                return true;
            }
            match snapshot
                .prompts
                .iter()
                .find(|prompt| prompt.id == pending.prompt.id)
            {
                Some(prompt) if prompt.status == PromptStatus::Pending => true,
                Some(Prompt {
                    withdrawal: Some(PromptWithdrawal::CompactionUnfinished { .. }),
                    ..
                }) => {
                    returned.push(pending.prompt.clone());
                    false
                }
                _ => false,
            }
        });
        for prompt in returned {
            self.drafts
                .return_withdrawn_prompt(DraftKey::Session(session.clone()), &prompt);
        }
    }

    /// Returns each withdrawn Prompt this Client asked for to the composer of
    /// the Session it was written in, as a refused admission does.
    fn reconcile_withdrawn_prompts(&mut self) {
        let (Some(snapshot), Some(session)) =
            (self.open.snapshot(), self.open.reference().cloned())
        else {
            return;
        };
        let mut returned = Vec::new();
        self.submissions.withdrawing.retain(|awaited| {
            if awaited.session != session {
                return true;
            }
            match snapshot
                .prompts
                .iter()
                .find(|prompt| prompt.id == awaited.prompt.id)
            {
                Some(prompt) if prompt.status == PromptStatus::Pending => true,
                Some(prompt) if prompt.status == PromptStatus::Cancelled => {
                    returned.push(awaited.prompt.clone());
                    false
                }
                // Delivered after all, or gone from the Session: nothing to
                // hand back.
                _ => false,
            }
        });
        for prompt in returned {
            self.drafts
                .return_withdrawn_prompt(DraftKey::Session(session.clone()), &prompt);
        }
    }

    /// Lets the open Session's composer go of the folded draft it keeps for
    /// each Prompt the Session has delivered. Asked after the Prompts the
    /// Session gave back have been returned, which read those drafts.
    fn forget_delivered_drafts(&mut self) {
        let Some((snapshot, session)) = self.open_snapshot_and_reference() else {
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
    /// Messages they will become.
    ///
    /// A Prompt admitted to begin a Turn and not yet delivered is one of them
    /// for every client, read off the Session itself, so no reader waits on the
    /// Agent to see what was asked. The client that submitted one draws it from
    /// its own hand first, before the Server has confirmed anything; the two
    /// readings are the same Prompt, so the identity decides and never the
    /// source. A Prompt a Sidekick sent is read off the Session like any
    /// other, and carries its author, so it is drawn as the Sidekick's from
    /// the moment it is admitted.
    pub fn provisional_prompts(&self, session_id: SessionId) -> Vec<PendingPrompt> {
        let session = self.in_outlook(session_id);
        let mut prompts = self
            .submissions
            .steers
            .iter()
            .filter(|steer| steer.session == session)
            .map(|steer| PendingPrompt::users(steer.prompt.clone()))
            .collect::<Vec<_>>();
        if let Some(pending) = self.submissions.pending.as_ref().filter(|pending| {
            pending.target == SubmissionTarget::AdmitPrompt(session.clone(), PromptDelivery::Steer)
        }) {
            prompts.push(PendingPrompt::users(pending.prompt.clone()));
        }
        let open = self
            .open
            .projection()
            .filter(|projection| projection.session_id() == session_id);
        let admitted = open
            .into_iter()
            .flat_map(|projection| &projection.snapshot().prompts)
            .filter(|prompt| {
                prompt.status == PromptStatus::Pending && prompt.delivery == PromptDelivery::Steer
            })
            .filter(|prompt| !prompts.iter().any(|drawn| drawn.prompt.id == prompt.id))
            .filter(|prompt| {
                self.open.projection().is_none_or(|projection| {
                    !projection
                        .snapshot()
                        .turns
                        .iter()
                        .any(|turn| turn.prompt_id == Some(prompt.id))
                })
            })
            .map(|prompt| PendingPrompt {
                prompt: initial_prompt(prompt),
                author: prompt.author.clone(),
            })
            .collect::<Vec<_>>();
        prompts.extend(admitted);
        prompts
    }

    /// The Prompts queued to begin Turns of their own in the open Session
    /// `session_id`, in the order they were admitted, then the one this
    /// Client is queueing there and has not seen admitted.
    pub fn queued_prompts(&self, session_id: SessionId) -> Vec<QueuedPrompt<'_>> {
        let session_reference = self.in_outlook(session_id);
        let mut queued = self
            .open
            .projection()
            .filter(|session| session.session_id() == session_id)
            .map(|session| {
                let mut prompts = session
                    .snapshot()
                    .prompts
                    .iter()
                    .filter(|prompt| {
                        prompt.status == PromptStatus::Pending
                            && prompt.delivery == PromptDelivery::Queue
                    })
                    .collect::<Vec<_>>();
                prompts.sort_unstable_by_key(|prompt| prompt.admission_order);
                prompts
                    .into_iter()
                    .map(|prompt| QueuedPrompt {
                        id: prompt.id,
                        text: &prompt.text,
                        author: prompt.author.as_ref(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(pending) = self.submissions.pending.as_ref().filter(|pending| {
            pending.target
                == SubmissionTarget::AdmitPrompt(session_reference.clone(), PromptDelivery::Queue)
                && !queued.iter().any(|entry| entry.id == pending.prompt.id)
        }) {
            queued.push(QueuedPrompt {
                id: pending.prompt.id,
                text: &pending.prompt.text,
                author: None,
            });
        }
        queued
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
        let provisional = self.submissions.provisional.as_ref()?;
        Some(SessionSnapshot {
            title: provisional.prompt.text.trim().to_owned(),
            icon: None,
            session: shaman_protocol::Session {
                pending_move: None,
                context_fill: None,
                prompt_cache: None,
                id: provisional.session_id,
                workspace: workspace.clone(),
                execution_directory: ExecutionDirectory {
                    path: execution_directory
                        .map_or_else(|| workspace.path.clone(), Path::to_path_buf),
                },
                checkout: None,
                agent_selection: self.landing_agent_selection().cloned(),
                agent_selection_availability: shaman_protocol::ModelAvailability::Available,
                approval_posture: None,
                status: shaman_protocol::SessionStatus::Active,
                working_since: None,
                monitoring_since: None,
                parent: None,
                begun_by: None,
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
            attachments: self.drafts.uploaded(&provisional.prompt.attachments),
            waiting_on_subagents: None,
            current_model: None,
        })
    }
}

/// A Prompt as it was submitted, read off the Session holding it.
fn initial_prompt(prompt: &Prompt) -> InitialPrompt {
    InitialPrompt {
        id: prompt.id,
        text: prompt.text.clone(),
        skill_invocations: prompt.skill_invocations.clone(),
        attachments: prompt.attachments.clone(),
    }
}
