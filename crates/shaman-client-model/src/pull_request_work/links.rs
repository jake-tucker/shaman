//! What a Session links: its pull requests, each with the Watch following it,
//! and its issues, as a list of them shows them and as they are linked, let
//! go of, watched and watched no more.
//!
//! The links are the Server's to say, heard on the Session's stream and its
//! catalog's, and never changed here: what is asked of them is shown as under
//! way until it is answered, one change to a Session's links at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use shaman_protocol::{
    IssueLinkRequest, IssueLinkSource, IssueRef, IssueScopes, IssueState, IssueStatusesRequest,
    LinkPullRequestRequest, LinkSessionIssueRequest, PullRequestCheck, PullRequestCheckState,
    PullRequestChecksState, PullRequestLinkSource, PullRequestMergeability, PullRequestRef,
    PullRequestReviewDecision, PullRequestSnapshot, PullRequestState, PullRequestWatchUntil,
    ResolvePullRequestRequest, SessionIssueLink, SessionPullRequestLink, SessionReference,
    SessionTimestamp, UnlinkPullRequestRequest, UnlinkSessionIssueRequest,
    UnwatchPullRequestRequest, WatchPullRequestRequest, WorkspaceId,
};

use super::{
    Pending, PullRequestWork, WorkFailure, WorkField, WorkOutcome, WorkRequest, WorkResponse,
    WorkSheet, age_changes_at, duration_changes_at,
};
use crate::{
    forge_guidance::Guidance,
    issues::{IssueAt, plain},
    pull_request_statuses::checks_words,
    sidebar::words::{Age, compact_age, working_duration},
    status::StatusRole,
};

/// How many pull requests' checks are held by name to be shown again.
const CHECKS_KEPT: usize = 64;

/// What the list of a Session's links is called.
pub const LINKS_AND_WATCHES: &str = "Links and watches";
/// What it says of a Session linking nothing.
pub const NOTHING_LINKED: &str = "No pull requests or issues are linked to this session yet";
const ANOTHER_LINK_CHANGE: &str =
    "Another change to this session's links isn't finished yet — try again once it is";

/// What a Session links, as its Server last said, with what linking something
/// more to it is read against.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLinks {
    pub session: SessionReference,
    /// The root of its Worktree, in whose Repository a pull request named by
    /// its number alone is looked for; none outside source control.
    pub directory: Option<PathBuf>,
    /// Its Workspace, whose issues one named by its number alone is of.
    pub workspace: WorkspaceId,
    pub pull_requests: Vec<SessionPullRequestLink>,
    pub issues: Vec<SessionIssueLink>,
    /// Since when each pull request's Watch has held the Session Monitoring,
    /// where the Session's stream says.
    pub holding_since: BTreeMap<PullRequestRef, SessionTimestamp>,
}

impl SessionLinks {
    pub fn is_empty(&self) -> bool {
        self.pull_requests.is_empty() && self.issues.is_empty()
    }

    fn keys(&self) -> Vec<LinkKey> {
        let pull_requests = self
            .pull_requests
            .iter()
            .map(|link| LinkKey::PullRequest(link.pull_request.clone()));
        let issues = self
            .issues
            .iter()
            .map(|link| LinkKey::Issue(link.issue.clone()));
        pull_requests.chain(issues).collect()
    }

    fn pull_request(&self, named: &PullRequestRef) -> Option<&SessionPullRequestLink> {
        self.pull_requests
            .iter()
            .find(|link| link.pull_request.same_as(named))
    }
}

/// The pull request a Session is told by where there is room for one: one
/// whose Watch holds the Session Monitoring first, then an open one, and the
/// latest linked of those alike.
pub fn primary_pull_request(links: &[SessionPullRequestLink]) -> Option<&SessionPullRequestLink> {
    links.iter().max_by_key(|link| {
        (
            link.watch.is_some_and(|watch| watch.holding),
            link.snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.state == PullRequestState::Open),
            link.linked_at,
        )
    })
}

/// How a pull request stands, said in one mark or word.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PullRequestLook {
    Open,
    Draft,
    Merged,
    Closed,
    /// Not read yet, or said by a side newer than this build.
    Unknown,
}

impl PullRequestLook {
    pub fn of(snapshot: Option<&PullRequestSnapshot>) -> Self {
        match snapshot {
            Some(snapshot) => match snapshot.state {
                PullRequestState::Open if snapshot.is_draft => Self::Draft,
                PullRequestState::Open => Self::Open,
                PullRequestState::Merged => Self::Merged,
                PullRequestState::Closed => Self::Closed,
                PullRequestState::Unknown => Self::Unknown,
            },
            None => Self::Unknown,
        }
    }

    pub const fn word(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
            Self::Unknown => "Not read yet",
        }
    }

    /// Whether its checks, its review and whether it merges still matter.
    const fn is_under_way(self) -> bool {
        matches!(self, Self::Open | Self::Draft)
    }
}

/// One thing a Session links.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LinkKey {
    PullRequest(PullRequestRef),
    Issue(IssueRef),
}

