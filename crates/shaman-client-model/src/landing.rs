//! Where the Landing stands, on its Origin and on each it has left, and
//! what it reads as: the Workspace a Session begun from it works in, the
//! Execution Directory and whether it can be worked in, the Worktree it is in
//! with the reading its Server's resolution carried, and a pending Worktree
//! intent. Both Clients keep it here and draw it from here, so the rules of
//! where it moves are written once:
//!
//! - A Server's resolution of where the Client works stands the Landing there
//!   ([`ClientModel::stand_landing_in`]); a location the reader chose outright
//!   also leaves a Worktree intent made elsewhere behind
//!   ([`ClientModel::adopt_landing`]).
//! - A Worktree prepared for the Provisional Session moves the Landing into
//!   it while the claim stands ([`ClientModel::take_checkout_prepared`]), and
//!   once the claim is let go of the Landing goes back where it stood unless
//!   `worktree.afterCreation` says to stay ([`ClientModel::return_landing`]).
//! - Moving the Landing finds it a Workspace to stand in on the Server it
//!   moves to ([`finding`]).
//!
//! - What a Client awaits of a Server about where to work is kept here too,
//!   with what each answer comes to ([`Resolutions`]).
//!
//! The pickers that choose where to go are still each Client's own.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use shaman_protocol::{
    AfterWorktreeCreation, ApprovalPosture, CheckoutAssociation, CheckoutSummary,
    ExecutionDirectory, ExecutionDirectoryStatus, IssueLinkRequest, Origin, PrepareCheckoutRequest,
    PrepareCheckoutResult, PromptId, ResolveWorkspaceRequest, ResolvedWorkspace,
    SessionPullRequestLink, SessionSnapshot, Workspace, WorkspaceId,
};

use crate::{
    checkouts_and_paths::{CheckoutStateReading, CheckoutsAndPaths},
    client::{ClientModel, still_resolving},
    commands::SemanticCommandId,
    entrance::Applied,
    issues::plain::one_line_within,
    pull_request_work::PullRequestLook,
    remotes::THIS_MACHINE,
    submission::{HeldSaid, LandingPlace, PreparationAttempt, Prepared, ProvisionalSession},
};

pub(crate) mod finding;
pub mod place;
mod resolving;
#[cfg(test)]
pub(crate) mod tests;

pub use finding::LandingStep;
pub(crate) use finding::is_nowhere;
use finding::nowhere;
use place::{Finding, Way};
pub use resolving::{LandingChosen, Resolutions, Resolved};

/// What the Landing says where it stands nowhere on its machine
/// ([`ClientModel::landing_stands_nowhere`]).
pub const CHOOSE_WORKSPACE: &str = "Choose a workspace to start a session";

/// What a Workspace still being found is called.
const UNKNOWN_WORKSPACE: &str = "The workspace";

/// An Execution Directory remembered for a Workspace, with whether it could
/// be worked in as its Server last said.
#[derive(Clone, Debug)]
pub struct RememberedDirectory {
    pub directory: Option<PathBuf>,
    pub status: ExecutionDirectoryStatus,
}

/// What one Origin's own Server last said about the Worktree the next Session
/// would work in there: the association it named, and the reading its
/// resolution carried for it.
#[derive(Clone, Debug, Default)]
pub struct ResolvedCheckout {
    pub association: Option<CheckoutAssociation>,
    pub reading: Option<CheckoutSummary>,
}

impl ResolvedCheckout {
    /// What `context` says of the Worktree it stands in.
    pub fn of(context: &ResolvedWorkspace) -> Self {
        Self {
            reading: context.checkout.as_ref().and_then(|checkout| {
                context
                    .checkouts
                    .iter()
                    .find(|reading| reading.association.id == checkout.id)
                    .cloned()
            }),
            association: context.checkout.clone(),
        }
    }
}

/// Where one Origin's Landing stood: enough to stand it there again.
#[derive(Clone, Debug)]
struct Stood {
    origin: Origin,
    workspace: WorkspaceId,
    remembered: RememberedDirectory,
    checkout: Option<ResolvedCheckout>,
}

