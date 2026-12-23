//! A Session's work on pull requests, the same in every Client (ADR-0084,
//! ADR-0111): what it links and watches, the stacked git actions on its
//! Worktree's branch, and a pull request checked out to begin a Session on.
//!
//! At most one [`WorkSheet`] stands open over the Session: the list of its
//! links, the git actions, or a pull request being checked out. What each
//! holds is presentation-free, read by a Client through the readings here and
//! acted on through the acts beside them; where it is drawn, the caret in what
//! is typed and how far a list is scrolled are the Client's.
//!
//! The model carries out nothing itself. Every act queues a [`WorkAsk`],
//! numbered, which `shaman-client-runtime` carries out on the Server it names
//! and answers with a [`WorkAnswer`] of the same number. Four rules keep what
//! is shown true:
//!
//! - An answer settles only the ask it is numbered to. One nothing waits on
//!   any longer — what was written changed, the sheet closed — moves nothing:
//!   it never opens, closes or turns anything its reader is looking at.
//! - One change to a Session's links is under way at a time, and one git
//!   action in a Worktree, and another is refused aloud.
//! - What a reader writes is theirs: an answer never writes over it, and a
//!   failure leaves it as it was.
//! - Anyone may write a pull request, a branch's name, a check's and what a
//!   hook says, so each is made plain ([`crate::issues::plain`]) where it is
//!   read out of here.

use std::collections::{BTreeMap, HashMap};

use shaman_protocol::{
    BranchPullRequestStatus, Outlook, PullRequestRef, RepositoryId, SessionReference,
    SessionTimestamp,
};

use crate::{
    issues::IssueAt,
    sidebar::words::{Age, compact_age},
    status::StatusRole,
};

/// What `$result` answered as the kind of response `$kind` names, or the
/// failure of a Server answering something else.
macro_rules! answered {
    ($result:expr, $kind:ident) => {
        $result.and_then(|response| match response {
            $crate::pull_request_work::WorkResponse::$kind(answer) => Ok(answer),
            _ => Err($crate::pull_request_work::WorkFailure::said(
                "the server answered something else",
            )),
        })
    };
}

mod actions;
mod asks;
mod branches;
mod checkout;
mod links;
#[cfg(test)]
pub(crate) mod tests;
mod watches;

pub use actions::{
    ACTIONS, ActionPlan, ActionRun, ActionsReading, ActionsSheet, CONFIRMS_AFTER_MS, ChosenFiles,
    CopyReading, CopyStanding, FileRow, FilesReading, GIT_ACTIONS, HookOutput, NextTry,
    OUTPUT_BYTES, OUTPUT_LINES, OutputKind, OutputLine, PhaseStanding, PhaseStep, RunStanding,
    WRITING, WRITTEN_AS_IT_RUNS, action_label, action_of, action_verb, phase_label,
};
pub use asks::{WorkAnswer, WorkAsk, WorkFailure, WorkRequest, WorkResponse};
pub use branches::{ChangedFile, Workplace, WorktreeAt, changed_files, smart_action, unpushed};
pub use checkout::{
    CHECK_OUT_PULL_REQUEST, CheckoutDestination, CheckoutFrom, CheckoutSheet, DestinationRow,
    ForkReading, FoundPullRequest, LandInCheckout, REFERENCE_PLACEHOLDER, StartFromPullRequest,
};
pub use links::{
    CheckRow, ChecksReading, IssueCard, LINKS_AND_WATCHES, LinkAct, LinkChange, LinkForm, LinkKey,
    LinkKind, LinksSheet, NOTHING_LINKED, PullRequestCard, PullRequestLook, SessionLinks,
    WatchReading, check_words, primary_pull_request, until_word,
};
pub use watches::WatchesSheet;

/// What an ask comes to whose answer can no longer come.
const RUN_ENDED: &str = "the connection to the server was lost";

/// What stands open over the Session.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkSheet {
    Links(LinksSheet),
    Watches(WatchesSheet),
    Actions(ActionsSheet),
    CheckOut(Box<CheckoutSheet>),
}

