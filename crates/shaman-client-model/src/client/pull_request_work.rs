//! The open Session's and the Landing's work on pull requests
//! ([`crate::pull_request_work`]): where it is done, which links and which
//! Worktree it is of, and what a header and a listed Session's row say of it.

use shaman_protocol::{
    CheckoutAssociation, ComposerReference, GitStackedAction, Origin, PullRequestLinkSource,
    PullRequestWatchUntil, ReferenceSearchRequest, SessionPullRequestLink, SessionReference,
    SessionSummary, SessionTimestamp, WorkspaceId,
    settings::{SCHEMA, keys},
};

use super::ClientModel;
use crate::{
    events::ManagedEvent,
    issues::plain::one_line_within,
    landing::is_nowhere,
    pull_request_statuses::checks_words,
    pull_request_work::{
        CheckoutFrom, LandInCheckout, PullRequestLook, PullRequestWork, SessionLinks,
        StartFromPullRequest, WatchReading, WorkAnswer, WorkAsk, WorkOutcome, WorkSheet, Workplace,
        WorktreeAt, action_label, phase_label, primary_pull_request,
    },
    status::StatusRole,
};

#[cfg(test)]
mod tests;

/// What a Session's header says of the pull request it is told by, and how
/// many things more it links.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinksPill {
    PullRequest {
        number: u64,
        look: PullRequestLook,
        checks: Option<(&'static str, StatusRole)>,
        /// Until when it is watched, where it is, and whether that holds the
        /// Session Monitoring.
        watch: Option<(PullRequestWatchUntil, bool)>,
        more: usize,
    },
    /// Of a Session linking issues alone.
    Issue { key: String, more: usize },
}

/// What a Session's header offers of its Worktree's branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GitPill {
    /// The action the branch most wants, where it wants any.
    Offer(Option<GitStackedAction>),
    /// What a git action is doing there now.
    Running(&'static str),
}

impl GitPill {
    /// What it is called with room for words.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Offer(Some(action)) => action_label(*action),
            Self::Offer(None) => "git",
            Self::Running(phase) => phase,
        }
    }
}

/// What a listed Session's row says of its work, in one mark.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowBadge {
    PullRequest {
        number: u64,
        look: PullRequestLook,
        /// How its checks stand, while it is still open.
        checks: Option<(&'static str, StatusRole)>,
        /// Until when it is watched, where it is, and whether that holds the
        /// Session Monitoring.
        watch: Option<(PullRequestWatchUntil, bool)>,
    },
    /// Of a Session linking none: how many commits its branch holds that
    /// nobody else has.
    Unpushed(u64),
}

/// The pull request a listed Session is told by, where a Client has room for
/// more than its row's mark.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowPullRequest {
    pub number: u64,
    pub look: PullRequestLook,
    /// Plain and on one line.
    pub title: String,
    pub checks: Option<(&'static str, StatusRole)>,
    pub watch: String,
    pub holding: bool,
}

impl ClientModel {
    /// The work on pull requests, as it stands.
    pub fn work(&self) -> &PullRequestWork {
        &self.pull_request_work
    }

    /// The work on pull requests, to act on it: the acts taking a Session's
    /// links take them from [`Self::shown_links`].
    pub fn work_mut(&mut self) -> &mut PullRequestWork {
        &mut self.pull_request_work
    }

    fn reference_workspace(&self) -> Option<(&Origin, &WorkspaceId)> {
        if let Some(snapshot) = self.open.snapshot() {
            return Some((
                &self.open.reference()?.origin,
                &snapshot.session.workspace.id,
            ));
        }
        if self.open.route().is_some()
            || self.provisional().is_some()
            || is_nowhere(self.landing.workspace())
        {
            return None;
        }
        Some((&self.landing_origin, &self.landing.workspace().id))
    }