/// Where the Landing stands, and where it last stood on each other Origin.
#[derive(Clone, Debug)]
pub struct Landing {
    workspace: Workspace,
    execution_directory: Option<PathBuf>,
    execution_status: ExecutionDirectoryStatus,
    new_worktree: Option<PrepareCheckoutRequest>,
    /// Where the Landing stood before it moved into the Worktree prepared for
    /// the Provisional Session, which draws its location from the Landing's.
    /// The Landing returns here once that claim is let go, unless the Setting
    /// in force then keeps it in the new Worktree; choosing a location
    /// outright forgets it.
    returns: Option<Stood>,
    /// How the Landing is finding where to stand on its machine, until it
    /// stands somewhere.
    finding: Option<Finding>,
    /// The directory a Client with none of its own to begin in opens in where
    /// nowhere was worked in, until the Landing first stands on this machine.
    opens_in: Option<PathBuf>,
    /// The directory the Client was launched in, where it was in one: where
    /// the Landing stands on this machine for want of anywhere better.
    launched_in: Option<PathBuf>,
    /// The Workspace and Execution Directory the Landing last stood in on each
    /// Origin.
    workspaces: HashMap<Origin, Workspace>,
    directories: HashMap<Origin, Option<PathBuf>>,
    /// The Execution Directory last stood in within each Workspace, on each
    /// Origin, which a Workspace chosen again resolves to.
    remembered: HashMap<(Origin, WorkspaceId), RememberedDirectory>,
    /// The Worktree the next Session would work in on each Origin, as that
    /// Server named it when it resolved a context there, with the reading that
    /// resolution carried for it. The catalog's live reading stands in front of
    /// the resolution's; keeping the resolution's is what leaves the Landing's
    /// Checkout State never blank while the catalog is still on its way. An
    /// Origin with nothing here has no Checkout State to present.
    checkouts: HashMap<Origin, ResolvedCheckout>,
    /// The one-Session Approval Posture override chosen on each Origin's
    /// Landing, sent on `CreateSessionRequest.approval_posture`. Kept across
    /// Workspace, Worktree, and subdirectory changes; cleared when the Landing
    /// moves to another machine, when the Provider changes, when the reader
    /// follows the Setting, or when the Server answers with the created
    /// Session; never persisted.
    approval_postures: HashMap<Origin, ApprovalPosture>,
    /// The Prompt the current `new_worktree` intent was last sent with, so
    /// attaching a new issue clears an already-submitted intent while keeping
    /// an unsubmitted draft selection.
    new_worktree_sent_with: Option<PromptId>,
    /// The issues the next Session begins from, linked to it as it is
    /// created: kept wherever the Landing goes until the Server answers with
    /// the Session or the reader takes them off.
    issues: Vec<IssueLinkRequest>,
    /// Whether the next Session, begun from an issue, is to begin in a new
    /// Worktree wherever the Landing comes to stand in a Repository: until
    /// the reader says where it begins.
    worktree_for_issue: bool,
    /// The Prompt the issues were last sent with: the Session it begins is
    /// the one that holds them, and any other leaves them attached.
    issues_sent_with: Option<PromptId>,
    /// The pull request the next Session is begun to work on, checked out
    /// where the Landing was stood for it, and what its reader is told of
    /// that checkout: kept as the issues are.
    pull_request: Option<Box<(SessionPullRequestLink, Option<&'static str>)>>,
    pull_request_sent_with: Option<PromptId>,
    /// What is to be said on the Landing as the reader next comes to it: what
    /// became of something asked of it while a Session was in view.
    pub(crate) unsaid: Option<String>,
}

/// The pull request the next Session begins from, as its reader sees it:
/// every word the Session is asked where they write none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LandingPullRequest {
    pub number: u64,
    pub look: PullRequestLook,
    /// Its title, plain and no longer than [`LANDING_ISSUE_TITLE_CHARS`].
    pub title: String,
    /// What its reader is told of where it is checked out, where that is not
    /// what they would take it for.
    pub note: Option<&'static str>,
}

/// The issue the next Session begins from, as its reader sees it: every word
/// the Session is asked where they write none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LandingIssue {
    /// The key its tracker shows it by: `#123`.
    pub key: String,
    /// Its title, plain and no longer than [`LANDING_ISSUE_TITLE_CHARS`].
    pub title: String,
}

/// The most of an issue's title a Landing shows, and a Session begun from it
/// with nothing written is asked.
pub const LANDING_ISSUE_TITLE_CHARS: usize = 100;
/// The most of its key.
const LANDING_ISSUE_KEY_CHARS: usize = 40;

impl Landing {
    /// A Landing standing in the directory `path` on the Client's own Server,
    /// which that Server has not resolved yet.
    pub fn at(path: PathBuf) -> Self {
        Self {
            workspace: Workspace::directory(path.clone()),
            execution_directory: Some(path.clone()),
            execution_status: ExecutionDirectoryStatus::Available,
            new_worktree: None,
            returns: None,
            finding: None,
            opens_in: None,
            launched_in: None,
            workspaces: HashMap::from([(Origin::Local, Workspace::directory(path.clone()))]),
            directories: HashMap::from([(Origin::Local, Some(path))]),
            remembered: HashMap::new(),
            checkouts: HashMap::new(),
            approval_postures: HashMap::new(),
            new_worktree_sent_with: None,
            issues: Vec::new(),
            worktree_for_issue: false,
            issues_sent_with: None,
            pull_request: None,
            pull_request_sent_with: None,
            unsaid: None,
        }
    }

    /// The issues the next Session begins from.
    pub fn issues(&self) -> &[IssueLinkRequest] {
        &self.issues
    }

    /// Has the next Session begin from the issue `link` names, and from no
    /// other, intending a new Worktree where `intend_new_worktree` asks for
    /// one and keeping any unsubmitted pending Worktree intent already on the
    /// Landing.
    pub(crate) fn attach_issue(&mut self, link: IssueLinkRequest, intend_new_worktree: bool) {
        if self.new_worktree_sent_with.is_some() {
            self.new_worktree = None;
            self.new_worktree_sent_with = None;
        }
        self.issues = vec![link];
        self.issues_sent_with = None;
        self.worktree_for_issue = intend_new_worktree;
    }