/// The field that takes what is typed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkField {
    LinkReference,
    CheckoutReference,
    CommitMessage,
    PullRequestTitle,
    PullRequestBody,
    BaseBranch,
}

impl WorkField {
    /// Whether it holds lines rather than one.
    pub const fn is_multiline(self) -> bool {
        matches!(self, Self::CommitMessage | Self::PullRequestBody)
    }
}

/// What an act came to, said once in the sheet it is of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkNotice {
    pub text: String,
    pub role: StatusRole,
}

/// What something came to that its reader is not looking at, and the Session it
/// is of, which is named to them where they have another open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaidElsewhere {
    pub(crate) of: Option<SessionReference>,
    pub(crate) text: String,
}

/// What an act asks of its Client, beyond what is done here.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkOutcome {
    Nothing,
    /// Open a web page, its address already judged safe to open.
    OpenLink(String),
    /// Leave for the Issues browser, on an issue.
    OpenIssue(IssueAt),
    /// Leave for the Landing where a pull request was checked out, which is
    /// attached to it already.
    Land(Box<LandInCheckout>),
}

/// What an ask not yet answered is for.
#[derive(Clone, Debug)]
enum Pending {
    References,
    Tree(WorktreeAt),
    /// A branch's pull request, of one of the Server's.
    Branch(Outlook),
    Checks((Outlook, PullRequestRef)),
    IssueStatuses(Outlook),
    /// What a reference written to be linked names.
    LinkNamed(SessionReference),
    /// A change of a Session's links.
    Links(SessionReference),
    WatchWorkflow(SessionReference),
    Watches,
    Message(WorktreeAt),
    PullRequestDraft(WorktreeAt),
    BeginAction(WorktreeAt),
    FollowAction(WorktreeAt),
    CancelAction(WorktreeAt),
    Worktrees,
    CheckoutFound,
    CheckedOut {
        origin: Outlook,
        number: u64,
        /// The Session it was checked out from, where it was from one.
        session: Option<SessionReference>,
    },
}

#[derive(Clone, Debug)]
struct ReferenceSearch {
    origin: Outlook,
    request: shaman_protocol::ReferenceSearchRequest,
    id: u64,
    scope: crate::text_binding::ReferenceScope,
    entries: Vec<shaman_protocol::ComposerReference>,
}

/// The work on pull requests, as it stands.
#[derive(Clone, Debug, Default)]
pub struct PullRequestWork {
    now: u64,
    /// How many asks have been made, which numbers the next.
    asked: u64,
    references: Option<ReferenceSearch>,
    asks: Vec<WorkAsk>,
    pending: BTreeMap<u64, Pending>,
    /// Where the reader stands.
    place: Option<Workplace>,
    trees: HashMap<WorktreeAt, branches::HeldTree>,
    branches: HashMap<(Outlook, RepositoryId, String), BranchPullRequestStatus>,
    sheet: Option<WorkSheet>,
    checks: HashMap<(Outlook, PullRequestRef), links::HeldChecks>,
    issue_states: links::IssueStates,
    /// The Sessions whose links are being changed, one change to each.
    changing: HashMap<SessionReference, (u64, LinkChange)>,
    /// The pull requests whose statuses are to be read, by the Server each is
    /// read through.
    statuses_wanted: Vec<(Outlook, Vec<PullRequestRef>)>,
    /// What an action in each Worktree is to do, as its reader set it out.
    drafts: HashMap<WorktreeAt, actions::Draft>,
    runs: HashMap<WorktreeAt, ActionRun>,
    /// The Sessions working in the Worktree the actions are open over, by
    /// title.
    busy: Vec<String>,
    /// What this machine's Server has words written for its user follow.
    writing_style: Option<&'static str>,
    /// What is said in the sheet open.
    notice: Option<WorkNotice>,
    /// What is to be said to a reader with no sheet open on what it is of.
    said: Vec<SaidElsewhere>,
}