    /// Read suggestions for the current token, asking once when it changes.
    pub fn reference_completions(&mut self, token: &str) -> Vec<ComposerReference> {
        let Some((origin, workspace)) = self.reference_workspace() else {
            return vec![];
        };
        if self.connection().is_unreachable(origin)
            || !self
                .access_on(origin)
                .allows(shaman_protocol::PeerCapability::ForgeRead)
        {
            self.pull_request_work.forget_references();
            return vec![];
        }
        let request = ReferenceSearchRequest {
            workspace_id: workspace.clone(),
            token: token.to_owned(),
        };
        let origin = origin.clone();
        self.pull_request_work
            .reference_completions(origin, request)
    }

    /// An empty token asks only for the workspace and recognised hosts. No
    /// part of a draft goes to GitHub until the user starts a search.
    pub fn prepare_reference_scope(&mut self) {
        let Some((origin, workspace)) = self.reference_workspace() else {
            return;
        };
        if self
            .pull_request_work
            .reference_scope(origin, workspace)
            .is_none()
        {
            self.reference_completions("");
        }
    }

    pub fn reference_scope(&self) -> crate::text_binding::ReferenceScope {
        self.reference_workspace()
            .and_then(|(origin, workspace)| {
                self.pull_request_work.reference_scope(origin, workspace)
            })
            .cloned()
            .unwrap_or_default()
    }

    pub fn reference_label(&self, target: &ComposerReference) -> String {
        self.reference_scope().label(target)
    }

    /// Keep comment, review and file links at their exact destinations.
    pub fn reference_reader(
        &self,
        origin: &Origin,
        target: &ComposerReference,
    ) -> Option<crate::issues::IssueAt> {
        if !self
            .access_on(origin)
            .allows(shaman_protocol::PeerCapability::ForgeRead)
            || self.connection().is_unreachable(origin)
            || target.url != target.page()
        {
            return None;
        }
        Some(crate::issues::IssueAt::new(
            origin.clone(),
            target.issue_ref()?,
        ))
    }

    fn workplace_of(
        origin: &Origin,
        checkout: &CheckoutAssociation,
        session: Option<shaman_protocol::SessionId>,
    ) -> Workplace {
        Workplace {
            at: WorktreeAt {
                origin: origin.clone(),
                checkout: checkout.id.clone(),
            },
            root: checkout.root.clone(),
            session,
        }
    }

    /// Where a git action asked for now acts: the open Session's Worktree, or
    /// the one the Landing stands in. None outside source control, and while a
    /// Session is on its way open or being created.
    pub fn workplace(&self) -> Option<Workplace> {
        if let Some(snapshot) = self.open.snapshot() {
            let origin = &self.open.reference()?.origin;
            let checkout = snapshot.session.checkout.as_ref()?;
            return Some(Self::workplace_of(
                origin,
                checkout,
                Some(snapshot.session.id),
            ));
        }
        if self.open.route().is_some() || self.provisional().is_some() {
            return None;
        }
        let checkout = self
            .landing
            .resolved_checkout(&self.landing_origin)?
            .association
            .as_ref()?;
        Some(Self::workplace_of(&self.landing_origin, checkout, None))
    }

    /// What the open Session links: none on the Landing, and for a Subagent's
    /// Session and a Sidekick's, which link nothing.
    pub fn open_links(&self) -> Option<SessionLinks> {
        let reference = self.open.reference()?;
        let snapshot = self.open.snapshot()?;
        let session = &snapshot.session;
        if session.is_subagent() || self.is_sidekicks(&reference.origin, &session.workspace.path) {
            return None;
        }
        Some(SessionLinks {
            session: reference.clone(),
            directory: session
                .checkout
                .as_ref()
                .map(|checkout| checkout.root.clone()),
            workspace: session.workspace.id.clone(),
            pull_requests: snapshot.linked_pull_requests.clone(),
            issues: snapshot.linked_issues.clone(),
        })
    }

    /// What the Session whose links stand open links now. None once its
    /// reader has left it, as the list is closed.
    pub fn shown_links(&self) -> Option<SessionLinks> {
        let Some(WorkSheet::Links(sheet)) = self.pull_request_work.sheet() else {
            return None;
        };
        self.open_links()
            .filter(|links| links.session == sheet.session)
    }

    fn is_sidekicks(&self, origin: &Origin, workspace: &std::path::Path) -> bool {
        self.checkouts_and_paths()
            .paths_for(origin)
            .is_some_and(|paths| paths.is_sidekick_workspace(workspace))
    }