    /// Has the next Session begin to work on the pull request `link` names,
    /// and on no other, where it is checked out: a Worktree intended for what
    /// was begun before is not where that is.
    pub(crate) fn attach_pull_request(
        &mut self,
        link: SessionPullRequestLink,
        note: Option<&'static str>,
    ) {
        self.pull_request = Some(Box::new((link, note)));
        self.pull_request_sent_with = None;
        self.set_new_worktree(None);
    }

    /// The pull requests the next Session is linked to as it is created.
    pub fn pull_requests(&self) -> Vec<SessionPullRequestLink> {
        self.pull_request
            .iter()
            .map(|attached| attached.0.clone())
            .collect()
    }

    /// Has the next Session begin to work on no pull request. Where it begins
    /// stands.
    pub fn detach_pull_request(&mut self) {
        self.pull_request = None;
        self.pull_request_sent_with = None;
    }

    /// The pull request the next Session begins from, as it is to be shown.
    pub fn pull_request(&self) -> Option<LandingPullRequest> {
        let (link, note) = self.pull_request.as_deref()?;
        let snapshot = link.snapshot.as_ref();
        Some(LandingPullRequest {
            number: link.pull_request.number,
            look: PullRequestLook::of(snapshot),
            title: one_line_within(
                snapshot.map_or("", |snapshot| &snapshot.title),
                LANDING_ISSUE_TITLE_CHARS,
            ),
            note: *note,
        })
    }

    /// Notes that what the next Session begins from was sent with the Prompt
    /// `prompt_id`, in `instead` of one it stands in for where it does.
    pub(crate) fn sent_with(&mut self, prompt_id: PromptId, instead: Option<PromptId>) {
        if self.new_worktree.is_some()
            && (instead.is_none() || self.new_worktree_sent_with == instead)
        {
            self.new_worktree_sent_with = Some(prompt_id);
        }
        for sent in [&mut self.issues_sent_with, &mut self.pull_request_sent_with] {
            if instead.is_none() || *sent == instead {
                *sent = Some(prompt_id);
            }
        }
    }

    /// The Server made the Session `session`: what the Landing was to begin
    /// it from is spent, the Worktree intent with it, but not an issue
    /// attached since for the Session after.
    pub(crate) fn spend_beginning(&mut self, session: &SessionSnapshot) {
        let sent = |with: Option<PromptId>| {
            with.is_some_and(|sent| session.prompts.iter().any(|prompt| prompt.id == sent))
        };
        if self.issues.is_empty() || sent(self.issues_sent_with) {
            self.set_new_worktree(None);
            self.detach_issues();
        }
        if sent(self.pull_request_sent_with) {
            self.detach_pull_request();
        }
    }

    /// Has the next Session begin from no issue. Where it begins stands.
    pub fn detach_issues(&mut self) {
        self.issues.clear();
        self.issues_sent_with = None;
        self.worktree_for_issue = false;
    }

