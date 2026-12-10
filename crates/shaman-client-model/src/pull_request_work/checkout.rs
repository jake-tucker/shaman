//! Checking a pull request out to work on: which one, found from what a
//! reader wrote; where it goes; and the Landing a Session is then begun from.

use std::path::PathBuf;

use shaman_protocol::{
    CheckoutKind, CheckoutPullRequestRequest, CheckoutRevision, CheckoutSummary,
    ExecutionDirectory, Outlook, PullRequestCheckout, PullRequestCheckoutMode, PullRequestRef,
    ResolvePullRequestRequest, ResolveWorkspaceRequest, ResolvedPullRequest,
    SessionPullRequestLink, SessionReference, Workspace,
};

use super::{
    Pending, PullRequestLook, PullRequestWork, WorkFailure, WorkField, WorkRequest, WorkResponse,
    WorkSheet, Workplace,
};
use crate::{
    forge_guidance::Guidance, issues::plain, pull_request_statuses::checks_words,
    status::StatusRole,
};

/// What checking one out is called.
pub const CHECK_OUT_PULL_REQUEST: &str = "Check out pull request";
/// What its field shows while nothing is written in it.
pub const REFERENCE_PLACEHOLDER: &str = "#159, a pull request's URL or gh pr checkout 159";

/// Where a pull request may be checked out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckoutDestination {
    /// The Worktree that has its branch already, which is the one a checkout
    /// into a Worktree uses wherever there is one.
    ReuseWorktree,
    NewWorktree,
    /// The Worktree the reader stands in, its branch switched.
    Local,
}

impl CheckoutDestination {
    const fn mode(self) -> PullRequestCheckoutMode {
        match self {
            Self::ReuseWorktree | Self::NewWorktree => PullRequestCheckoutMode::Worktree,
            Self::Local => PullRequestCheckoutMode::Local,
        }
    }
}

/// Where a pull request is being checked out from: a directory in its
/// Repository, and the Worktree that is, where it is known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckoutFrom {
    pub origin: Outlook,
    pub directory: PathBuf,
    pub place: Option<Workplace>,
}

/// A pull request being found and checked out.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckoutSheet {
    pub from: CheckoutFrom,
    reference: String,
    /// The ask finding what is written, which changing it lets go of.
    finding: Option<u64>,
    found: Option<Box<ResolvedPullRequest>>,
    /// The Repository's Worktrees, where its Server has said, and the ask for
    /// them.
    worktrees: Vec<CheckoutSummary>,
    listing: Option<u64>,
    /// Where it goes, where the reader has said.
    destination: Option<CheckoutDestination>,
    checking_out: Option<u64>,
    problem: Option<Box<Guidance>>,
}

/// One destination, as a Client offers it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DestinationRow {
    pub destination: CheckoutDestination,
    pub label: String,
    /// What its reader is told before choosing it.
    pub caution: Option<&'static str>,
    pub chosen: bool,
}

/// What pushing from a pull request's branch comes to, where its head is in a
/// fork.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForkReading {
    /// The fork, as `owner/name`, where it still stands.
    pub repository: Option<String>,
    /// Whether its author lets this repository's maintainers push to it.
    pub pushable: bool,
}

impl ForkReading {
    /// What its reader is told of it.
    pub fn words(&self) -> String {
        let fork = self.repository.as_deref().unwrap_or("a deleted fork");
        if self.pushable {
            format!("From {fork} · maintainers may push to its branch")
        } else {
            format!("From {fork} · read-only: you can't push to its branch")
        }
    }
}

/// The pull request found, as a Client shows it. Everything here is plain and
/// on one line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FoundPullRequest {
    pub pull_request: PullRequestRef,
    pub look: PullRequestLook,
    pub title: String,
    pub head: String,
    pub base: String,
    pub author: Option<String>,
    pub checks: Option<(&'static str, StatusRole)>,
    pub fork: Option<ForkReading>,
}

/// What a Landing begins a Session from, a pull request having been checked
/// out for it.
#[derive(Clone, Debug, PartialEq)]
pub struct StartFromPullRequest {
    /// The Server it is checked out on.
    pub origin: Outlook,
    pub directory: ExecutionDirectory,
    pub link: SessionPullRequestLink,
    /// What its reader is told of the branch it is on, where pushing or
    /// where it stands is not what they would take it for.
    pub note: Option<&'static str>,
}