    /// Why the open Session's links cannot be listed or watched.
    pub(super) fn links_refusal(&self) -> Option<String> {
        if self.open_links().is_some() {
            return None;
        }
        Some(
            match self.open.snapshot() {
                Some(snapshot) if snapshot.session.is_subagent() => {
                    "A subagent's session links nothing — its top-level session does"
                }
                Some(_) => "A sidekick's own session links nothing",
                None if self.provisional().is_some() => {
                    "This session has not started yet, so it links nothing"
                }
                None => "Open a session to see what it links",
            }
            .to_owned(),
        )
    }

    /// Why no git action may be asked for from here.
    pub(super) fn git_refusal(&self) -> Option<String> {
        self.workplace().is_none().then(|| {
            if self.provisional().is_some() {
                "This session has not started yet".to_owned()
            } else if self.open.route().is_some() && self.open.snapshot().is_none() {
                "This session is still opening".to_owned()
            } else {
                "There's no Git repository here to act on".to_owned()
            }
        })
    }

    /// The titles of the Sessions working in the Worktree `at`, the open one
    /// among them. That one is judged by what is open of it, which follows it
    /// closer than its row does.
    fn working_in(&self, at: &WorktreeAt) -> Vec<String> {
        let is_there = |session: &shaman_protocol::Session| {
            session
                .checkout
                .as_ref()
                .is_some_and(|checkout| checkout.id == at.checkout)
        };
        let open = self
            .open
            .reference()
            .filter(|reference| reference.origin == at.origin)
            .zip(self.open.snapshot());
        let listed = self
            .sidebar
            .listing()
            .sessions_for(&at.origin)
            .iter()
            .filter(|listed| open.is_none_or(|(reference, _)| *listed.reference() != *reference))
            .filter_map(|listed| {
                let summary = listed.readable()?;
                (is_there(&summary.session) && self.session_is_working(listed.reference()))
                    .then(|| summary.title.clone())
            });
        open.filter(|(_, snapshot)| is_there(&snapshot.session) && self.open_session_is_working())
            .map(|(_, snapshot)| snapshot.title.clone())
            .into_iter()
            .chain(listed)
            .collect()
    }

    /// Tells the work the time, where the reader stands and what stands around
    /// it, and says what it has to say to a reader outside any sheet. A Client
    /// tells it before it takes what is to be asked, and so before it draws.
    pub fn settle_work(&mut self, now: SessionTimestamp) {
        self.pull_request_work.tick(now);
        let style = self
            .settings_received()
            .then(|| {
                SCHEMA
                    .iter()
                    .find(|setting| setting.key == keys::SOURCE_CONTROL_WRITING_STYLE)?
                    .effective(self.settings())
            })
            .flatten()
            .and_then(|choice| Some(choice.plain?.words));
        self.pull_request_work.set_writing_style(style);
        let place = self.workplace();
        self.pull_request_work.stand_in(place);
        match self.pull_request_work.sheet() {
            Some(WorkSheet::Watches(sheet)) => {
                if self.open.reference() != Some(&sheet.session) {
                    self.pull_request_work.close();
                } else {
                    let access = self.access.on(&sheet.session.origin);
                    self.pull_request_work.update_watch_access(access);
                }
            }
            Some(WorkSheet::Links(_)) => match self.shown_links() {
                Some(links) => self.pull_request_work.follow_checks(&links),
                // Its reader has left the Session it is of.
                None => self.pull_request_work.close(),
            },
            Some(WorkSheet::Actions(sheet)) => {
                let at = sheet.place.at.clone();
                let elsewhere = self.workplace().is_none_or(|place| place.at != at);
                if elsewhere {
                    self.pull_request_work.close();
                } else {
                    let busy = self.working_in(&at);
                    self.pull_request_work.set_busy(busy);
                }
            }
            Some(WorkSheet::CheckOut(_)) | None => {}
        }
        for said in self.pull_request_work.take_said() {
            let named = said
                .of
                .filter(|of| self.open.reference() != Some(of))
                .map(|of| self.name_of(&of));
            self.say(match named {
                Some(name) => format!("{name}: {}", said.text),
                None => said.text,
            });
        }
    }