    /// The issue the next Session begins from, as it is to be shown.
    pub fn issue(&self) -> Option<LandingIssue> {
        let issue = self.issues.first()?;
        let key = issue
            .display_key
            .as_deref()
            .map(|key| one_line_within(key, LANDING_ISSUE_KEY_CHARS))
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| one_line_within(&issue.issue.key, LANDING_ISSUE_KEY_CHARS));
        let title = one_line_within(
            issue.title.as_deref().unwrap_or_default(),
            LANDING_ISSUE_TITLE_CHARS,
        );
        Some(LandingIssue { key, title })
    }

    /// What a Session begun from a pull request, an issue or both is asked
    /// where the reader writes nothing: "Work on #123: The menu wobbles", or
    /// "Work on PR #142: Steady the menu", in the very words
    /// [`Self::pull_request`] and [`Self::issue`] have each shown by.
    pub fn beginning_prompt(&self) -> Option<String> {
        let named = |name: String, title: String| {
            if title.is_empty() {
                name
            } else {
                format!("{name}: {title}")
            }
        };
        let pull_request = self
            .pull_request()
            .map(|pull_request| named(format!("PR #{}", pull_request.number), pull_request.title));
        let issue = self.issue().map(|issue| named(issue.key, issue.title));
        match (pull_request, issue) {
            (Some(pull_request), Some(issue)) => {
                Some(format!("Work on {pull_request}, for {issue}"))
            }
            (Some(one), None) | (None, Some(one)) => Some(format!("Work on {one}")),
            (None, None) => None,
        }
    }

    /// Whether the next Session begins from anything attached to the Landing.
    pub fn has_beginning(&self) -> bool {
        !self.issues.is_empty() || self.pull_request.is_some()
    }

    /// The Workspace a Session begun here works in.
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// The Workspace, to take its Icon or Description as they change.
    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspace
    }

    /// The Execution Directory a Session begun here begins in, where the
    /// Landing names one.
    pub fn execution_directory(&self) -> Option<&Path> {
        self.execution_directory.as_deref()
    }

    /// Whether that directory can be worked in, as its Server last said.
    pub fn execution_status(&self) -> &ExecutionDirectoryStatus {
        &self.execution_status
    }

    /// The Worktree the Landing intends a Session to begin in, where it
    /// intends one.
    pub fn new_worktree(&self) -> Option<&PrepareCheckoutRequest> {
        self.new_worktree.as_ref()
    }

    /// Intends the next Session to begin in a Worktree made as `intent` asks,
    /// or no longer does.
    pub fn set_new_worktree(&mut self, intent: Option<PrepareCheckoutRequest>) {
        self.worktree_for_issue &= intent.is_some();
        self.new_worktree = intent;
        self.new_worktree_sent_with = None;
    }

    /// Gives up the Worktree intent, answering it where there was one.
    pub fn take_new_worktree(&mut self) -> Option<PrepareCheckoutRequest> {
        self.worktree_for_issue = false;
        self.new_worktree_sent_with = None;
        self.new_worktree.take()
    }

    /// Whether a Session begun here begins in a new Worktree, one still to be
    /// intended for the issue it begins from included.
    pub(crate) fn wants_new_worktree(&self) -> bool {
        self.new_worktree.is_some()
            || (self.worktree_for_issue && self.workspace.repository.is_some())
    }

    /// The one-Session Approval Posture override chosen on `origin`'s Landing,
    /// or `None` when the next Session follows its Provider's Setting.
    pub fn approval_posture(&self, origin: &Origin) -> Option<ApprovalPosture> {
        self.approval_postures.get(origin).cloned()
    }

    /// Sets or clears the one-Session Approval Posture override for `origin`'s
    /// Landing.
    pub fn set_approval_posture(&mut self, origin: &Origin, posture: Option<ApprovalPosture>) {
        match posture {
            Some(posture) => {
                self.approval_postures.insert(origin.clone(), posture);
            }
            None => {
                self.approval_postures.remove(origin);
            }
        }
    }

    /// Clears any one-Session Approval Posture override held on `origin`'s
    /// Landing (for example when the Server answers with the created Session or
    /// when the Landing's Provider changes).
    pub fn clear_approval_posture(&mut self, origin: &Origin) {
        self.approval_postures.remove(origin);
    }

    /// The directory a Session begun here would begin in: the Execution
    /// Directory, or the Workspace's own where it names none.
    pub fn source_directory(&self) -> PathBuf {
        self.execution_directory
            .clone()
            .unwrap_or_else(|| self.workspace.path.clone())
    }

    /// Where the Landing stands, as the model is handed it for a Prompt
    /// submitted from it, where it waits for what `held` says.
    pub fn place(&self, held: Option<String>) -> LandingPlace {
        LandingPlace {
            execution_directory: self.execution_directory.clone(),
            execution_status: self.execution_status.clone(),
            new_worktree: self.new_worktree.clone(),
            held,
        }
    }

    /// The Execution Directory remembered for `workspace` on `origin`.
    pub fn remembered(
        &self,
        origin: &Origin,
        workspace: &WorkspaceId,
    ) -> Option<&RememberedDirectory> {
        self.remembered.get(&(origin.clone(), workspace.clone()))
    }

    /// What `origin`'s Server last said of the Worktree the Landing stands in
    /// there.
    pub fn resolved_checkout(&self, origin: &Origin) -> Option<&ResolvedCheckout> {
        self.checkouts.get(origin)
    }

    /// Whether a Client with no directory of its own is finding where to open,
    /// the reader having chosen nowhere since.
    pub fn is_opening(&self) -> bool {
        self.opens_in.is_some()
            && self
                .finding
                .as_ref()
                .is_some_and(|finding| finding.is_by(&Way::Home))
    }

    /// The Checkout State of the Worktree the Landing stands in on `origin`:
    /// the catalog's live reading in `known`, in front of the one its
    /// resolution carried.
    pub fn checkout_state<'a>(
        &'a self,
        known: &'a CheckoutsAndPaths,
        origin: &Origin,
    ) -> Option<&'a CheckoutSummary> {
        let resolved = self.checkouts.get(origin)?;
        let association = resolved.association.as_ref()?;
        known
            .checkout_state(origin, &association.id)
            .or(resolved.reading.as_ref())
    }

    /// The subdirectory of its Worktree the Landing stands in on `origin`, in
    /// that Server's own syntax, while it stands in one.
    pub fn subdirectory(&self, known: &CheckoutsAndPaths, origin: &Origin) -> Option<String> {
        let path = self.execution_directory.as_deref()?;
        let root = &self.checkouts.get(origin)?.association.as_ref()?.root;
        known.paths_for(origin)?.subdirectory(path, root)
    }

    /// Where the Directory Browser is rooted as it opens on `origin`'s Server,
    /// the Landing standing on `current`: the directory the Landing
    /// would begin a Session in there, or its user's home where the Landing
    /// stands nowhere.
    pub fn browse_root(&self, current: &Origin, origin: &Origin) -> PathBuf {
        if origin == current {
            if is_nowhere(&self.workspace) {
                return PathBuf::from("~");
            }
            return self.source_directory();
        }
        self.directories
            .get(origin)
            .cloned()
            .flatten()
            .or_else(|| {
                self.workspaces
                    .get(origin)
                    .map(|workspace| workspace.path.clone())
            })
            .unwrap_or_default()
    }

    /// What resolving where the Landing stands on `origin` asks of its Server:
    /// the Workspace and the directory remembered in it, where it remembers
    /// one; otherwise the directory the Landing stands in.
    pub fn current_request(&self, origin: &Origin) -> ResolveWorkspaceRequest {
        let known = self
            .remembered
            .contains_key(&(origin.clone(), self.workspace.id.clone()));
        ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: known
                .then(|| self.execution_directory.clone())
                .flatten()
                .map(|path| ExecutionDirectory { path }),
            workspace_id: known.then(|| self.workspace.id.clone()),
            base: None,
            path: if known {
                self.workspace.path.clone()
            } else {
                self.source_directory()
            },
        }
    }

    /// What a Workspace chosen on `origin`'s Server resolves as: the Landing's
    /// last Execution Directory there, or else its main Worktree.
    pub fn workspace_request(
        &self,
        origin: &Origin,
        workspace: &Workspace,
    ) -> ResolveWorkspaceRequest {
        ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: self
                .remembered(origin, &workspace.id)
                .and_then(|remembered| remembered.directory.clone())
                .map(|path| ExecutionDirectory { path }),
            workspace_id: Some(workspace.id.clone()),
            base: None,
            path: workspace.path.clone(),
        }
    }

    /// Whether standing in `context` leaves a Worktree intent behind: it was
    /// made for another Workspace or directory than `context` names.
    pub fn leaves_intent(&self, context: &ResolvedWorkspace) -> bool {
        self.new_worktree.is_some()
            && (self.workspace.id != context.workspace.id
                || self.execution_directory.as_ref()
                    != context
                        .execution_directory
                        .as_ref()
                        .map(|directory| &directory.path))
    }

    /// Stands the Landing in `context` on `origin`, as its Server resolved it,
    /// remembering it there; a Worktree intent stands.
    pub fn stand_in(&mut self, origin: &Origin, context: ResolvedWorkspace) {
        self.finding = None;
        if *origin == Origin::Local {
            self.opens_in = None;
        }
        self.execution_status = context.execution_status.clone();
        self.checkouts
            .insert(origin.clone(), ResolvedCheckout::of(&context));
        self.remembered.insert(
            (origin.clone(), context.workspace.id.clone()),
            RememberedDirectory {
                directory: context
                    .execution_directory
                    .as_ref()
                    .map(|directory| directory.path.clone()),
                status: context.execution_status.clone(),
            },
        );
        self.execution_directory = context.execution_directory.map(|directory| directory.path);
        self.workspace = context.workspace.clone();
        self.workspaces.insert(origin.clone(), context.workspace);
        self.directories
            .insert(origin.clone(), self.execution_directory.clone());
    }

    /// Where the Landing stands on `origin`, enough to stand it there again.
    fn stood(&self, origin: &Origin) -> Stood {
        Stood {
            origin: origin.clone(),
            workspace: self.workspace.id.clone(),
            remembered: RememberedDirectory {
                directory: self.execution_directory.clone(),
                status: self.execution_status.clone(),
            },
            checkout: self.checkouts.get(origin).cloned(),
        }
    }

    /// Remembers where the Landing stands on `origin` to return to, unless it
    /// already remembers somewhere.
    fn remember_return(&mut self, origin: &Origin) {
        if self.returns.is_none() {
            self.returns = Some(self.stood(origin));
        }
    }

    /// Forgets where the Landing would return to: the reader chose a location
    /// outright.
    pub fn forget_return(&mut self) {
        self.returns = None;
    }

    /// Stands the Landing back where it was before it moved into a Worktree
    /// prepared for a claim now let go, the Landing standing on `current`,
    /// unless it `stays` in new Worktrees, and remembers that location for its
    /// Workspace, so every way back to the Landing begins there. An Origin
    /// turned meanwhile has its own Landing left as it is, and the one the
    /// claim was made on is put back for the reader's return. Answers whether
    /// the Landing in view moved.
    pub fn return_to(&mut self, current: &Origin, stays: bool) -> bool {
        let Some(stood) = self.returns.take() else {
            return false;
        };
        if stays {
            return false;
        }
        self.directories
            .insert(stood.origin.clone(), stood.remembered.directory.clone());
        match stood.checkout {
            Some(checkout) => {
                self.checkouts.insert(stood.origin.clone(), checkout);
            }
            None => {
                self.checkouts.remove(&stood.origin);
            }
        }
        let moved = *current == stood.origin && self.workspace.id == stood.workspace;
        if moved {
            self.execution_directory = stood.remembered.directory.clone();
            self.execution_status = stood.remembered.status.clone();
        }
        self.remembered
            .insert((stood.origin, stood.workspace), stood.remembered);
        moved
    }

    /// Has the Landing find where on `origin` it stands, by `way`: where it
    /// last stood there meanwhile, where nobody chose for it to be there, and
    /// nowhere otherwise.
    pub(crate) fn stand_on(&mut self, origin: &Origin, way: Way) {
        let stood = self
            .workspaces
            .get(origin)
            .filter(|_| way == Way::Home)
            .cloned();
        self.execution_directory = stood
            .as_ref()
            .and_then(|_| self.directories.get(origin).cloned().flatten());
        self.workspace = stood.unwrap_or_else(nowhere);
        self.execution_status = self
            .remembered(origin, &self.workspace.id)
            .map_or(ExecutionDirectoryStatus::Available, |remembered| {
                remembered.status.clone()
            });
        self.finding = Some(Finding::new(way));
    }

    /// Stands it nowhere, nothing having been found where it is.
    fn leave_where_it_stood(&mut self) {
        self.workspace = nowhere();
        self.execution_directory = None;
        self.execution_status = ExecutionDirectoryStatus::Available;
    }

    /// Has a Landing yet to stand anywhere find where from the start, what its
    /// Server said until now standing no longer.
    pub(crate) fn find_again(&mut self) {
        if let Some(finding) = &mut self.finding {
            finding.begin_again();
        }
    }

    /// Forgets everything remembered of `origin`, whose Pairing ended.
    pub fn forget(&mut self, origin: &Origin) {
        self.workspaces.remove(origin);
        self.directories.remove(origin);
        self.checkouts.remove(origin);
        self.approval_postures.remove(origin);
        self.remembered
            .retain(|(stood_on, _), _| stood_on != origin);
    }

    /// Re-keys every per-Origin Landing memory in one atomic pass when Remotes
    /// are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        if let Some(stood) = &mut self.returns {
            renames.apply_origin(&mut stood.origin);
        }
        renames.rekey_origin_map(&mut self.workspaces);
        renames.rekey_origin_map(&mut self.directories);
        renames.rekey_origin_map(&mut self.checkouts);
        renames.rekey_origin_map(&mut self.approval_postures);
        self.remembered = std::mem::take(&mut self.remembered)
            .into_iter()
            .map(|((mut origin, workspace), remembered)| {
                renames.apply_origin(&mut origin);
                ((origin, workspace), remembered)
            })
            .collect();
    }

    /// Marks every location within the Worktree at `root`, of `workspace` on
    /// `origin`, as `status` says: it was removed.
    pub fn mark_removed(
        &mut self,
        current: &Origin,
        origin: &Origin,
        workspace: &WorkspaceId,
        root: &Path,
        status: &ExecutionDirectoryStatus,
    ) {
        let within = |directory: &Option<PathBuf>| {
            directory
                .as_ref()
                .is_some_and(|path| path.starts_with(root))
        };
        if current == origin && self.workspace.id == *workspace && within(&self.execution_directory)
        {
            self.execution_status = status.clone();
        }
        if let Some(remembered) = self
            .remembered
            .get_mut(&(origin.clone(), workspace.clone()))
            && within(&remembered.directory)
        {
            remembered.status = status.clone();
        }
        if let Some(stood) = &mut self.returns
            && stood.workspace == *workspace
            && within(&stood.remembered.directory)
        {
            stood.remembered.status = status.clone();
        }
    }
}