/// What is being done to a Session's links.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkChange {
    Link,
    Unlink(LinkKey),
    Watch(PullRequestRef, Option<PullRequestWatchUntil>),
    Unwatch(PullRequestRef),
}

impl LinkChange {
    fn is_of(&self, key: &LinkKey) -> bool {
        match (self, key) {
            (Self::Unlink(changed), key) => changed == key,
            (Self::Watch(changed, _) | Self::Unwatch(changed), LinkKey::PullRequest(named)) => {
                changed.same_as(named)
            }
            _ => false,
        }
    }
}

/// Which of the two a reference being typed names.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinkKind {
    #[default]
    PullRequest,
    Issue,
}

impl LinkKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PullRequest => "Pull request",
            Self::Issue => "Issue",
        }
    }

    /// What its field shows while nothing is written in it.
    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::PullRequest => "#159, owner/repo#159 or a pull request's URL",
            Self::Issue => "#1049, owner/repo#1049 or an issue's URL",
        }
    }
}

/// How far linking what is written has got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LinkStep {
    /// Finding what it names, which changing it lets go of.
    Finding(u64),
    /// Asked of the Server, which cannot be taken back.
    Linking(u64),
}

/// A reference being written, to be linked.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinkForm {
    pub kind: LinkKind,
    pub reference: String,
    step: Option<LinkStep>,
    pub problem: Option<Box<Guidance>>,
}

impl LinkForm {
    pub fn is_under_way(&self) -> bool {
        self.step.is_some()
    }
}

/// The list of what one Session links, as it stands open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinksSheet {
    pub session: SessionReference,
    selected: Option<LinkKey>,
    expanded: BTreeSet<PullRequestRef>,
    pub form: Option<LinkForm>,
}

/// A pull request's checks by name, as last read.
#[derive(Clone, Debug, Default)]
pub(super) struct HeldChecks {
    checks: Option<Vec<PullRequestCheck>>,
    reading: Option<u64>,
    asked: u64,
    /// How they stood all together as they were read, by which they are known
    /// to have moved since.
    stood: Option<PullRequestChecksState>,
    failure: Option<WorkFailure>,
}

/// A linked pull request, as a list shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestCard {
    pub pull_request: PullRequestRef,
    pub look: PullRequestLook,
    /// Plain and on one line, as everything here is.
    pub title: String,
    pub source: &'static str,
    /// Its head branch and its base.
    pub branches: Option<(String, String)>,
    pub checks: Option<(&'static str, StatusRole)>,
    pub review: Option<(&'static str, StatusRole)>,
    pub mergeability: Option<(&'static str, StatusRole)>,
    pub watch: WatchReading,
    /// Its checks by name, where they are shown.
    pub expanded: Option<ChecksReading>,
    pub focused: bool,
    /// Whether something is being done to it.
    pub changing: bool,
}

/// How a pull request is watched, in words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatchReading {
    pub words: String,
    /// Until when it is watched, where it is.
    pub until: Option<PullRequestWatchUntil>,
    /// Whether the Watch holds the Session Monitoring.
    pub holding: bool,
    /// When the words next read differently of their own accord.
    pub changes_at: Option<SessionTimestamp>,
}

impl WatchReading {
    /// How `watch` stands, with no ages that move: what a card beneath a list
    /// says of it.
    pub fn briefly(watch: Option<&shaman_protocol::PullRequestWatchSummary>) -> String {
        match watch {
            None => "Not watched".to_owned(),
            Some(watch) => format!(
                "Watching · {} (until: {})",
                if watch.holding { "holding" } else { "quiet" },
                until_word(watch.until)
            ),
        }
    }

    fn of(
        link: &SessionPullRequestLink,
        since: Option<SessionTimestamp>,
        now: SessionTimestamp,
    ) -> Self {
        let Some(watch) = link.watch else {
            return Self {
                words: "Not watched".to_owned(),
                until: None,
                holding: false,
                changes_at: None,
            };
        };
        // How long it has held is counted from when its Session says it began
        // to, which a push begins again; the Watch may be far older.
        let (words, changes_at) = if watch.holding {
            let words = since.map_or_else(
                || "Watching · holding".to_owned(),
                |since| format!("Watching · holding {}", working_minutes(since, now)),
            );
            (words, since.map(|since| duration_changes_at(since, now)))
        } else {
            // The Server tells of a check that moved nothing only every few
            // minutes, so the Forge may have answered since: no later than
            // this is all that is known.
            let words = match watch.last_checked_at {
                Some(checked) => match compact_age(checked, now.0) {
                    Age::Now => "Watching · quiet · checked just now".to_owned(),
                    age => format!("Watching · quiet · checked within the last {age}"),
                },
                None => "Watching · quiet · not checked yet".to_owned(),
            };
            let changes_at = watch
                .last_checked_at
                .map(|checked| age_changes_at(checked, now));
            (words, changes_at)
        };
        Self {
            words,
            until: Some(watch.until),
            holding: watch.holding,
            changes_at,
        }
    }
}

/// How long something has gone on, to the minute, so that it need be drawn
/// again no more than once in one.
fn working_minutes(since: SessionTimestamp, now: SessionTimestamp) -> String {
    if now.0.saturating_sub(since.0) < 60_000 {
        "under a minute".to_owned()
    } else {
        working_duration(since, now.0)
    }
}

/// A pull request's checks by name, where they are shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChecksReading {
    Reading,
    /// Why they are not shown.
    Unknown(String),
    Checks(Vec<CheckRow>),
}