/// Where a Landing is to stand for a pull request checked out: on the Server of
/// `origin`, which the Client turns to first where it is turned to another, in
/// the directory `request` resolves there, known as `workspace` until it has.
#[derive(Clone, Debug, PartialEq)]
pub struct LandInCheckout {
    pub origin: Outlook,
    pub workspace: Workspace,
    pub request: ResolveWorkspaceRequest,
}

impl StartFromPullRequest {
    fn of(origin: Outlook, checked: PullRequestCheckout) -> Self {
        Self {
            origin,
            directory: checked.execution_directory,
            link: checked.link,
            note: match (checked.is_on_pr_head, checked.pushable) {
                (true, true) => None,
                (true, false) => Some("Read-only: pushes don't reach this pull request"),
                (false, true) => {
                    Some("Local changes keep this worktree from the pull request's latest commit")
                }
                (false, false) => Some(
                    "Local changes keep this worktree from its latest commit, and pushes don't \
                     reach it",
                ),
            },
        }
    }
}

impl PullRequestWork {
    /// Opens the finding of a pull request to check out `from` a Repository,
    /// beginning with `reference` where one is named already.
    pub fn open_checkout(&mut self, from: CheckoutFrom, reference: Option<String>) {
        self.put_away_sheet();
        let listing = self.ask(
            &from.origin,
            Pending::Worktrees,
            WorkRequest::Worktrees(ResolveWorkspaceRequest {
                path: from.directory.clone(),
                base: None,
                remembered_execution_directory: None,
                workspace_id: None,
                checkout_id: None,
            }),
        );
        // Whether the Worktree stood in is free to be switched.
        if let Some(place) = &from.place {
            self.read_tree(&place.at, place.root.clone());
        }
        self.sheet = Some(WorkSheet::CheckOut(Box::new(CheckoutSheet {
            from,
            reference: String::new(),
            finding: None,
            found: None,
            worktrees: Vec::new(),
            listing: Some(listing),
            destination: None,
            checking_out: None,
            problem: None,
        })));
        if let Some(reference) = reference {
            self.write_checkout_reference(reference);
            self.find_pull_request();
        }
    }

    fn checkout_sheet(&mut self) -> Option<&mut CheckoutSheet> {
        match &mut self.sheet {
            Some(WorkSheet::CheckOut(sheet)) => Some(sheet),
            _ => None,
        }
    }

    /// The pull request being found and checked out, where one is.
    pub fn checkout(&self) -> Option<&CheckoutSheet> {
        match &self.sheet {
            Some(WorkSheet::CheckOut(sheet)) => Some(sheet),
            _ => None,
        }
    }

    pub(super) fn checkout_field(&self) -> Option<(WorkField, &str)> {
        self.checkout()
            .map(|sheet| (WorkField::CheckoutReference, sheet.reference.as_str()))
    }

    /// What is written changed: whatever was found by it before is another's.
    pub(super) fn write_checkout_reference(&mut self, text: String) {
        let Some(sheet) = self
            .checkout_sheet()
            .filter(|sheet| sheet.checking_out.is_none())
        else {
            return;
        };
        sheet.reference = plain::drawn(&text).into_owned();
        sheet.finding = None;
        sheet.found = None;
        sheet.destination = None;
        sheet.problem = None;
    }

    /// Finds what is written, or, once that is found, checks it out where it
    /// is to go.
    pub fn activate_checkout(&mut self) {
        match self.checkout() {
            Some(sheet) if sheet.found.is_some() => self.check_out(),
            Some(_) => self.find_pull_request(),
            None => {}
        }
    }

    fn find_pull_request(&mut self) {
        let Some(sheet) = self
            .checkout()
            .filter(|sheet| sheet.finding.is_none() && sheet.checking_out.is_none())
        else {
            return;
        };
        let reference = sheet.reference.trim().to_owned();
        if reference.is_empty() {
            return self.fail_checkout(WorkFailure::said(
                "Write which pull request to check out first",
            ));
        }
        let from = sheet.from.clone();
        let id = self.ask(
            &from.origin,
            Pending::CheckoutFound,
            WorkRequest::ResolvePullRequest(ResolvePullRequestRequest {
                directory: from.directory,
                reference,
            }),
        );
        if let Some(sheet) = self.checkout_sheet() {
            sheet.finding = Some(id);
            sheet.problem = None;
        }
    }