/// What put the Landing in a Workspace whose Server is asked to resolve it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LandedBy {
    /// The reader chose it as where to begin, which is remembered.
    Choice,
    /// It is where the issue or pull request the reader begins from belongs,
    /// or what they picked for one that belongs nowhere, which is not.
    Beginning,
}

/// One reading of the line beneath the Landing's composer, in the order the
/// Landing says them, which each Client draws in its own hand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LandingReading<'a> {
    /// The machine the Landing stands on: this one, or a Remote.
    Machine { origin: &'a Origin, label: String },
    /// The Workspace, by its presented root: the one the Landing stands in,
    /// or the one chosen while its Server resolves it.
    Workspace {
        workspace: &'a Workspace,
        label: String,
    },
    /// The Landing waits on its Server to say where it stands: in the
    /// Workspace chosen, or in one yet to be found.
    Resolving,
    /// The Execution Directory cannot be worked in.
    Unavailable,
    /// The Worktree's Checkout State, as a Sidebar row draws it.
    Checkout(CheckoutStateReading<'a>),
    /// The subdirectory of the Worktree the Landing stands in.
    Subdirectory(String),
    /// A Worktree to be made as the next Prompt is submitted.
    WorktreeIntent,
    /// Nowhere to begin a Session yet.
    ChooseWorkingCopy,
    /// Nowhere to begin a Session until one of the Workspaces its Remote
    /// lists is chosen ([`ClientModel::landing_stands_nowhere`]).
    ChooseWorkspace,
}

impl LandingReading<'_> {
    /// What a press on the reading opens, where it is a way in: the machine
    /// into `/connect`, the Workspace and the want of one into the Workspace
    /// Picker, a Checkout State read and a pending Worktree intent into the
    /// Worktree Selector, and the subdirectory into the Directory Browser. The
    /// rest are not choices.
    pub fn press(&self) -> Option<SemanticCommandId> {
        match self {
            Self::Machine { .. } => Some(SemanticCommandId::ConnectOpen),
            Self::Workspace { .. } | Self::ChooseWorkspace => {
                Some(SemanticCommandId::WorkspaceList)
            }
            Self::Checkout(reading) => reading
                .revision
                .is_some()
                .then_some(SemanticCommandId::WorktreeList),
            Self::Subdirectory(_) => Some(SemanticCommandId::WorkspaceBrowse),
            Self::WorktreeIntent => Some(SemanticCommandId::WorktreeList),
            Self::Resolving | Self::Unavailable | Self::ChooseWorkingCopy => None,
        }
    }
}