    /// What a Session its reader does not have open is called to them.
    fn name_of(&self, session: &SessionReference) -> String {
        self.sidebar
            .listing()
            .readable(session)
            .map(|summary| one_line_within(&summary.title, 60))
            .filter(|title| !title.is_empty())
            .map_or_else(
                || "Another session".to_owned(),
                |title| format!("“{title}”"),
            )
    }

    /// What the work asks of its Servers, each once, for the runtime to carry
    /// out.
    pub fn take_work_asks(&mut self) -> Vec<WorkAsk> {
        for (origin, pull_requests) in self.pull_request_work.take_statuses_wanted() {
            self.pull_requests.read(&origin, pull_requests);
        }
        self.pull_request_work.take_asks()
    }

    /// Takes in what one of those asks came to, answering what it has its
    /// Client do.
    pub fn take_work_answer(&mut self, answer: WorkAnswer) -> WorkOutcome {
        let links = self.shown_links();
        match self.pull_request_work.take_answer(answer, links.as_ref()) {
            Some(start) => WorkOutcome::Land(Box::new(self.begin_from_pull_request(&start))),
            None => WorkOutcome::Nothing,
        }
    }

    /// Takes what an event of `origin`'s says of the branches and Worktrees
    /// the work is of: one whose Checkout State moved, or where a Session has
    /// just stopped working, is read again.
    pub(crate) fn take_work_news(&mut self, origin: &Origin, event: &ManagedEvent) {
        match event {
            ManagedEvent::BranchPullRequestChanged(status) => {
                self.pull_request_work
                    .take_branch_status(origin, status.clone());
            }
            ManagedEvent::CheckoutStateChanged(changed) => {
                if let Some(checkout) = &changed.checkout_state {
                    let place = Self::workplace_of(origin, &checkout.association, None);
                    self.pull_request_work
                        .reread_held_tree(&place.at, place.root);
                }
            }
            ManagedEvent::SessionWorkingChanged(changed) if changed.working_since.is_none() => {
                let session = SessionReference::new(origin.clone(), changed.session_id);
                let listed = self
                    .sidebar
                    .listing()
                    .readable(&session)
                    .map(|summary| &summary.session);
                // A Client that lists none still has the open one to hand.
                let open = self
                    .open
                    .snapshot()
                    .filter(|_| self.open.reference() == Some(&session))
                    .map(|snapshot| &snapshot.session);
                let checkout = open
                    .or(listed)
                    .filter(|session| !session.is_subagent())
                    .and_then(|session| session.checkout.clone());
                if let Some(checkout) = checkout {
                    let place = Self::workplace_of(origin, &checkout, None);
                    self.pull_request_work.read_tree(&place.at, place.root);
                }
            }
            _ => {}
        }
    }

    /// Opens the list of what the open Session links, or says why there is
    /// none.
    pub fn open_links_sheet(&mut self) {
        match self.open_links() {
            Some(links) => self.pull_request_work.open_links(&links),
            None => self.say_refusal(Self::links_refusal),
        }
    }

    fn say_refusal(&mut self, refusal: impl FnOnce(&Self) -> Option<String>) {
        if let Some(refusal) = refusal(self) {
            self.say(refusal);
        }
    }

    /// Opens the stacked git actions over where the reader stands, on
    /// `preset`, or else on what its branch most wants, or says why there are
    /// none.
    pub fn open_git_actions(&mut self, preset: Option<GitStackedAction>) {
        match self.workplace() {
            Some(place) => {
                let busy = self.working_in(&place.at);
                self.pull_request_work.open_actions(place, preset, &busy);
            }
            None => self.say_refusal(Self::git_refusal),
        }
    }

    /// Opens the checking out of a pull request into the Repository the reader
    /// stands in, finding `reference` at once where one is named.
    pub fn open_pull_request_checkout(&mut self, reference: Option<String>) {
        match self.workplace() {
            Some(place) => {
                let from = CheckoutFrom {
                    origin: place.at.origin.clone(),
                    directory: place.root.clone(),
                    place: Some(place),
                };
                self.pull_request_work.open_checkout(from, reference);
            }
            None => self.say_refusal(Self::git_refusal),
        }
    }