    fn fail_checkout(&mut self, failure: WorkFailure) {
        let now = self.now();
        if let Some(sheet) = self.checkout_sheet() {
            let host = sheet
                .found
                .as_ref()
                .map(|found| found.pull_request.host.clone());
            sheet.problem = Some(Box::new(failure.guidance(
                &sheet.from.origin,
                host.as_deref(),
                now,
            )));
        }
    }

    pub(super) fn take_found(&mut self, id: u64, result: Result<WorkResponse, WorkFailure>) {
        let Some(sheet) = self
            .checkout_sheet()
            .filter(|sheet| sheet.finding == Some(id))
        else {
            return;
        };
        sheet.finding = None;
        match answered!(result, PullRequest) {
            Ok(found) => sheet.found = Some(found),
            Err(failure) => self.fail_checkout(failure),
        }
    }

    pub(super) fn take_worktrees(&mut self, id: u64, result: Result<WorkResponse, WorkFailure>) {
        if let Some(sheet) = self
            .checkout_sheet()
            .filter(|sheet| sheet.listing == Some(id))
        {
            sheet.listing = None;
            // Without them a checkout goes to a Worktree all the same, and its
            // Server reuses one there is.
            if let Ok(WorkResponse::Worktrees(read)) = result {
                sheet.worktrees = read.checkouts;
            }
        }
    }

    /// Turns to the destination after the one chosen, or the one before.
    pub fn next_destination(&mut self, forward: bool) {
        let rows = self.destinations();
        if rows.is_empty() {
            return;
        }
        let at = rows.iter().position(|row| row.chosen).unwrap_or(0);
        let by = if forward { 1 } else { rows.len() - 1 };
        self.choose_destination(rows[(at + by) % rows.len()].destination);
    }

    pub fn choose_destination(&mut self, destination: CheckoutDestination) {
        if let Some(sheet) = self
            .checkout_sheet()
            .filter(|sheet| sheet.checking_out.is_none())
        {
            sheet.destination = Some(destination);
            sheet.problem = None;
        }
    }

    /// Where the pull request found may go, the one it is to go to marked.
    pub fn destinations(&self) -> Vec<DestinationRow> {
        let Some(sheet) = self.checkout() else {
            return Vec::new();
        };
        let Some(found) = &sheet.found else {
            return Vec::new();
        };
        let worktree = match sheet.worktree_of(found) {
            Some(root) => (
                CheckoutDestination::ReuseWorktree,
                format!(
                    "Reuse its worktree ({})",
                    plain::one_line(&root.to_string_lossy())
                ),
            ),
            None => (
                CheckoutDestination::NewWorktree,
                "New managed worktree".to_owned(),
            ),
        };
        let chosen = match sheet.destination {
            Some(CheckoutDestination::Local) => CheckoutDestination::Local,
            _ => worktree.0,
        };
        let changed = sheet
            .from
            .place
            .as_ref()
            .and_then(|place| self.tree(&place.at))
            .is_some_and(|tree| !tree.staged.is_empty() || !tree.unstaged.is_empty());
        [
            (worktree.0, worktree.1, None),
            (
                CheckoutDestination::Local,
                "This worktree, switching its branch".to_owned(),
                changed.then_some("it has uncommitted changes, which keep it from switching"),
            ),
        ]
        .into_iter()
        .map(|(destination, label, caution)| DestinationRow {
            destination,
            label,
            caution,
            chosen: destination == chosen,
        })
        .collect()
    }