/// One check of a pull request's head commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckRow {
    pub name: String,
    pub state: PullRequestCheckState,
    pub word: &'static str,
    pub role: Option<StatusRole>,
    pub required: bool,
}

/// A linked issue, as a list shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssueCard {
    pub issue: IssueRef,
    pub key: String,
    pub title: String,
    /// The state its tracker keeps it in, and whether that is an open one,
    /// where it has been read.
    pub state: Option<(String, bool)>,
    pub focused: bool,
    pub changing: bool,
}

/// What one press in the list does to the row it stands on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkAct {
    /// Watches a pull request, or stops.
    Watch,
    /// Watches it until the other thing.
    Until,
    /// Shows its checks by name, or hides them.
    Checks,
    Open,
    Unlink,
}

/// How a check stands, in a word and the role it is said in.
pub const fn check_words(state: PullRequestCheckState) -> (&'static str, Option<StatusRole>) {
    match state {
        PullRequestCheckState::Pending => ("running", Some(StatusRole::Warning)),
        PullRequestCheckState::Success => ("passed", Some(StatusRole::Success)),
        PullRequestCheckState::Failure => ("failed", Some(StatusRole::Error)),
        PullRequestCheckState::ActionRequired => {
            ("waiting for approval", Some(StatusRole::Warning))
        }
        PullRequestCheckState::Cancelled => ("cancelled", Some(StatusRole::Error)),
        PullRequestCheckState::Skipped => ("skipped", None),
        PullRequestCheckState::Neutral => ("neutral", None),
        PullRequestCheckState::Unknown => ("unknown", None),
    }
}

const fn review_words(decision: PullRequestReviewDecision) -> Option<(&'static str, StatusRole)> {
    match decision {
        PullRequestReviewDecision::Approved => Some(("approved", StatusRole::Success)),
        PullRequestReviewDecision::ChangesRequested => {
            Some(("changes requested", StatusRole::Error))
        }
        PullRequestReviewDecision::ReviewRequired => Some(("review required", StatusRole::Warning)),
        PullRequestReviewDecision::None | PullRequestReviewDecision::Unknown => None,
    }
}

const fn mergeability_words(
    mergeability: PullRequestMergeability,
) -> Option<(&'static str, StatusRole)> {
    match mergeability {
        PullRequestMergeability::Mergeable => Some(("mergeable", StatusRole::Success)),
        PullRequestMergeability::Conflicting => Some(("conflicts", StatusRole::Error)),
        PullRequestMergeability::Computing | PullRequestMergeability::Unknown => None,
    }
}

const fn source_words(source: PullRequestLinkSource) -> &'static str {
    match source {
        PullRequestLinkSource::Manual => "linked by you",
        PullRequestLinkSource::Created => "opened here",
        PullRequestLinkSource::Checkout => "checked out",
        PullRequestLinkSource::Agent => "linked by the agent",
        PullRequestLinkSource::Unknown => "linked",
    }
}

/// What watching until `until` is called.
pub const fn until_word(until: PullRequestWatchUntil) -> &'static str {
    match until {
        PullRequestWatchUntil::Checks => "checks",
        PullRequestWatchUntil::Merged => "merged",
        PullRequestWatchUntil::Unknown => "unknown",
    }
}

/// What a reference to an issue names.
enum IssueNamed {
    Url(String),
    /// Its number, in the repository named or in the Workspace's own.
    Number(Option<String>, String),
}

fn issue_named(reference: &str) -> Option<IssueNamed> {
    let reference = reference.trim();
    if reference.contains("://") {
        return Some(IssueNamed::Url(reference.to_owned()));
    }
    let (scope, number) = match reference.rsplit_once('#') {
        Some((scope, number)) => (Some(scope.trim()).filter(|scope| !scope.is_empty()), number),
        None => (None, reference),
    };
    let number = number.trim();
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| IssueNamed::Number(scope.map(str::to_owned), number.to_owned()))
}

impl PullRequestWork {
    /// Opens the list of what `links` says a Session links, on the pull
    /// request it is told by, and reads afresh how each stands.
    pub fn open_links(&mut self, links: &SessionLinks) {
        self.put_away_sheet();
        let selected = primary_pull_request(&links.pull_requests)
            .map(|link| LinkKey::PullRequest(link.pull_request.clone()))
            .or_else(|| links.keys().into_iter().next());
        self.sheet = Some(WorkSheet::Links(LinksSheet {
            session: links.session.clone(),
            selected,
            expanded: BTreeSet::new(),
            form: None,
        }));
        self.reread_links(links);
    }