impl ClientModel {
    /// Where the Landing stands.
    pub fn landing(&self) -> &Landing {
        &self.landing
    }

    /// Where the Landing stands, to move it.
    pub fn landing_mut(&mut self) -> &mut Landing {
        &mut self.landing
    }

    /// Where the Landing stands, as the model is handed it for a Prompt
    /// submitted from it.
    pub fn landing_place(&self) -> LandingPlace {
        self.landing.place(self.why_the_landing_waits())
    }

    /// What a Prompt submitted from the Landing would wait for, as its reader
    /// is told it: a Workspace its Server has yet to resolve, by the name they
    /// know it by, or one still being found; or its Agent
    /// ([`Self::why_the_agent_waits`]).
    fn why_the_landing_waits(&self) -> Option<String> {
        if let Some(workspace) = self.resolving_workspace() {
            return Some(still_resolving(
                &self
                    .checkouts_and_paths()
                    .workspace_name(self.landing_origin(), &workspace.path),
            ));
        }
        if self.landing_is_being_found() {
            return Some(
                self.why_it_cannot_be_found()
                    .unwrap_or_else(|| still_resolving(UNKNOWN_WORKSPACE)),
            );
        }
        self.why_the_agent_waits()
    }

    /// Keeps what the composer line says of the Landing's waiting true: gone
    /// once it no longer waits, and what it waits for next where a Prompt does.
    pub(crate) fn follow_what_the_landing_waits_for(&mut self) {
        let Some(told) = self.submissions.held_said() else {
            return;
        };
        let waits = self.why_the_landing_waits();
        if waits.as_deref() == self.submissions.composer_line() {
            return;
        }
        match waits {
            Some(waits) if told == HeldSaid::Submitting => self.submissions.say_held(told, waits),
            _ => self.clear_composer_line(),
        }
    }