    fn check_out(&mut self) {
        let Some(destination) = self
            .destinations()
            .into_iter()
            .find(|row| row.chosen)
            .map(|row| row.destination)
        else {
            return;
        };
        let Some(sheet) = self.checkout().filter(|sheet| sheet.checking_out.is_none()) else {
            return;
        };
        let Some(found) = &sheet.found else {
            return;
        };
        // The very one shown, whatever its number would be read as by then.
        let reference = found.pull_request.page();
        let from = sheet.from.clone();
        let number = found.pull_request.number;
        let id = self.ask(
            &from.origin,
            Pending::CheckedOut {
                origin: from.origin.clone(),
                number,
                session: from.place.as_ref().and_then(Workplace::session_reference),
            },
            WorkRequest::CheckOut(CheckoutPullRequestRequest {
                directory: from.directory,
                reference,
                mode: destination.mode(),
            }),
        );
        if let Some(sheet) = self.checkout_sheet() {
            sheet.checking_out = Some(id);
            sheet.problem = None;
        }
    }

    /// Takes what checking out the pull request `number` came to: the Landing
    /// to begin a Session on it from, where its reader still waits for it, and
    /// otherwise where it went, said.
    pub(super) fn take_checked_out(
        &mut self,
        id: u64,
        origin: &Outlook,
        number: u64,
        session: Option<SessionReference>,
        result: Result<WorkResponse, WorkFailure>,
    ) -> Option<Box<StartFromPullRequest>> {
        let awaited = self
            .checkout()
            .is_some_and(|sheet| sheet.checking_out == Some(id));
        match answered!(result, CheckedOut) {
            Ok(checked) if awaited => {
                self.sheet = None;
                Some(Box::new(StartFromPullRequest::of(origin.clone(), *checked)))
            }
            Ok(checked) => {
                let root = checked.execution_directory.path.to_string_lossy();
                self.say_elsewhere(
                    session,
                    format!("#{number} is checked out in {}", plain::one_line(&root)),
                );
                None
            }
            Err(failure) => {
                if awaited {
                    if let Some(sheet) = self.checkout_sheet() {
                        sheet.checking_out = None;
                    }
                    self.fail_checkout(failure);
                } else {
                    let guidance = failure.guidance(origin, None, self.now());
                    self.say_elsewhere(
                        session,
                        format!("#{number} wasn't checked out: {}", guidance.message),
                    );
                }
                None
            }
        }
    }
}

impl CheckoutSheet {
    pub(super) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        renames.apply_origin(&mut self.from.origin);
        if let Some(place) = &mut self.from.place {
            renames.apply_origin(&mut place.at.origin);
        }
    }

    pub fn is_finding(&self) -> bool {
        self.finding.is_some()
    }

    pub fn is_checking_out(&self) -> bool {
        self.checking_out.is_some()
    }

    pub fn reference(&self) -> &str {
        &self.reference
    }

    pub fn problem(&self) -> Option<&Guidance> {
        self.problem.as_deref()
    }

    /// The pull request found, as it is shown.
    pub fn found(&self) -> Option<FoundPullRequest> {
        let found = self.found.as_ref()?;
        let snapshot = &found.snapshot;
        Some(FoundPullRequest {
            pull_request: found.pull_request.clone(),
            look: PullRequestLook::of(Some(snapshot)),
            title: plain::one_line(&snapshot.title),
            head: plain::one_line(&snapshot.head_branch),
            base: plain::one_line(&snapshot.base_branch),
            author: snapshot.author.as_deref().map(plain::one_line),
            checks: checks_words(snapshot.checks_state),
            fork: found.is_cross_repository.then(|| ForkReading {
                repository: found.head_repository.as_deref().map(plain::one_line),
                pushable: found.maintainer_can_modify && found.head_repository.is_some(),
            }),
        })
    }

    /// The linked Worktree standing on `found`'s branch, named as its own
    /// repository's is or as a checkout of a fork's names it.
    fn worktree_of(&self, found: &ResolvedPullRequest) -> Option<&PathBuf> {
        let head = &found.snapshot.head_branch;
        let aside = format!("pr/{}-{head}", found.pull_request.number);
        self.worktrees
            .iter()
            .filter(|checkout| checkout.association.kind == CheckoutKind::Linked)
            .find(|checkout| {
                matches!(&checkout.revision, Some(CheckoutRevision::Branch { name, .. })
                    if *name == aside || !found.is_cross_repository && name == head)
            })
            .map(|checkout| &checkout.association.root)
    }
}