impl PullRequestWork {
    pub fn sheet(&self) -> Option<&WorkSheet> {
        self.sheet.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// Closes whatever stands open. What is under way goes on, what was
    /// written for a git action is kept, and what comes of either is said.
    pub fn close(&mut self) {
        self.put_away_sheet();
    }

    fn put_away_sheet(&mut self) {
        self.sheet = None;
        self.notice = None;
    }

    /// Tells the work the time, which ages are worded at.
    pub fn tick(&mut self, now: SessionTimestamp) {
        self.now = now.0;
    }

    pub fn now(&self) -> SessionTimestamp {
        SessionTimestamp(self.now)
    }

    /// This machine's Server has the words it writes follow `style`.
    pub(crate) fn set_writing_style(&mut self, style: Option<&'static str>) {
        self.writing_style = style;
    }

    /// The next moment anything the sheet open says reads differently of its
    /// own accord: the only moment a Client need draw it again for that.
    pub fn changes_at(&self, links: Option<&SessionLinks>) -> Option<SessionTimestamp> {
        match &self.sheet {
            Some(WorkSheet::Links(sheet)) => {
                let counted = sheet
                    .form
                    .as_ref()
                    .and_then(|form| form.problem.as_ref())
                    .and_then(|problem| problem.resumes_at);
                links
                    .and_then(|links| self.links_change_at(links))
                    .into_iter()
                    .chain(links.and_then(|links| self.checks_due_at(links)))
                    .chain(self.countdown_at(counted))
                    .min()
            }
            Some(WorkSheet::CheckOut(sheet)) => {
                self.countdown_at(sheet.problem().and_then(|problem| problem.resumes_at))
            }
            Some(WorkSheet::Actions(_) | WorkSheet::Watches(_)) | None => None,
        }
    }

    fn countdown_at(&self, resumes: Option<SessionTimestamp>) -> Option<SessionTimestamp> {
        crate::forge_guidance::countdown_changes_at(resumes?, self.now())
    }

    pub fn notice(&self) -> Option<&WorkNotice> {
        self.notice.as_ref()
    }

    /// Says `text`, what an act just made came to, in the sheet it was made in,
    /// or to a reader with none. What an answer says is said of what it is of:
    /// in that one's sheet, or by [`Self::say_elsewhere`].
    fn say(&mut self, text: impl Into<String>, role: StatusRole) {
        let notice = WorkNotice {
            text: text.into(),
            role,
        };
        if self.sheet.is_some() {
            self.notice = Some(notice);
        } else {
            self.said.push(SaidElsewhere {
                of: None,
                text: notice.text,
            });
        }
    }

    /// Says `text` of the Session `of` to a reader who is not looking at what
    /// it is of, whatever sheet they have open.
    fn say_elsewhere(&mut self, of: Option<SessionReference>, text: impl Into<String>) {
        self.said.push(SaidElsewhere {
            of,
            text: text.into(),
        });
    }

    /// What is to be said to a reader outside any sheet, once.
    pub(crate) fn take_said(&mut self) -> Vec<SaidElsewhere> {
        std::mem::take(&mut self.said)
    }

    pub fn take_asks(&mut self) -> Vec<WorkAsk> {
        std::mem::take(&mut self.asks)
    }

    /// The pull requests shown whose statuses are to be read.
    pub(crate) fn take_statuses_wanted(&mut self) -> Vec<(Outlook, Vec<PullRequestRef>)> {
        std::mem::take(&mut self.statuses_wanted)
    }

    pub(crate) fn forget_references(&mut self) {
        if let Some(previous) = self.references.take() {
            self.pending.remove(&previous.id);
            self.asks.retain(|ask| ask.id != previous.id);
        }
    }

    pub(crate) fn reference_scope(
        &self,
        origin: &Outlook,
        workspace: &shaman_protocol::WorkspaceId,
    ) -> Option<&crate::text_binding::ReferenceScope> {
        self.references
            .as_ref()
            .filter(|search| &search.origin == origin && &search.request.workspace_id == workspace)
            .map(|s| &s.scope)
    }

    pub(crate) fn reference_completions(
        &mut self,
        origin: Outlook,
        request: shaman_protocol::ReferenceSearchRequest,
    ) -> Vec<shaman_protocol::ComposerReference> {
        // Re-reading after any answer, even a failure, must not start another search.
        if let Some(search) = &self.references
            && search.origin == origin
            && search.request == request
        {
            return search.entries.clone();
        }
        let scope = self
            .reference_scope(&origin, &request.workspace_id)
            .cloned()
            .unwrap_or_default();
        self.forget_references();
        let id = self.ask(
            &origin,
            Pending::References,
            WorkRequest::References(request.clone()),
        );
        self.references = Some(ReferenceSearch {
            origin,
            request,
            id,
            scope,
            entries: vec![],
        });
        vec![]
    }

    fn ask(&mut self, origin: &Outlook, pending: Pending, request: WorkRequest) -> u64 {
        self.asked += 1;
        self.pending.insert(self.asked, pending);
        self.asks.push(WorkAsk {
            id: self.asked,
            origin: origin.clone(),
            request,
        });
        self.asked
    }

    /// Takes in what a Server answered, `links` being what the Session whose
    /// links stand open links now. Answers the pull request a Session is to be
    /// begun on, where one was checked out for a reader waiting on it.
    pub fn take_answer(
        &mut self,
        answer: WorkAnswer,
        links: Option<&SessionLinks>,
    ) -> Option<Box<StartFromPullRequest>> {
        let WorkAnswer { id, result } = answer;
        let pending = self.pending.remove(&id)?;
        match pending {
            Pending::References => {
                if let Some(search) = &mut self.references
                    && let Ok(WorkResponse::References(results)) = result
                {
                    search.scope = crate::text_binding::ReferenceScope {
                        primary: (!results.repository.is_empty()).then_some(
                            shaman_protocol::IssueScopeRef {
                                tracker: shaman_protocol::IssueTrackerKind::GitHub,
                                host: results.host,
                                scope: results.repository,
                                site: String::new(),
                                connection_id: None,
                            },
                        ),
                        hosts: Some(results.hosts),
                    };
                    search.entries = results
                        .entries
                        .into_iter()
                        .filter(|entry| entry.matches_destination())
                        .take(shaman_protocol::MOST_REFERENCE_SUGGESTIONS)
                        .map(|mut entry| {
                            use crate::issues::plain::one_line_within;
                            entry.title = entry.title.as_deref().map(|s| one_line_within(s, 512));
                            entry.state = entry.state.as_deref().map(|s| one_line_within(s, 32));
                            entry
                        })
                        .collect();
                }
            }
            Pending::Tree(at) => self.take_tree(id, &at, result),
            Pending::Branch(origin) => {
                if let Ok(WorkResponse::BranchPullRequest(status)) = result {
                    self.take_branch_status(&origin, *status);
                }
            }
            Pending::Checks(at) => self.take_checks(id, &at, result),
            Pending::IssueStatuses(origin) => self.take_issue_statuses(&origin, result),
            Pending::LinkNamed(session) => {
                let links = links.filter(|links| links.session == session);
                self.take_link_named(id, links, result);
            }
            Pending::Watches => self.take_watches(id, result),
            Pending::WatchWorkflow(session) => self.take_workflow_watch(session, result),
            Pending::Links(session) => self.take_link_change(id, &session, result),
            Pending::Message(at) => self.take_message(id, &at, result),
            Pending::PullRequestDraft(at) => self.take_pull_request_draft(id, &at, result),
            Pending::BeginAction(at) => self.take_begun(id, &at, result),
            Pending::FollowAction(at) => {
                if self.take_followed(id, &at, result) {
                    self.pending.insert(id, Pending::FollowAction(at));
                }
            }
            Pending::CancelAction(at) => self.take_cancelled(&at, result),
            Pending::Worktrees => self.take_worktrees(id, result),
            Pending::CheckoutFound => self.take_found(id, result),
            Pending::CheckedOut {
                origin,
                number,
                session,
            } => {
                return self.take_checked_out(id, &origin, number, session, result);
            }
        }
        None
    }

    /// The run carrying out what was asked ended, and with it every answer
    /// still owed: each ask fails as one its Server never answered, so what
    /// was under way is let go of, and what was written stays.
    pub fn note_run_ended(&mut self) {
        self.asks.clear();
        for id in self.pending.keys().copied().collect::<Vec<_>>() {
            let failure = WorkFailure {
                unanswered: true,
                ..WorkFailure::said(RUN_ENDED)
            };
            self.take_answer(
                WorkAnswer {
                    id,
                    result: Err(failure),
                },
                None,
            );
        }
        // Settling one may have asked for another, which nobody carries out.
        self.asks.clear();
        self.pending.clear();
        self.forget_references();
        self.statuses_wanted.clear();
        self.forget_owed_trees();
        self.forget_owed_links();
        // Where the reader stands is read afresh once there is a run to.
        self.place = None;
    }

    /// Forgets what was read through a Server `kept` does not pick out, as one
    /// no longer paired, and closes what stood open on it.
    pub fn keep_origins(&mut self, kept: impl Fn(&Outlook) -> bool) {
        if self
            .references
            .as_ref()
            .is_some_and(|search| !kept(&search.origin))
        {
            self.forget_references();
        }
        self.trees.retain(|at, _| kept(&at.origin));
        self.branches.retain(|(origin, _, _), _| kept(origin));
        self.checks.retain(|(origin, _), _| kept(origin));
        self.issue_states.retain(|(origin, _), _| kept(origin));
        self.changing.retain(|session, _| kept(&session.origin));
        self.drafts.retain(|at, _| kept(&at.origin));
        self.runs.retain(|at, _| kept(&at.origin));
        let gone = match &self.sheet {
            Some(WorkSheet::Watches(sheet)) => !kept(&sheet.session.origin),
            Some(WorkSheet::Links(sheet)) => !kept(&sheet.session.origin),
            Some(WorkSheet::Actions(sheet)) => !kept(&sheet.place.at.origin),
            Some(WorkSheet::CheckOut(sheet)) => !kept(&sheet.from.origin),
            None => false,
        };
        if gone {
            self.put_away_sheet();
        }
    }

    /// Follows Remotes to the names they now go by. What is under way on one
    /// goes on under its number, and what was written there stays.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        fn rekey<V>(map: &mut HashMap<WorktreeAt, V>, renames: &crate::remotes::RemoteRenames) {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(mut at, held)| {
                    renames.apply_origin(&mut at.origin);
                    (at, held)
                })
                .collect();
        }
        if let Some(search) = &mut self.references {
            renames.apply_origin(&mut search.origin);
        }
        rekey(&mut self.trees, renames);
        rekey(&mut self.drafts, renames);
        rekey(&mut self.runs, renames);
        for run in self.runs.values_mut() {
            run.rename_origins(renames);
        }
        self.branches = std::mem::take(&mut self.branches)
            .into_iter()
            .map(|((mut origin, repository, branch), held)| {
                renames.apply_origin(&mut origin);
                ((origin, repository, branch), held)
            })
            .collect();
        self.checks = std::mem::take(&mut self.checks)
            .into_iter()
            .map(|((mut origin, named), held)| {
                renames.apply_origin(&mut origin);
                ((origin, named), held)
            })
            .collect();
        renames.rekey_reference_map(&mut self.changing);
        if let Some(place) = &mut self.place {
            renames.apply_origin(&mut place.at.origin);
        }
        match &mut self.sheet {
            Some(WorkSheet::Watches(sheet)) => {
                renames.apply_reference(&mut sheet.session);
            }
            Some(WorkSheet::Links(sheet)) => {
                renames.apply_reference(&mut sheet.session);
            }
            Some(WorkSheet::Actions(sheet)) => {
                renames.apply_origin(&mut sheet.place.at.origin);
            }
            Some(WorkSheet::CheckOut(sheet)) => sheet.rename_origins(renames),
            None => {}
        }
        for pending in self.pending.values_mut() {
            match pending {
                Pending::Tree(at)
                | Pending::Message(at)
                | Pending::PullRequestDraft(at)
                | Pending::BeginAction(at)
                | Pending::FollowAction(at)
                | Pending::CancelAction(at) => {
                    renames.apply_origin(&mut at.origin);
                }
                Pending::Branch(origin)
                | Pending::IssueStatuses(origin)
                | Pending::Checks((origin, _)) => {
                    renames.apply_origin(origin);
                }
                Pending::CheckedOut {
                    origin, session, ..
                } => {
                    renames.apply_origin(origin);
                    if let Some(session) = session {
                        renames.apply_reference(session);
                    }
                }
                Pending::LinkNamed(session)
                | Pending::Links(session)
                | Pending::WatchWorkflow(session) => {
                    renames.apply_reference(session);
                }
                Pending::References
                | Pending::Worktrees
                | Pending::CheckoutFound
                | Pending::Watches => {}
            }
        }
    }

    /// The field that takes what is typed, and what is in it.
    pub fn text_field(&self) -> Option<(WorkField, &str)> {
        self.link_field()
            .or_else(|| self.action_field())
            .or_else(|| self.checkout_field())
    }

    /// What is in the field that takes what is typed is now `text`, made plain
    /// as it is taken in.
    pub fn set_text(&mut self, text: String) {
        match self.text_field().map(|(field, _)| field) {
            Some(WorkField::LinkReference) => self.write_reference(text),
            Some(WorkField::CheckoutReference) => self.write_checkout_reference(text),
            Some(field) => self.write_action_text(field, text),
            None => {}
        }
    }

    /// Steps back from what the sheet stands on, and at last closes it. A git
    /// action under way is asked to stop first.
    pub fn step_back(&mut self) {
        self.notice = None;
        match &self.sheet {
            Some(WorkSheet::Links(_)) => self.step_back_from_links(),
            Some(WorkSheet::Actions(_)) => self.step_back_from_actions(),
            Some(WorkSheet::CheckOut(_) | WorkSheet::Watches(_)) => self.sheet = None,
            None => {}
        }
    }
}