    /// Whether the Landing goes on standing in a Worktree created for the
    /// Session begun from it, rather than returning to where it stood.
    pub fn landing_stays_in_new_worktrees(&self) -> bool {
        self.settings().worktree.after_creation == AfterWorktreeCreation::Stay
    }

    /// Stands the Landing in `context`, as the Landing's Server resolved it; a
    /// Worktree intent stands, as following a Session that Moved is not the
    /// reader choosing anywhere to work.
    pub fn stand_landing_in(&mut self, context: ResolvedWorkspace) {
        let origin = self.landing_origin().clone();
        self.landing.stand_in(&origin, context);
        self.workspace_picker
            .adopt_workspace(self.landing.workspace().clone());
    }

    /// Stands the Landing in `context`, which the reader chose or the Client
    /// launched in: a Worktree intent made for anywhere else is left behind,
    /// which gives back the Prompt waiting on its preparation and lets go of
    /// its claim, the Landing first going back where that claim moved it
    /// from. Answers the claim let go of.
    ///
    /// What a reader who tried to begin sooner was told holds no longer.
    pub fn adopt_landing(&mut self, context: ResolvedWorkspace) -> Option<ProvisionalSession> {
        if self.composer_line() == Some(CHOOSE_WORKSPACE) {
            self.clear_composer_line();
        }
        let released = if self.landing.leaves_intent(&context) {
            // Moving within the Workspace is choosing where in it to work;
            // moving to another leaves what was wanted to be had there.
            if self.landing.workspace.id == context.workspace.id {
                self.landing.worktree_for_issue = false;
            }
            self.landing.new_worktree = None;
            self.landing.new_worktree_sent_with = None;
            let released = self.leave_worktree_intent();
            if released.is_some() {
                self.return_landing();
            }
            released
        } else {
            None
        };
        self.stand_landing_in(context);
        self.follow_what_the_landing_waits_for();
        self.intend_worktree_for_issue();
        released
    }

    /// Intends a new Worktree for the Session to begin from an issue, where
    /// one is wanted and the Landing stands in a Repository to make it in.
    /// One wanted before the Landing stands anywhere known waits for it.
    pub(crate) fn intend_worktree_for_issue(&mut self) {
        let landing = &self.landing;
        if !landing.worktree_for_issue
            || landing.new_worktree.is_some()
            || landing.workspace.repository.is_none()
        {
            return;
        }
        let Some(provider) = self.worktree_provider() else {
            return;
        };
        self.landing.new_worktree = Some(PrepareCheckoutRequest {
            id: Default::default(),
            source: ExecutionDirectory {
                path: self.landing.source_directory(),
            },
            prompt: Default::default(),
            provider,
            intended_session: None,
        });
    }

    /// Stands the Landing back where it was before it moved into a Worktree
    /// prepared for a claim now let go, as `worktree.afterCreation` says.
    /// Answers whether the Landing in view moved.
    pub fn return_landing(&mut self) -> bool {
        let stays = self.landing_stays_in_new_worktrees();
        let origin = self.landing_origin().clone();
        self.landing.return_to(&origin, stays)
    }