    /// Reads how everything listed stands now.
    pub fn reread_links(&mut self, links: &SessionLinks) {
        let origin = links.session.origin.clone();
        self.statuses_wanted.push((
            origin.clone(),
            links
                .pull_requests
                .iter()
                .map(|link| link.pull_request.clone())
                .collect(),
        ));
        if !links.issues.is_empty() {
            let issues = links.issues.iter().map(|link| link.issue.clone()).collect();
            self.ask(
                &origin,
                Pending::IssueStatuses(origin.clone()),
                WorkRequest::IssueStatuses(IssueStatusesRequest { issues }),
            );
        }
        let expanded = match &self.sheet {
            Some(WorkSheet::Links(sheet)) => sheet.expanded.iter().cloned().collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        for pull_request in expanded {
            self.read_checks(links, &pull_request);
        }
    }

    fn links_sheet(&mut self) -> Option<&mut LinksSheet> {
        match &mut self.sheet {
            Some(WorkSheet::Links(sheet)) => Some(sheet),
            _ => None,
        }
    }

    /// Which of `links` the list stands on: the one chosen while it is linked,
    /// and otherwise the first.
    fn selected_link(&self, links: &SessionLinks) -> Option<LinkKey> {
        let Some(WorkSheet::Links(sheet)) = &self.sheet else {
            return None;
        };
        let keys = links.keys();
        sheet
            .selected
            .clone()
            .filter(|selected| keys.contains(selected))
            .or_else(|| keys.into_iter().next())
    }

    /// Moves the list's focus `by` rows, stopping at its ends.
    pub fn move_link_focus(&mut self, links: &SessionLinks, by: isize) {
        let keys = links.keys();
        let at = self
            .selected_link(links)
            .and_then(|selected| keys.iter().position(|key| *key == selected))
            .unwrap_or(0);
        let to = at
            .saturating_add_signed(by)
            .min(keys.len().saturating_sub(1));
        self.focus_link(keys.get(to).cloned());
    }

    /// Stands the list on `key`.
    pub fn focus_link(&mut self, key: Option<LinkKey>) {
        if let Some(sheet) = self.links_sheet() {
            sheet.selected = key;
        }
    }

    /// The pull requests listed, in the order they were linked.
    pub fn pull_request_cards(&self, links: &SessionLinks) -> Vec<PullRequestCard> {
        let selected = self.selected_link(links);
        let now = self.now();
        links
            .pull_requests
            .iter()
            .map(|link| {
                let key = LinkKey::PullRequest(link.pull_request.clone());
                let snapshot = link.snapshot.as_ref();
                let look = PullRequestLook::of(snapshot);
                let under_way = snapshot.filter(|_| look.is_under_way());
                let shown = matches!(&self.sheet, Some(WorkSheet::Links(sheet))
                    if sheet.expanded.contains(&link.pull_request));
                PullRequestCard {
                    pull_request: link.pull_request.clone(),
                    look,
                    title: snapshot
                        .map(|snapshot| plain::one_line(&snapshot.title))
                        .unwrap_or_default(),
                    source: source_words(link.source),
                    branches: snapshot.map(|snapshot| {
                        (
                            plain::one_line(&snapshot.head_branch),
                            plain::one_line(&snapshot.base_branch),
                        )
                    }),
                    checks: snapshot.and_then(|snapshot| checks_words(snapshot.checks_state)),
                    review: under_way.and_then(|snapshot| review_words(snapshot.review_decision)),
                    mergeability: under_way
                        .and_then(|snapshot| mergeability_words(snapshot.mergeability)),
                    watch: WatchReading::of(
                        link,
                        links.holding_since.get(&link.pull_request).copied(),
                        now,
                    ),
                    expanded: shown.then(|| self.checks_reading(links, link)),
                    focused: selected.as_ref() == Some(&key),
                    changing: self.is_changing_link(&links.session, &key),
                }
            })
            .collect()
    }

    fn checks_reading(&self, links: &SessionLinks, link: &SessionPullRequestLink) -> ChecksReading {
        let at = (links.session.origin.clone(), link.pull_request.clone());
        let Some(held) = self.checks.get(&at) else {
            return ChecksReading::Reading;
        };
        match (&held.checks, &held.failure) {
            (Some(checks), _) => ChecksReading::Checks(
                checks
                    .iter()
                    .map(|check| {
                        let (word, role) = check_words(check.state);
                        CheckRow {
                            name: plain::one_line(&check.name),
                            state: check.state,
                            word,
                            role,
                            required: check.required,
                        }
                    })
                    .collect(),
            ),
            (None, Some(failure)) if held.reading.is_none() => ChecksReading::Unknown(
                failure
                    .guidance(
                        &links.session.origin,
                        Some(&link.pull_request.host),
                        self.now(),
                    )
                    .message,
            ),
            _ => ChecksReading::Reading,
        }
    }

    /// The issues listed, in the order they were linked.
    pub fn issue_cards(&self, links: &SessionLinks) -> Vec<IssueCard> {
        let selected = self.selected_link(links);
        links
            .issues
            .iter()
            .map(|link| {
                let key = LinkKey::Issue(link.issue.clone());
                let state = self
                    .issue_states
                    .get(&(links.session.origin.clone(), link.issue.normalized()));
                IssueCard {
                    issue: link.issue.clone(),
                    key: plain::one_line(&link.display_key),
                    title: plain::one_line(&link.title),
                    state: state.map(|state| {
                        (
                            plain::one_line(&state.name),
                            state.category == shaman_protocol::IssueStateCategory::Open,
                        )
                    }),
                    focused: selected.as_ref() == Some(&key),
                    changing: self.is_changing_link(&links.session, &key),
                }
            })
            .collect()
    }

    fn is_changing_link(&self, session: &SessionReference, key: &LinkKey) -> bool {
        self.changing
            .get(session)
            .is_some_and(|(_, change)| change.is_of(key))
    }

    /// When something the list says next reads differently of its own accord.
    pub(super) fn links_change_at(&self, links: &SessionLinks) -> Option<SessionTimestamp> {
        let now = self.now();
        links
            .pull_requests
            .iter()
            .filter_map(|link| {
                WatchReading::of(
                    link,
                    links.holding_since.get(&link.pull_request).copied(),
                    now,
                )
                .changes_at
            })
            .min()
    }

    /// Carries out `act` on the row the list stands on.
    pub fn act_on_link(&mut self, links: &SessionLinks, act: LinkAct) -> WorkOutcome {
        self.notice = None;
        let Some(key) = self.selected_link(links) else {
            return WorkOutcome::Nothing;
        };
        match (act, key) {
            (LinkAct::Open, LinkKey::PullRequest(named)) => {
                let page = links
                    .pull_request(&named)
                    .and_then(|link| link.url.as_deref())
                    .and_then(plain::web_url)
                    .map_or_else(|| named.page(), str::to_owned);
                return WorkOutcome::OpenLink(page);
            }
            (LinkAct::Open, LinkKey::Issue(issue)) => {
                return WorkOutcome::OpenIssue(IssueAt::new(links.session.origin.clone(), &issue));
            }
            (LinkAct::Unlink, key) => self.unlink(links, key),
            (LinkAct::Watch, LinkKey::PullRequest(named)) => {
                match links.pull_request(&named).and_then(|link| link.watch) {
                    Some(_) => self.unwatch(links, &named),
                    None => self.watch(links, &named, Some(PullRequestWatchUntil::Checks)),
                }
            }
            (LinkAct::Until, LinkKey::PullRequest(named)) => {
                let until = links
                    .pull_request(&named)
                    .and_then(|link| link.watch)
                    .map(|watch| watch.until);
                let until = match until {
                    Some(PullRequestWatchUntil::Merged) => PullRequestWatchUntil::Checks,
                    Some(_) => PullRequestWatchUntil::Merged,
                    None => {
                        self.say("Watch it first, then choose until when", StatusRole::Info);
                        return WorkOutcome::Nothing;
                    }
                };
                self.watch(links, &named, Some(until));
            }
            (LinkAct::Checks, LinkKey::PullRequest(named)) => {
                let Some(sheet) = self.links_sheet() else {
                    return WorkOutcome::Nothing;
                };
                if !sheet.expanded.remove(&named) {
                    sheet.expanded.insert(named.clone());
                    self.read_checks(links, &named);
                }
            }
            // An issue is neither watched nor checked.
            (LinkAct::Watch | LinkAct::Until | LinkAct::Checks, LinkKey::Issue(_)) => {}
        }
        WorkOutcome::Nothing
    }

    /// Reads the checks shown again where their pull request says they have
    /// moved since they were read.
    pub(crate) fn follow_checks(&mut self, links: &SessionLinks) {
        let Some(WorkSheet::Links(sheet)) = &self.sheet else {
            return;
        };
        let moved = links
            .pull_requests
            .iter()
            .filter(|link| sheet.expanded.contains(&link.pull_request))
            .filter(|link| {
                let at = (links.session.origin.clone(), link.pull_request.clone());
                let stands = link.snapshot.as_ref().map(|snapshot| snapshot.checks_state);
                self.checks.get(&at).is_some_and(|held| {
                    held.reading.is_none() && stands.is_some() && held.stood != stands
                })
            })
            .map(|link| link.pull_request.clone())
            .collect::<Vec<_>>();
        for pull_request in moved {
            self.read_checks(links, &pull_request);
        }
    }

    fn read_checks(&mut self, links: &SessionLinks, pull_request: &PullRequestRef) {
        let next = self.asked + 1;
        let origin = links.session.origin.clone();
        let at = (origin.clone(), pull_request.clone());
        let held = self.checks.entry(at.clone()).or_default();
        if held.reading.is_some() {
            return;
        }
        held.reading = Some(next);
        held.asked = next;
        held.stood = links
            .pull_request(pull_request)
            .and_then(|link| link.snapshot.as_ref())
            .map(|snapshot| snapshot.checks_state);
        self.ask(
            &origin,
            Pending::Checks(at),
            WorkRequest::Checks {
                pull_requests: vec![pull_request.clone()],
            },
        );
        while self.checks.len() > CHECKS_KEPT {
            let Some(oldest) = self
                .checks
                .iter()
                .min_by_key(|(_, held)| held.asked)
                .map(|(at, _)| at.clone())
            else {
                return;
            };
            self.checks.remove(&oldest);
        }
    }

    pub(super) fn take_checks(
        &mut self,
        id: u64,
        at: &(shaman_protocol::Outlook, PullRequestRef),
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let Some(held) = self
            .checks
            .get_mut(at)
            .filter(|held| held.reading == Some(id))
        else {
            return;
        };
        held.reading = None;
        match answered!(result, Checks) {
            Ok(read) => {
                let status = read.statuses.into_iter().next();
                let problem = status.as_ref().and_then(|status| status.problem.clone());
                let checks = status.and_then(|status| status.checks);
                held.failure = match (&checks, problem) {
                    (Some(_), _) => None,
                    (None, Some(problem)) => Some(WorkFailure {
                        forge: Some(*problem),
                        ..WorkFailure::default()
                    }),
                    // A Server from before checks were read by name says
                    // nothing of them.
                    (None, None) => Some(WorkFailure::said(match at.0.remote_name() {
                        Some(remote) => {
                            format!("its checks aren't listed there — update Shaman on {remote}")
                        }
                        None => "its checks could not be listed".to_owned(),
                    })),
                };
                if checks.is_some() {
                    held.checks = checks;
                }
            }
            Err(failure) => held.failure = Some(failure),
        }
    }

    pub(super) fn take_issue_statuses(
        &mut self,
        origin: &shaman_protocol::Outlook,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        // An issue whose tracker does not say is shown without a state.
        let Ok(read) = answered!(result, IssueStatuses) else {
            return;
        };
        for status in read.statuses {
            if let Some(state) = status.state {
                let at = (origin.clone(), status.issue.normalized());
                self.issue_states.insert(at, state);
            }
        }
    }

    /// Asks for `change` of a Session's links, unless another is under way,
    /// which is said.
    fn change_links(
        &mut self,
        session: &SessionReference,
        change: LinkChange,
        request: WorkRequest,
    ) -> Option<u64> {
        if self.changing.contains_key(session) {
            self.say(ANOTHER_LINK_CHANGE, StatusRole::Warning);
            return None;
        }
        let id = self.ask(&session.origin, Pending::Links(session.clone()), request);
        self.changing.insert(session.clone(), (id, change));
        Some(id)
    }

    fn unlink(&mut self, links: &SessionLinks, key: LinkKey) {
        let session_id = links.session.session_id;
        let request = match &key {
            LinkKey::PullRequest(pull_request) => WorkRequest::UnlinkPullRequest {
                session_id,
                request: UnlinkPullRequestRequest {
                    pull_request: pull_request.clone(),
                },
            },
            LinkKey::Issue(issue) => WorkRequest::UnlinkIssue {
                session_id,
                request: UnlinkSessionIssueRequest {
                    issue: issue.clone(),
                },
            },
        };
        self.change_links(&links.session, LinkChange::Unlink(key), request);
    }

    /// Watches `pull_request` until `until`, or, where it is watched already,
    /// changes until when. One the Session does not link is linked first by
    /// its Server.
    pub fn watch(
        &mut self,
        links: &SessionLinks,
        pull_request: &PullRequestRef,
        until: Option<PullRequestWatchUntil>,
    ) {
        self.change_links(
            &links.session,
            LinkChange::Watch(pull_request.clone(), until),
            WorkRequest::Watch {
                session_id: links.session.session_id,
                request: WatchPullRequestRequest {
                    pull_request: pull_request.clone(),
                    until,
                },
            },
        );
    }

    /// Watches `pull_request` no more. It stays linked.
    pub fn unwatch(&mut self, links: &SessionLinks, pull_request: &PullRequestRef) {
        self.change_links(
            &links.session,
            LinkChange::Unwatch(pull_request.clone()),
            WorkRequest::Unwatch {
                session_id: links.session.session_id,
                request: UnwatchPullRequestRequest {
                    pull_request: pull_request.clone(),
                },
            },
        );
    }

    /// Opens the field taking what to link next.
    pub fn open_link_form(&mut self) {
        self.notice = None;
        if let Some(sheet) = self.links_sheet() {
            sheet.form = Some(LinkForm::default());
        }
    }

    /// Turns the field to the other kind.
    pub fn switch_link_kind(&mut self) {
        if let Some(form) = self.links_sheet().and_then(|sheet| sheet.form.as_mut())
            && !matches!(form.step, Some(LinkStep::Linking(_)))
        {
            form.kind = match form.kind {
                LinkKind::PullRequest => LinkKind::Issue,
                LinkKind::Issue => LinkKind::PullRequest,
            };
            form.step = None;
            form.problem = None;
        }
    }

    /// What is written in the field changed: whatever it named before is
    /// looked for no more. A whole address says itself which kind it is of.
    pub(super) fn write_reference(&mut self, text: String) {
        let Some(form) = self.links_sheet().and_then(|sheet| sheet.form.as_mut()) else {
            return;
        };
        if matches!(form.step, Some(LinkStep::Linking(_))) {
            return;
        }
        form.reference = plain::drawn(&text).into_owned();
        form.step = None;
        form.problem = None;
        if form.reference.contains("://") {
            if PullRequestRef::of_page(&form.reference).is_some() {
                form.kind = LinkKind::PullRequest;
            } else if form.reference.contains("/issues/") {
                form.kind = LinkKind::Issue;
            }
        }
    }

    /// Links what the field names, finding it first where its number alone
    /// does not say where it is.
    pub fn submit_link(&mut self, links: &SessionLinks) {
        let Some(form) = self.links_sheet().and_then(|sheet| sheet.form.clone()) else {
            return;
        };
        if form.is_under_way() {
            return;
        }
        let reference = form.reference.trim().to_owned();
        if reference.is_empty() {
            return self.refuse_link("Write which one to link first");
        }
        match form.kind {
            LinkKind::PullRequest => {
                if let Some(named) = PullRequestRef::of_page(&reference) {
                    return self.link_pull_request(links, named);
                }
                let Some(directory) = links.directory.clone() else {
                    return self.refuse_link(
                        "This session isn't in a Git repository — give the pull request's URL",
                    );
                };
                let id = self.ask(
                    &links.session.origin,
                    Pending::LinkNamed(links.session.clone()),
                    WorkRequest::ResolvePullRequest(ResolvePullRequestRequest {
                        directory,
                        reference,
                    }),
                );
                self.set_link_step(LinkStep::Finding(id));
            }
            LinkKind::Issue => {
                let request = match issue_named(&reference) {
                    Some(IssueNamed::Url(url)) => WorkRequest::ResolveIssueUrl(url),
                    Some(IssueNamed::Number(..)) => WorkRequest::IssueScopes,
                    None => {
                        return self.refuse_link("That names no issue — write #123 or its URL");
                    }
                };
                let id = self.ask(
                    &links.session.origin,
                    Pending::LinkNamed(links.session.clone()),
                    request,
                );
                self.set_link_step(LinkStep::Finding(id));
            }
        }
    }

    fn set_link_step(&mut self, step: LinkStep) {
        if let Some(form) = self.links_sheet().and_then(|sheet| sheet.form.as_mut()) {
            form.step = Some(step);
            form.problem = None;
        }
    }

    fn refuse_link(&mut self, why: impl Into<String>) {
        self.fail_link(WorkFailure::said(why), None);
    }

    fn fail_link(&mut self, failure: WorkFailure, host: Option<&str>) {
        let now = self.now();
        if let Some(sheet) = self.links_sheet() {
            let origin = sheet.session.origin.clone();
            if let Some(form) = sheet.form.as_mut() {
                form.step = None;
                form.problem = Some(Box::new(failure.guidance(&origin, host, now)));
            }
        }
    }

    fn link_pull_request(&mut self, links: &SessionLinks, named: PullRequestRef) {
        if links.pull_request(&named).is_some() {
            return self.refuse_link(format!("#{} is linked already", named.number));
        }
        let url = Some(named.page());
        let id = self.change_links(
            &links.session,
            LinkChange::Link,
            WorkRequest::LinkPullRequest {
                session_id: links.session.session_id,
                request: LinkPullRequestRequest {
                    pull_request: named,
                    url,
                    source: PullRequestLinkSource::Manual,
                },
            },
        );
        match id {
            Some(id) => self.set_link_step(LinkStep::Linking(id)),
            None => self.refuse_link(ANOTHER_LINK_CHANGE),
        }
    }

    fn link_issue(&mut self, links: &SessionLinks, issue: IssueRef) {
        let normalized = issue.normalized();
        if links
            .issues
            .iter()
            .any(|link| link.issue.normalized() == normalized)
        {
            return self.refuse_link("That issue is linked already");
        }
        let id = self.change_links(
            &links.session,
            LinkChange::Link,
            WorkRequest::LinkIssue {
                session_id: links.session.session_id,
                request: Box::new(LinkSessionIssueRequest {
                    link: IssueLinkRequest {
                        issue,
                        display_key: None,
                        title: None,
                        url: None,
                    },
                    source: IssueLinkSource::Manual,
                }),
            },
        );
        match id {
            Some(id) => self.set_link_step(LinkStep::Linking(id)),
            None => self.refuse_link(ANOTHER_LINK_CHANGE),
        }
    }

    /// Takes what a reference was found to name, where it is still the one
    /// written.
    pub(super) fn take_link_named(
        &mut self,
        id: u64,
        links: Option<&SessionLinks>,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let Some(form) = self
            .links_sheet()
            .and_then(|sheet| sheet.form.as_mut())
            .filter(|form| form.step == Some(LinkStep::Finding(id)))
        else {
            return;
        };
        form.step = None;
        let reference = form.reference.clone();
        let Some(links) = links else {
            return self.refuse_link("That session is no longer open");
        };
        match result {
            Ok(WorkResponse::PullRequest(found)) => {
                self.link_pull_request(links, found.pull_request);
            }
            Ok(WorkResponse::IssueUrl(found)) => self.link_issue(links, found.issue),
            Ok(WorkResponse::IssueScopes(scopes)) => {
                match issue_in(&scopes, &links.workspace, &reference) {
                    Ok(issue) => self.link_issue(links, issue),
                    Err(why) => self.refuse_link(why),
                }
            }
            Ok(_) => self.refuse_link("The server answered something else"),
            Err(failure) => self.fail_link(failure, None),
        }
    }

    /// Takes what a change of a Session's links came to. What it leaves is
    /// heard as every change of them is.
    pub(super) fn take_link_change(
        &mut self,
        id: u64,
        session: &SessionReference,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let Some((_, change)) = self
            .changing
            .get(session)
            .filter(|(asked, _)| *asked == id)
            .cloned()
        else {
            return;
        };
        self.changing.remove(session);
        let linking = self
            .links_sheet()
            .and_then(|sheet| sheet.form.as_ref())
            .is_some_and(|form| form.step == Some(LinkStep::Linking(id)));
        match result {
            Ok(answer) => {
                if linking && let Some(sheet) = self.links_sheet() {
                    sheet.form = None;
                }
                self.say_what_links_came_to(&change, &answer);
            }
            Err(failure) if linking => self.fail_link(failure, None),
            Err(failure) => {
                let host = match &change {
                    LinkChange::Watch(named, _) | LinkChange::Unwatch(named) => {
                        Some(named.host.clone())
                    }
                    _ => None,
                };
                let guidance = failure.guidance(&session.origin, host.as_deref(), self.now());
                self.say(guidance.message, guidance.role);
            }
        }
    }

    fn say_what_links_came_to(&mut self, change: &LinkChange, answer: &WorkResponse) {
        let said = match (change, answer) {
            (LinkChange::Watch(named, _), WorkResponse::Watched(watched))
                if watched.already_ended_state.is_some() =>
            {
                let ended = match watched.already_ended_state {
                    Some(PullRequestState::Merged) => "merged",
                    _ => "closed",
                };
                self.say(
                    format!(
                        "#{} is {ended} already, so there's nothing left to watch",
                        named.number
                    ),
                    StatusRole::Info,
                );
                return;
            }
            (LinkChange::Watch(named, until), _) => match until {
                Some(PullRequestWatchUntil::Merged) => {
                    format!("Watching #{} until it's merged", named.number)
                }
                _ => format!("Watching #{} until its checks finish", named.number),
            },
            (LinkChange::Unwatch(named), _) => format!("Stopped watching #{}", named.number),
            (LinkChange::Unlink(LinkKey::PullRequest(named)), _) => {
                format!("Unlinked #{}", named.number)
            }
            (LinkChange::Unlink(LinkKey::Issue(_)), _) => "Unlinked the issue".to_owned(),
            (LinkChange::Link, _) => "Linked to this session".to_owned(),
        };
        self.say(said, StatusRole::Success);
    }

    /// Steps back from the field, or closes the list. A change under way goes
    /// on.
    pub(super) fn step_back_from_links(&mut self) {
        let had_form = self
            .links_sheet()
            .is_some_and(|sheet| sheet.form.take().is_some());
        if !had_form {
            self.sheet = None;
        }
    }

    pub(super) fn link_field(&self) -> Option<(WorkField, &str)> {
        match &self.sheet {
            Some(WorkSheet::Links(LinksSheet {
                form: Some(form), ..
            })) => Some((WorkField::LinkReference, &form.reference)),
            _ => None,
        }
    }

    pub(super) fn forget_owed_links(&mut self) {
        for held in self.checks.values_mut() {
            held.reading = None;
        }
    }
}

/// The issue `reference` names by its number among `scopes`: in the
/// repository it names, or else in the one `workspace`'s issues are kept in.
fn issue_in(
    scopes: &IssueScopes,
    workspace: &WorkspaceId,
    reference: &str,
) -> Result<IssueRef, String> {
    let Some(IssueNamed::Number(named, key)) = issue_named(reference) else {
        return Err("That names no issue — write #123 or its URL".to_owned());
    };
    let of_workspace = |entry: &&shaman_protocol::IssueScopeEntry| entry.workspace_id == *workspace;
    let entry = match &named {
        Some(named) => scopes
            .scopes
            .iter()
            .filter(|entry| entry.scope.scope.eq_ignore_ascii_case(named))
            .max_by_key(|entry| of_workspace(entry)),
        None => scopes
            .scopes
            .iter()
            .filter(of_workspace)
            .max_by_key(|entry| entry.primary),
    };
    let entry = entry.ok_or_else(|| match named {
        Some(named) => format!(
            "{} isn't a repository of any workspace here — give the issue's URL",
            plain::one_line(&named)
        ),
        None => "This workspace has no issues to look in — give the issue's URL".to_owned(),
    })?;
    Ok(IssueRef {
        tracker: entry.scope.tracker,
        host: entry.scope.host.clone(),
        site: entry.scope.site.clone(),
        scope: entry.scope.scope.clone(),
        key,
        connection_id: entry.scope.connection_id.clone(),
    })
}

/// The states held of issues, so the parent need not name their type.
pub(super) type IssueStates = BTreeMap<(shaman_protocol::Outlook, IssueRef), IssueState>;