    pub fn open_watches(&mut self) {
        match self.open_links() {
            Some(links) => {
                let access = self.access.on(&links.session.origin);
                self.pull_request_work.open_watches(links.session, access);
            }
            None => self.say_refusal(Self::links_refusal),
        }
    }

    /// A run address always denotes that single run, even on a branch with a pull request.
    pub fn watch_from_command(&mut self, argument: Option<&str>) -> bool {
        let Some(url) = argument.and_then(crate::issues::plain::web_url) else {
            return self.watch_pull_request(argument);
        };
        let Some(links) = self.open_links() else {
            self.say_refusal(Self::links_refusal);
            return false;
        };
        self.pull_request_work
            .watch_workflow_run(&links.session, url);
        true
    }

    /// Watches the pull request the open Session is told by until `until`
    /// says, `checks` or `merged`, or else the one its branch has, which is
    /// linked with it. Answers whether anything was asked for.
    pub fn watch_pull_request(&mut self, until: Option<&str>) -> bool {
        let until = match until.map(str::trim).map(str::to_lowercase).as_deref() {
            None | Some("" | "checks") => PullRequestWatchUntil::Checks,
            Some("merged") => PullRequestWatchUntil::Merged,
            Some(_) => {
                self.say("Use /watch checks, /watch merged or /watch <run URL>");
                return false;
            }
        };
        let Some(links) = self.open_links() else {
            self.say_refusal(Self::links_refusal);
            return false;
        };
        let primary = primary_pull_request(&links.pull_requests);
        let watched = primary
            .filter(|link| link.watch.is_some() || link.source != PullRequestLinkSource::Referenced)
            .map(|link| link.pull_request.clone())
            .or_else(|| {
                let place = self.workplace()?;
                let held = self.pull_request_work.branch_pull_request(&place.at)?;
                Some(held.pull_request.clone())
            })
            .or_else(|| match links.pull_requests.as_slice() {
                [only] => Some(only.pull_request.clone()),
                _ => None,
            });
        let Some(watched) = watched else {
            if !links.pull_requests.is_empty() {
                self.pull_request_work.open_links(&links);
                return true;
            }
            self.say(
                "No pull request is linked to watch — link one with /links, or open one with /pr",
            );
            return false;
        };
        self.pull_request_work.watch(&links, &watched, Some(until));
        true
    }

    /// Watches the pull request the open Session watches no more, or lists
    /// them where it watches several, for its reader to say which. Answers
    /// whether anything was asked for.
    pub fn unwatch_pull_request(&mut self) -> bool {
        let Some(links) = self.open_links() else {
            self.say_refusal(Self::links_refusal);
            return false;
        };
        let watched = links
            .pull_requests
            .iter()
            .filter(|link| link.watch.is_some())
            .map(|link| link.pull_request.clone())
            .collect::<Vec<_>>();
        match watched.as_slice() {
            [] => {
                self.say("This session watches no pull request");
                false
            }
            [only] => {
                self.pull_request_work.unwatch(&links, only);
                true
            }
            _ => {
                self.pull_request_work.open_links(&links);
                true
            }
        }
    }

    /// Takes the start of a Session on a pull request onto the Landing, to be
    /// linked to the Session as it is created, and answers where the Landing
    /// is to stand for it, which its Client has resolved there.
    pub fn begin_from_pull_request(&mut self, start: &StartFromPullRequest) -> LandInCheckout {
        // Until its Server resolves where that is, it is known by the
        // Workspace it was checked out from.
        let workspace = match self.open.snapshot() {
            Some(open) => open.session.workspace.clone(),
            None => self.landing.workspace().clone(),
        };
        self.landing
            .attach_pull_request(start.link.clone(), start.note);
        LandInCheckout {
            origin: start.origin.clone(),
            workspace,
            request: shaman_protocol::ResolveWorkspaceRequest {
                path: start.directory.path.clone(),
                base: None,
                remembered_execution_directory: None,
                workspace_id: None,
                checkout_id: None,
            },
        }
    }