    /// The Worktree the preparation `attempt` for `prompt_id` asked for, as
    /// its Server answered, where it is the one the Prompt on its way awaits
    /// and the Landing intends: the Landing moves into it while the claim
    /// stands, or where it stays in new Worktrees, remembering where it stood
    /// to return to; the intent is kept, its source the Worktree made where
    /// one was; and the Session is asked for there, or the claim refused with
    /// the Server's reason. `None` where it answers nothing awaited.
    pub fn take_checkout_prepared(
        &mut self,
        attempt: PreparationAttempt,
        prompt_id: shaman_protocol::PromptId,
        result: PrepareCheckoutResult,
    ) -> Option<Applied> {
        if !self.awaits_preparation(attempt, prompt_id)
            || self
                .landing
                .new_worktree
                .as_ref()
                .is_none_or(|intent| intent.id != result.preparation.id)
        {
            return None;
        }
        if let Some(location) = result.location {
            // The claim draws its location from the Landing's, so the Landing
            // moves into the Worktree for as long as the claim stands. A
            // reader who has already left it is on a Landing the new Worktree
            // moves only if they keep to it.
            let claimed = self.provisional().is_some();
            let origin = self.landing_origin().clone();
            if claimed {
                self.landing.remember_return(&origin);
            }
            if claimed || self.landing_stays_in_new_worktrees() {
                self.landing.stand_in(&origin, location);
            }
        }
        if result.preparation.checkout_created
            && let Some(intent) = &mut self.landing.new_worktree
        {
            intent.source = result.preparation.destination.clone();
        }
        Some(
            self.apply(crate::entrance::ClientEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                prepared: Prepared {
                    id: result.preparation.id,
                    destination: result.preparation.destination,
                    ready: result.preparation.ready,
                },
                error: result.error,
            })
            .unwrap_or_default(),
        )
    }

    /// Whether the Landing says which machine it stands on: while there is
    /// another to choose, and whenever it stands on a Remote.
    pub fn landing_says_its_machine(&self) -> bool {
        *self.landing_origin() != Origin::Local || self.remotes().offers_machines()
    }

    /// The readings beneath the Landing's composer, in order: the machine the
    /// Landing stands on, where it says so
    /// ([`Self::landing_says_its_machine`]), then the Workspace by its
    /// presented root, or the way to choose one where the Landing stands
    /// nowhere. While its Server has yet to resolve the Workspace chosen, they
    /// name it alone, and while one is still being found they name none:
    /// that it is, or nothing where that Server is out of reach, which is said
    /// elsewhere.
    /// Otherwise they go on: `unavailable` where the Execution Directory cannot
    /// be worked in; the Worktree's Checkout State, where it has one; the
    /// subdirectory, while the Landing stands in one; and a pending Worktree
    /// intent, said only where there is a Repository to make it in and until it
    /// has been carried out. With no directory to begin in, the intent, or the
    /// way to choose a working copy.
    pub fn landing_readings(&self) -> Vec<LandingReading<'_>> {
        let origin = self.landing_origin();
        let known = self.checkouts_and_paths();
        let label = |workspace: &Workspace| {
            known.paths_for(origin).map_or_else(
                || workspace.path.to_string_lossy().into_owned(),
                |paths| paths.label(&workspace.path),
            )
        };
        let mut readings = Vec::new();
        if self.landing_says_its_machine() {
            readings.push(LandingReading::Machine {
                origin,
                label: origin
                    .remote_name()
                    .map_or_else(|| THIS_MACHINE.to_owned(), |name| format!("On {name}")),
            });
        }
        if let Some(workspace) = self.resolving_workspace() {
            readings.push(LandingReading::Workspace {
                workspace,
                label: label(workspace),
            });
            readings.push(LandingReading::Resolving);
            return readings;
        }
        if self.landing_stands_nowhere() {
            readings.push(LandingReading::ChooseWorkspace);
            return readings;
        }
        if self.landing_is_being_found() {
            if self.landing_server_answers() {
                readings.push(LandingReading::Resolving);
            }
            return readings;
        }
        let landing = &self.landing;
        readings.push(LandingReading::Workspace {
            workspace: &landing.workspace,
            label: label(&landing.workspace),
        });
        let Some(directory) = landing.execution_directory() else {
            readings.push(if landing.new_worktree.is_some() {
                LandingReading::WorktreeIntent
            } else {
                LandingReading::ChooseWorkingCopy
            });
            return readings;
        };
        if matches!(
            landing.execution_status,
            ExecutionDirectoryStatus::Unavailable { .. }
        ) {
            readings.push(LandingReading::Unavailable);
        }
        if let Some(reading) = landing
            .checkout_state(known, origin)
            .and_then(CheckoutStateReading::of)
        {
            readings.push(LandingReading::Checkout(reading));
        }
        if let Some(subdirectory) = landing.subdirectory(known, origin) {
            readings.push(LandingReading::Subdirectory(subdirectory));
        }
        if landing.new_worktree.is_some()
            && landing.workspace.repository.is_some()
            && !self.intent_already_prepared(Some(directory))
        {
            readings.push(LandingReading::WorktreeIntent);
        }
        readings
    }
}