/// Lets go of what `held` has beyond `most`, by `age` the oldest first.
fn evict_oldest<K: Clone + Eq + std::hash::Hash, V, A: Ord>(
    held: &mut HashMap<K, V>,
    most: usize,
    age: impl Fn(&V) -> A,
) {
    while held.len() > most {
        let Some(oldest) = held
            .iter()
            .min_by_key(|(_, value)| age(value))
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        held.remove(&oldest);
    }
}

const MINUTE: u64 = 60_000;

/// The next moment what has gone on since `since`, said to the minute, reads
/// differently after `now`.
fn duration_changes_at(since: SessionTimestamp, now: SessionTimestamp) -> SessionTimestamp {
    next_whole(since, now, MINUTE)
}

/// The next moment the [`compact_age`] of `at` reads differently after `now`.
fn age_changes_at(at: SessionTimestamp, now: SessionTimestamp) -> SessionTimestamp {
    let unit = match compact_age(at, now.0) {
        Age::Now | Age::Minutes(_) => MINUTE,
        Age::Hours(_) => 60 * MINUTE,
        Age::Days(_) => 24 * 60 * MINUTE,
    };
    next_whole(at, now, unit)
}

fn next_whole(from: SessionTimestamp, now: SessionTimestamp, unit: u64) -> SessionTimestamp {
    let elapsed = now.0.saturating_sub(from.0);
    SessionTimestamp(from.0.saturating_add((elapsed / unit + 1) * unit))
}