    /// What the open Session's header says of what it links, where it links
    /// anything.
    pub fn links_pill(&self) -> Option<LinksPill> {
        let links = self.open_links()?;
        let linked = links.pull_requests.len() + links.issues.len();
        let more = linked.saturating_sub(1);
        if let Some(primary) = primary_pull_request(&links.pull_requests) {
            let snapshot = primary.snapshot.as_ref();
            return Some(LinksPill::PullRequest {
                number: primary.pull_request.number,
                look: PullRequestLook::of(snapshot),
                checks: snapshot.and_then(|snapshot| checks_words(snapshot.checks_state)),
                watch: primary.watch.map(|watch| (watch.until, watch.holding)),
                more,
            });
        }
        let issue = links.issues.first()?;
        Some(LinksPill::Issue {
            key: one_line_within(&issue.display_key, 40),
            more,
        })
    }

    /// What the open Session's header offers of its branch, where it is in a
    /// Worktree.
    pub fn git_pill(&self) -> Option<GitPill> {
        self.open.snapshot()?;
        let place = self.workplace()?;
        if let Some(run) = self
            .pull_request_work
            .run(&place.at)
            .filter(|run| run.is_under_way())
        {
            return Some(GitPill::Running(run.phase().map_or("Git", phase_label)));
        }
        Some(GitPill::Offer(
            self.pull_request_work.smart_action(&place.at),
        ))
    }

    /// What the row of the Session `summary` is of, listed by `origin`, says
    /// of its work, where it says anything.
    pub fn row_badge(&self, origin: &Origin, summary: &SessionSummary) -> Option<RowBadge> {
        if let Some(primary) = primary_pull_request(&summary.linked_pull_requests) {
            let snapshot = primary.snapshot.as_ref();
            let look = PullRequestLook::of(snapshot);
            return Some(RowBadge::PullRequest {
                number: primary.pull_request.number,
                look,
                checks: snapshot
                    .filter(|_| matches!(look, PullRequestLook::Open | PullRequestLook::Draft))
                    .and_then(|snapshot| checks_words(snapshot.checks_state)),
                watch: primary.watch.map(|watch| (watch.until, watch.holding)),
            });
        }
        let checkout = summary.session.checkout.as_ref()?;
        let at = WorktreeAt {
            origin: origin.clone(),
            checkout: checkout.id.clone(),
        };
        self.pull_request_work.unpushed(&at).map(RowBadge::Unpushed)
    }

    /// The pull request the open Session is told by, as a card beneath a list
    /// of compact rows tells it, where it links one.
    pub fn open_row_pull_request(&self) -> Option<RowPullRequest> {
        let reference = self.open.reference()?;
        // The Session's own stream says it first; the listing says it while
        // the Session is on its way open.
        let held;
        let primary = match self.open.snapshot() {
            Some(snapshot) => primary_pull_request(&snapshot.linked_pull_requests)?,
            None => {
                held = self.sidebar.listing().readable(reference)?;
                primary_pull_request(&held.linked_pull_requests)?
            }
        };
        Some(RowPullRequest::of(primary))
    }
}

impl RowPullRequest {
    /// The pull request the Session `summary` is of is told by, where it links
    /// one.
    pub fn listed(summary: &SessionSummary) -> Option<Self> {
        primary_pull_request(&summary.linked_pull_requests).map(Self::of)
    }

    fn of(primary: &SessionPullRequestLink) -> Self {
        let snapshot = primary.snapshot.as_ref();
        Self {
            number: primary.pull_request.number,
            look: PullRequestLook::of(snapshot),
            title: snapshot
                .map(|snapshot| crate::issues::plain::one_line(&snapshot.title))
                .unwrap_or_default(),
            checks: snapshot.and_then(|snapshot| checks_words(snapshot.checks_state)),
            watch: WatchReading::briefly(primary.watch.as_ref()),
            holding: primary.watch.is_some_and(|watch| watch.holding),
        }
    }
}
