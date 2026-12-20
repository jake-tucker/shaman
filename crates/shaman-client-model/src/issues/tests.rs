use std::{collections::BTreeMap, path::PathBuf};

use shaman_protocol::{
    HiddenWorkspace, IssueCandidates, IssueCapabilities, IssueComment, IssueCommentPage,
    IssueDetail, IssueErrorKind, IssueEvent, IssueEventKind, IssueExternalTemplate, IssueFilter,
    IssueLabel, IssueLinkSource, IssueLinkedSession, IssueLinkedSessions, IssueLinkedSessionsEntry,
    IssueListError, IssueListSort, IssueListState, IssueListing, IssueReactionGroup,
    IssueReactionKind, IssueReactions, IssueSavedView, IssueSavedViews, IssueScopeEntry,
    IssueScopeRef, IssueScopes, IssueState, IssueStateCategory, IssueStateOption, IssueSummary,
    IssueTemplate, IssueTemplates, IssueTrackerKind, IssueUrlPattern, IssueUser,
    IssueViewerPermissions, Outlook, ResolvedIssueUrl, SessionId, SessionIssueLink,
    SessionIssueLinks, SessionReference, SessionTimestamp, Workspace,
};

use super::*;
use crate::forge_guidance::SHOWING_CACHED_DATA;

const NOW: u64 = 1_000_000_000;

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

fn scope(scope: &str) -> IssueScopeRef {
    IssueScopeRef {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        site: String::new(),
        scope: scope.to_owned(),
        connection_id: None,
    }
}

fn workspace(name: &str) -> Workspace {
    Workspace::directory(PathBuf::from("work").join(name))
}

fn user(login: &str) -> IssueUser {
    IssueUser {
        id: format!("id-{login}"),
        login: login.to_owned(),
        name: None,
        avatar_url: None,
    }
}

fn label(name: &str) -> IssueLabel {
    IssueLabel {
        name: name.to_owned(),
        color: None,
        description: None,
    }
}

/// Issue `key` of `repository`, last changed `updated` after the beginning.
fn summary(repository: &str, key: &str, updated: u64) -> IssueSummary {
    IssueSummary {
        relationships: None,
        issue: scope(repository).issue(key),
        display_key: format!("#{key}"),
        title: format!("Issue {key}"),
        state: open(),
        url: format!("https://github.com/{repository}/issues/{key}"),
        author: Some(user("ada")),
        labels: Vec::new(),
        assignees: Vec::new(),
        comment_count: 0,
        created_at: SessionTimestamp(1_000 - updated.min(1_000)),
        updated_at: SessionTimestamp(updated),
        writable: true,
    }
}

fn open() -> IssueState {
    IssueState {
        category: IssueStateCategory::Open,
        name: "Open".to_owned(),
        close_reason: None,
    }
}

fn closed() -> IssueState {
    IssueState {
        category: IssueStateCategory::Closed,
        name: "Closed".to_owned(),
        close_reason: Some("completed".to_owned()),
    }
}

fn comment(id: &str, at: u64) -> IssueComment {
    IssueComment {
        id: id.to_owned(),
        author: Some(user("lin")),
        body: format!("Comment {id}"),
        created_at: SessionTimestamp(at),
        updated_at: None,
        url: None,
        internal: false,
        reactions: Vec::new(),
    }
}

fn detail(summary: IssueSummary) -> IssueDetail {
    let state = |name: &str, category, current| IssueStateOption {
        name: name.to_owned(),
        category,
        close_reason: None,
        current,
    };
    let is_open = summary.state.category == IssueStateCategory::Open;
    IssueDetail {
        body: "What is wrong".to_owned(),
        states: vec![
            state("Open", IssueStateCategory::Open, is_open),
            state("Completed", IssueStateCategory::Closed, !is_open),
        ],
        capabilities: IssueCapabilities {
            labels: true,
            assignees: true,
            reactions: true,
            comments: true,
            templates: true,
            rich_text_edit: true,
            assignee_search: false,
            sub_issues: true,
            dependencies: true,
        },
        viewer_permissions: IssueViewerPermissions {
            can_edit: summary.writable,
            can_comment: summary.writable,
            can_set_state: summary.writable,
            can_label: summary.writable,
            can_assign: summary.writable,
            can_react: summary.writable,
            can_edit_relationships: summary.writable,
        },
        comment_audiences: Vec::new(),
        linked_pull_requests: Vec::new(),
        reactions: Vec::new(),
        comments: Vec::new(),
        comments_cursor: None,
        timeline: Vec::new(),
        closed_at: None,
        relationship_errors: Vec::new(),
        summary,
    }
}

fn failure(kind: IssueErrorKind, message: &str) -> IssueFailure {
    IssueFailure::new(Some(kind), message)
}

fn rate_limited(retry_at: u64) -> IssueErrorKind {
    IssueErrorKind::RateLimited {
        retry_at: Some(SessionTimestamp(retry_at)),
        secondary: false,
    }
}

/// Servers answering the browser, each by what the test has it hold.
struct Desk {
    issues: IssuesBrowser,
    /// Asks not yet answered, in order.
    asked: Vec<IssuesAsk>,
}

impl Desk {
    /// A browser paired with `remotes` and come to, nothing yet answered.
    fn arrive(remotes: &[&str]) -> Self {
        let mut issues = IssuesBrowser::default();
        issues.tick(SessionTimestamp(NOW));
        issues.arrive(remotes.iter().map(|name| (*name).to_owned()));
        let mut desk = Self {
            issues,
            asked: Vec::new(),
        };
        desk.gather();
        desk
    }

    fn gather(&mut self) {
        self.asked.extend(self.issues.take_asks());
    }

    /// Takes the first ask not yet answered that `is` picks out.
    fn take(&mut self, is: impl Fn(&IssuesAsk) -> bool) -> Option<IssuesAsk> {
        self.gather();
        let at = self.asked.iter().position(is)?;
        Some(self.asked.remove(at))
    }

    fn expect(&mut self, what: &str, is: impl Fn(&IssuesAsk) -> bool) -> IssuesAsk {
        self.take(is)
            .unwrap_or_else(|| panic!("{what} is asked for, of {:?}", self.asked))
    }

    fn answer(&mut self, ask: &IssuesAsk, response: IssuesResponse) {
        self.settle(ask, Ok(response));
    }

    fn settle(&mut self, ask: &IssuesAsk, result: Result<IssuesResponse, IssueFailure>) {
        self.issues.take_answer(IssuesAnswer { id: ask.id, result });
        self.gather();
    }

    fn listing_ask(&mut self, origin: &Outlook) -> IssuesAsk {
        self.expect("a listing", |ask| {
            ask.origin == *origin && matches!(ask.request, IssuesRequest::List(_))
        })
    }

    /// Answers `origin`'s listing with `entries`.
    fn lists(&mut self, origin: &Outlook, entries: Vec<IssueSummary>) {
        let ask = self.listing_ask(origin);
        self.answer(
            &ask,
            IssuesResponse::List(IssueListing {
                entries,
                ..IssueListing::default()
            }),
        );
    }

    /// Answers `origin`'s Workspaces, each by its name and the repositories
    /// it tracks issues in, the first its primary.
    fn holds(&mut self, origin: &Outlook, workspaces: &[(&str, &[&str])]) {
        let held = workspaces
            .iter()
            .map(|(name, _)| workspace(name))
            .collect::<Vec<_>>();
        let scopes = workspaces
            .iter()
            .zip(&held)
            .flat_map(|((_, repositories), workspace)| {
                repositories
                    .iter()
                    .enumerate()
                    .map(|(place, repository)| IssueScopeEntry {
                        scope: scope(repository),
                        workspace_id: workspace.id.clone(),
                        primary: place == 0,
                        remote: None,
                        issues_enabled: Some(!repository.starts_with("fork/")),
                        writable: true,
                    })
            })
            .collect();
        let ask = self.expect("the workspaces", |ask| {
            ask.origin == *origin && ask.request == IssuesRequest::Workspaces
        });
        self.answer(&ask, IssuesResponse::Workspaces(held));
        let ask = self.expect("the scopes", |ask| {
            ask.origin == *origin && ask.request == IssuesRequest::Scopes
        });
        self.answer(
            &ask,
            IssuesResponse::Scopes(IssueScopes {
                scopes,
                url_patterns: vec![IssueUrlPattern {
                    tracker: IssueTrackerKind::GitHub,
                    host: "github.com".to_owned(),
                    pattern: "https://github.com/{scope}/issues/{key}".to_owned(),
                }],
            }),
        );
    }

    /// Answers which protocol `studio` speaks.
    fn speaks(&mut self, protocol: Option<u32>) {
        let ask = self.expect("what the Remote speaks", |ask| {
            ask.origin == studio() && ask.request == IssuesRequest::Speaks
        });
        self.answer(&ask, IssuesResponse::Speaks(protocol));
    }

    /// The failure the open sheet says, where one does.
    fn sheet_failure(&self) -> Option<&str> {
        match self.issues.sheet()? {
            IssuesSheet::Comment(sheet) => sheet.failure.as_deref(),
            IssuesSheet::Edit(sheet) => sheet.failure.as_deref(),
            IssuesSheet::Link(sheet) => sheet.failure.as_deref(),
            IssuesSheet::Create(sheet) => sheet.failure.as_deref(),
            _ => None,
        }
    }

    fn detail_ask(&mut self, key: &str) -> IssuesAsk {
        self.expect("the issue", |ask| {
            matches!(&ask.request, IssuesRequest::Detail(request) if request.issue.key == key)
        })
    }

    fn reads(&mut self, detail: IssueDetail) {
        let ask = self.detail_ask(&detail.summary.issue.key.clone());
        self.answer(&ask, IssuesResponse::Detail(Box::new(detail)));
    }

    fn keys(&self) -> Vec<String> {
        self.issues
            .rows()
            .into_iter()
            .map(|row| row.summary.display_key)
            .collect()
    }

    fn detail(&self) -> &IssueDetail {
        self.issues
            .reading()
            .and_then(|reading| reading.detail)
            .expect("the issue is read whole")
    }

    fn notice(&self) -> &str {
        self.issues
            .notice()
            .map_or("", |notice| notice.text.as_str())
    }

    /// The only ask changing anything, of those not yet answered.
    fn change_ask(&mut self) -> IssuesAsk {
        self.expect("a change", |ask| {
            matches!(
                ask.request,
                IssuesRequest::Update(_)
                    | IssuesRequest::SetState(_)
                    | IssuesRequest::Comment(_)
                    | IssuesRequest::React(_)
            )
        })
    }
}

/// A browser on this machine alone, issue `12` of `acme/widgets` read whole.
fn on_an_issue() -> Desk {
    reading(detail(summary("acme/widgets", "12", 500)))
}

fn reading(whole: IssueDetail) -> Desk {
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("widgets", &["acme/widgets"])]);
    desk.lists(&Outlook::Local, vec![whole.summary.clone()]);
    desk.reads(whole);
    desk
}

#[test]
fn everywhere_lists_every_servers_issues_each_once_the_latest_changed_first() {
    let mut desk = Desk::arrive(&["studio", "attic"]);
    assert_eq!(desk.issues.standing(), InboxStanding::Reading);
    desk.lists(
        &Outlook::Local,
        vec![
            IssueSummary {
                writable: false,
                ..summary("Acme/Widgets", "12", 300)
            },
            summary("acme/gears", "7", 100),
        ],
    );
    // The same issue, however its Server spells it, and one of its own.
    desk.lists(
        &studio(),
        vec![
            summary("acme/widgets", "#12", 300),
            summary("acme/bolts", "3", 200),
        ],
    );
    let rows = desk.issues.rows();
    assert_eq!(
        rows.iter()
            .map(|row| (row.at.issue.key.as_str(), row.at.origin.clone()))
            .collect::<Vec<_>>(),
        [
            // The Server that may change it is the one it is reached through.
            ("12", studio()),
            ("3", studio()),
            ("7", Outlook::Local),
        ]
    );
    assert!(rows[0].selected, "the first stands selected");
    assert!(
        desk.issues.is_reading(),
        "the attic is yet to answer, and what did shows meanwhile"
    );
}

#[test]
fn an_origin_shows_its_own_issues_without_asking_again_for_what_is_held() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    desk.issues.cycle_origin();
    assert_eq!(desk.issues.scope().label(), "This machine");
    assert_eq!(desk.keys(), ["#1"]);
    desk.issues.cycle_origin();
    assert_eq!(desk.issues.scope().label(), "studio");
    assert_eq!(desk.keys(), ["#2"]);
    desk.issues.cycle_origin();
    assert_eq!(desk.issues.scope().label(), "Everywhere");
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none()
    );
}

#[test]
fn a_page_goes_on_from_each_parts_cursor_and_lists_nothing_twice() {
    let mut desk = Desk::arrive(&["studio"]);
    let ask = desk.listing_ask(&Outlook::Local);
    desk.answer(
        &ask,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "2", 20)],
            next_cursors: BTreeMap::from([("github.com#0".to_owned(), "abc".to_owned())]),
            ..IssueListing::default()
        }),
    );
    desk.lists(&studio(), vec![summary("acme/gears", "5", 50)]);
    assert!(desk.issues.offers_more());
    desk.issues.load_more();
    desk.issues.load_more();
    let more = desk.listing_ask(&Outlook::Local);
    let IssuesRequest::List(request) = &more.request else {
        unreachable!()
    };
    assert_eq!(
        request.cursors,
        BTreeMap::from([("github.com#0".to_owned(), "abc".to_owned())])
    );
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none(),
        "one page is asked for at a time, and none of a Server with no more"
    );
    desk.settle(
        &more,
        Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
    );
    assert_eq!(desk.keys(), ["#5", "#2"], "what is listed stands");
    assert_eq!(desk.issues.banners().len(), 1);
    desk.issues.load_more();
    let more = desk.listing_ask(&Outlook::Local);
    desk.answer(
        &more,
        IssuesResponse::List(IssueListing {
            entries: vec![
                summary("acme/widgets", "2", 20),
                summary("acme/widgets", "1", 10),
            ],
            ..IssueListing::default()
        }),
    );
    assert_eq!(desk.keys(), ["#5", "#2", "#1"]);
    assert!(!desk.issues.offers_more());
    assert!(desk.issues.banners().is_empty());
}

/// A cursor its Server says leads nowhere is asked with no more, though another
/// part could not be read and each that has more is asked for again.
#[test]
fn a_settled_cursor_is_dropped_though_another_part_failed() {
    let mut desk = Desk::arrive(&[]);
    let cursor = |key: &str| (key.to_owned(), "abc".to_owned());
    let listed = |next: &[&str], settled: &[&str], failed: bool| {
        IssuesResponse::List(IssueListing {
            next_cursors: next.iter().map(|key| cursor(key)).collect(),
            settled_cursors: settled.iter().map(|key| (*key).to_owned()).collect(),
            errors: failed
                .then(|| IssueListError {
                    tracker: IssueTrackerKind::GitHub,
                    host: "ghe.example.test".to_owned(),
                    scopes: vec!["acme/gears".to_owned()],
                    kind: IssueErrorKind::UpstreamUnavailable,
                    message: "down".to_owned(),
                })
                .into_iter()
                .collect(),
            ..IssueListing::default()
        })
    };
    let ask = desk.listing_ask(&Outlook::Local);
    desk.answer(&ask, listed(&["stale", "down"], &[], false));
    desk.issues.load_more();
    let more = desk.listing_ask(&Outlook::Local);
    desk.answer(&more, listed(&["fresh"], &["stale"], true));
    desk.issues.load_more();
    let more = desk.listing_ask(&Outlook::Local);
    let IssuesRequest::List(request) = &more.request else {
        unreachable!()
    };
    assert_eq!(
        request.cursors,
        BTreeMap::from([cursor("down"), cursor("fresh")])
    );
}

#[test]
fn a_remote_not_signed_in_says_so_above_what_the_rest_list() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    let ask = desk.listing_ask(&studio());
    let error = |scope: &str, kind| IssueListError {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        scopes: vec![scope.to_owned()],
        kind,
        message: "refused".to_owned(),
    };
    desk.answer(
        &ask,
        IssuesResponse::List(IssueListing {
            errors: vec![
                error("acme/gears", IssueErrorKind::NotConfigured),
                error("acme/bolts", IssueErrorKind::NotConfigured),
                error("acme/secret", IssueErrorKind::NotFound),
            ],
            ..IssueListing::default()
        }),
    );
    let banners = desk.issues.banners();
    assert_eq!(
        banners
            .iter()
            .map(|banner| banner.guidance.message.as_str())
            .collect::<Vec<_>>(),
        [
            "GitHub isn't signed in on studio — sign in with gh or add a token in studio's \
             settings",
            "acme/secret: GitHub has nothing there, or doesn't show it to the account signed in \
             on studio",
        ],
        "each reason is said once, and one repository's own names it"
    );
    assert_eq!(banners[0].guidance.action, None, "a remote is fixed there");
    assert_eq!(desk.issues.standing(), InboxStanding::Rows);
}

#[test]
fn nothing_signed_in_stands_in_the_lists_place_with_the_way_to_fix_it() {
    let mut desk = Desk::arrive(&[]);
    let ask = desk.listing_ask(&Outlook::Local);
    desk.settle(&ask, Err(failure(IssueErrorKind::NotConfigured, "none")));
    assert_eq!(desk.issues.standing(), InboxStanding::Blocked);
    let guidance = &desk.issues.banners()[0].guidance;
    assert_eq!(
        guidance_words(guidance, "[i]"),
        "GitHub isn't signed in on this machine · [i] Open Integrations settings or run gh auth login"
    );
    assert_eq!(
        desk.issues.act_on(guidance.action.unwrap()),
        IssuesOutcome::OpenIntegrationsSettings
    );
}

#[test]
fn a_server_not_answering_is_named_in_its_own_words() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, Vec::new());
    let ask = desk.listing_ask(&studio());
    desk.settle(&ask, Err(IssueFailure::new(None, "connection refused")));
    assert_eq!(
        desk.issues.banners()[0].guidance.message,
        "studio couldn't answer: connection refused"
    );
}

#[test]
fn an_empty_inbox_says_whether_there_is_anything_to_list() {
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("notes", &[])]);
    desk.lists(&Outlook::Local, Vec::new());
    assert_eq!(
        desk.issues.standing(),
        InboxStanding::Empty(
            "None of your workspaces has a repository whose issues can be read here"
        )
    );
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("widgets", &["acme/widgets"])]);
    desk.lists(&Outlook::Local, Vec::new());
    assert_eq!(
        desk.issues.standing(),
        InboxStanding::Empty("No issues match")
    );
}

#[test]
fn a_rate_limit_counts_down_over_what_was_last_read_and_reads_again_once_over() {
    let mut desk = on_an_issue();
    desk.issues.refresh();
    let ask = desk.listing_ask(&Outlook::Local);
    assert_eq!(desk.keys(), ["#12"], "what is held shows while it is read");
    desk.answer(
        &ask,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "12", 500)],
            errors: vec![IssueListError {
                tracker: IssueTrackerKind::GitHub,
                host: "github.com".to_owned(),
                scopes: vec!["acme/widgets".to_owned()],
                kind: rate_limited(NOW + 240_000),
                message: "spent".to_owned(),
            }],
            ..IssueListing::default()
        }),
    );
    let banner = &desk.issues.banners()[0].guidance;
    assert_eq!(banner.message, "GitHub rate limit reached — resuming in 4m");
    assert_eq!(banner.cached_cue, Some(SHOWING_CACHED_DATA));
    assert_eq!(
        desk.issues.countdown_changes_at(),
        Some(SessionTimestamp(NOW + 60_000)),
        "woken only as the minutes shown change"
    );
    desk.issues.tick(SessionTimestamp(NOW + 239_500));
    assert_eq!(
        desk.issues.banners()[0].guidance.message,
        "GitHub rate limit reached — resuming in 1s"
    );
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none()
    );
    desk.issues.tick(SessionTimestamp(NOW + 240_000));
    let ask = desk.listing_ask(&Outlook::Local);
    // A limit answered as already over is not asked after in a loop.
    desk.settle(&ask, Err(failure(rate_limited(NOW + 240_000), "spent")));
    desk.issues.tick(SessionTimestamp(NOW + 240_001));
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none()
    );
    assert_eq!(desk.issues.countdown_changes_at(), None);
}

#[test]
fn a_filter_drops_what_another_found_and_ignores_its_late_answer() {
    let mut desk = Desk::arrive(&[]);
    let late = desk.listing_ask(&Outlook::Local);
    desk.issues
        .apply_view(&ViewId::Preset(Preset::AssignedToMe));
    let ask = desk.listing_ask(&Outlook::Local);
    let IssuesRequest::List(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(request.filter.assignee.as_deref(), Some("@me"));
    desk.answer(
        &late,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "1", 10)],
            ..IssueListing::default()
        }),
    );
    assert!(desk.keys().is_empty());
    assert!(
        desk.issues.is_reading(),
        "the late answer settles nothing of the listing now asked for"
    );
    desk.answer(
        &ask,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "2", 10)],
            ..IssueListing::default()
        }),
    );
    assert_eq!(desk.keys(), ["#2"]);
}

#[test]
fn what_is_typed_narrows_at_once_and_enter_searches_for_it() {
    let mut desk = Desk::arrive(&[]);
    let mut menu = summary("acme/widgets", "1", 10);
    menu.title = "The menu wobbles".to_owned();
    let mut gear = summary("acme/widgets", "2", 20);
    gear.labels = vec![label("gears")];
    desk.lists(&Outlook::Local, vec![menu, gear]);
    desk.issues.begin_search();
    desk.issues.set_text("WOBB".to_owned());
    assert_eq!(desk.keys(), ["#1"]);
    desk.issues.set_text("gears".to_owned());
    assert_eq!(desk.keys(), ["#2"], "a label is searched too");
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none(),
        "no key pressed spends a search"
    );
    desk.issues.confirm_search();
    let ask = desk.listing_ask(&Outlook::Local);
    let IssuesRequest::List(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(request.filter.text, "gears");
    assert!(desk.issues.clear_search());
    assert_eq!(desk.issues.search(), "");
    assert!(!desk.issues.clear_search(), "nothing is left to clear");
}

#[test]
fn an_address_searched_for_opens_its_issue_read_only_where_no_workspace_holds_it() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.holds(&Outlook::Local, &[]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    desk.issues.begin_search();
    let url = "https://github.com/other/project/issues/9";
    desk.issues.set_text(url.to_owned());
    desk.issues.confirm_search();
    let ask = desk.expect("the address", |ask| {
        ask.request == IssuesRequest::ResolveUrl(url.to_owned())
    });
    assert_eq!(ask.origin, Outlook::Local);
    let outside = scope("other/project").issue("9");
    desk.answer(
        &ask,
        IssuesResponse::ResolvedUrl(ResolvedIssueUrl {
            issue: outside,
            display_key: "#9".to_owned(),
            writable: false,
            workspace_ids: Vec::new(),
        }),
    );
    assert_eq!(desk.issues.focus(), IssuesFocus::Reader);
    desk.reads(detail(IssueSummary {
        writable: false,
        ..summary("other/project", "9", 5)
    }));
    let reading = desk.issues.reading().unwrap();
    assert_eq!(reading.badge, Some("Read-only · outside local workspaces"));
    // Every change is withheld, with why, and opens nothing.
    for change in [
        IssueChange::Edit,
        IssueChange::State,
        IssueChange::Labels,
        IssueChange::Assignees,
        IssueChange::Comment,
        IssueChange::Reaction(None),
    ] {
        assert_eq!(
            desk.issues.withheld(&change).as_deref(),
            Some(
                "This issue is outside your local workspaces, so it can be read here but not \
                 changed"
            ),
            "{change:?}"
        );
    }
    desk.issues.open_edit_sheet();
    desk.issues.open_comment_sheet();
    desk.issues.open_state_sheet();
    assert_eq!(desk.issues.sheet(), None);
    assert!(desk.notice().contains("outside your local workspaces"));
    assert_eq!(
        desk.issues.inspector_items(),
        [
            InspectorItem::Start,
            InspectorItem::Link,
            InspectorItem::Open
        ]
    );
}

#[test]
fn the_presets_are_no_servers_and_the_saved_views_this_machines() {
    let mut desk = Desk::arrive(&["studio"]);
    let view = |id: &str, name: &str| IssueSavedView {
        id: id.to_owned(),
        name: name.to_owned(),
        filter: IssueFilter {
            state: IssueListState::Closed,
            labels: vec!["bug".to_owned()],
            ..IssueFilter::default()
        },
        hide_workspaces: vec![
            HiddenWorkspace {
                origin: Some("studio".to_owned()),
                workspace_id: workspace("gears").id,
            },
            HiddenWorkspace {
                origin: None,
                workspace_id: workspace("notes").id,
            },
        ],
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(1),
    };
    let ask = desk.expect("the saved views", |ask| {
        ask.request == IssuesRequest::SavedViews
    });
    assert_eq!(ask.origin, Outlook::Local);
    desk.answer(
        &ask,
        IssuesResponse::SavedViews(IssueSavedViews {
            views: vec![view("v1", "Old bugs")],
        }),
    );
    assert_eq!(
        desk.issues
            .views()
            .into_iter()
            .map(|view| view.name)
            .collect::<Vec<_>>(),
        ["All open", "Assigned to me", "Created by me", "Old bugs"]
    );
    desk.asked.clear();
    desk.issues.previous_view();
    assert_eq!(desk.issues.view_label(), ("Old bugs".to_owned(), false));
    // Each Server leaves out its own hidden Workspaces, and no other's.
    for (origin, hidden) in [(Outlook::Local, "notes"), (studio(), "gears")] {
        let ask = desk.listing_ask(&origin);
        let IssuesRequest::List(request) = ask.request else {
            unreachable!()
        };
        assert_eq!(request.hide_workspaces, [workspace(hidden).id]);
        assert_eq!(request.filter.state, IssueListState::Closed);
    }
    assert_eq!(desk.issues.filter().active(), 3);

    // Kept under another name, with everything it shows.
    desk.issues.open_views_sheet();
    desk.issues.name_new_view();
    desk.issues.set_text("  Closed\tbugs ".to_owned());
    desk.issues.sheet_activate();
    let add = desk.expect("the new view", |ask| {
        matches!(ask.request, IssuesRequest::AddView(_))
    });
    let IssuesRequest::AddView(input) = &add.request else {
        unreachable!()
    };
    assert_eq!(input.name, "Closed bugs");
    assert_eq!(input.hide_workspaces.len(), 2);
    // Another change is refused, and says so, while it is kept.
    desk.issues.sheet_back();
    desk.issues.sheet_move(3);
    desk.issues.remove_view();
    desk.issues.remove_view();
    let Some(IssuesSheet::Views(sheet)) = desk.issues.sheet() else {
        unreachable!()
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("Another change to your saved views isn't finished yet — try again once it is")
    );
    desk.answer(
        &add,
        IssuesResponse::SavedView(Box::new(view("v2", "Closed bugs"))),
    );
    assert_eq!(desk.issues.view_label().0, "Closed bugs");

    // Renamed as the Server holds it, whatever filters are shown now.
    desk.issues.rename_view();
    desk.issues.set_text("Ancient bugs".to_owned());
    desk.issues.sheet_activate();
    let rename = desk.expect("the rename", |ask| {
        matches!(ask.request, IssuesRequest::ReplaceView { .. })
    });
    let IssuesRequest::ReplaceView { view_id, input } = &rename.request else {
        unreachable!()
    };
    assert_eq!(
        (view_id.as_str(), input.name.as_str()),
        ("v1", "Ancient bugs")
    );
    assert_eq!(input.filter.labels, ["bug"]);
    desk.settle(
        &rename,
        Err(failure(
            IssueErrorKind::InvalidInput,
            "a view has that name",
        )),
    );
    let Some(IssuesSheet::Views(sheet)) = desk.issues.sheet() else {
        unreachable!()
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("Couldn't rename the view: a view has that name")
    );
    assert_eq!(
        sheet.naming.as_ref().map(|naming| naming.name.as_str()),
        Some("Ancient bugs"),
        "what was typed is kept to be put right"
    );

    // Removed only once asked twice, and never a preset.
    desk.issues.sheet_back();
    desk.issues.remove_view();
    let confirming = desk.issues.view_rows()[3].confirming.clone();
    assert_eq!(
        confirming.as_deref(),
        Some("Remove Old bugs? Press d again to confirm")
    );
    desk.issues.remove_view();
    let remove = desk.expect("the removal", |ask| {
        ask.request
            == IssuesRequest::RemoveView {
                view_id: "v1".to_owned(),
            }
    });
    desk.answer(&remove, IssuesResponse::ViewRemoved);
    assert_eq!(desk.issues.views().len(), 4);
    desk.issues.sheet_move(-9);
    desk.issues.remove_view();
    let Some(IssuesSheet::Views(sheet)) = desk.issues.sheet() else {
        unreachable!()
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("Only a saved view can be removed")
    );
}

#[test]
fn a_listing_of_views_begun_before_one_was_kept_is_read_again() {
    let mut desk = Desk::arrive(&[]);
    let early = desk.expect("the saved views", |ask| {
        ask.request == IssuesRequest::SavedViews
    });
    desk.issues.open_views_sheet();
    desk.issues.name_new_view();
    desk.issues.set_text("Mine".to_owned());
    desk.issues.sheet_activate();
    let add = desk.expect("the new view", |ask| {
        matches!(ask.request, IssuesRequest::AddView(_))
    });
    desk.answer(
        &add,
        IssuesResponse::SavedView(Box::new(IssueSavedView {
            id: "v1".to_owned(),
            name: "Mine".to_owned(),
            filter: IssueFilter::default(),
            hide_workspaces: Vec::new(),
            created_at: SessionTimestamp(1),
            updated_at: SessionTimestamp(1),
        })),
    );
    desk.answer(
        &early,
        IssuesResponse::SavedViews(IssueSavedViews::default()),
    );
    assert_eq!(desk.issues.views().len(), 4, "the new view stands");
    assert!(
        desk.take(|ask| ask.request == IssuesRequest::SavedViews)
            .is_some()
    );
}

#[test]
fn the_filters_are_shown_as_their_sheet_is_left() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.holds(
        &Outlook::Local,
        &[
            ("widgets", &["acme/widgets", "ada/widgets"]),
            ("gears", &["acme/gears"]),
        ],
    );
    let mut listed = summary("acme/widgets", "1", 10);
    listed.labels = vec![label("ui"), label("bug")];
    listed.assignees = vec![user("lin")];
    desk.lists(&Outlook::Local, vec![listed]);
    desk.asked.clear();
    desk.issues.open_filters_sheet();
    assert_eq!(
        desk.issues
            .filter_rows()
            .into_iter()
            .map(|row| format!("{}: {}", row.label, row.value))
            .collect::<Vec<_>>(),
        [
            "State: Open",
            "Involvement: Everyone",
            "Machine: Everywhere",
            "Label: Any",
            "Assignee: Any",
            "Sort: Recently updated",
            "widgets: Shown",
            "gears: Shown",
        ],
        "a workspace with two repositories is one to hide"
    );
    desk.issues.sheet_toggle();
    desk.issues.sheet_move(1);
    for _ in 0..3 {
        desk.issues.sheet_toggle();
    }
    desk.issues.sheet_move(2);
    desk.issues.sheet_toggle();
    desk.issues.sheet_move(1);
    desk.issues.sheet_activate();
    desk.issues.set_text("@Grace".to_owned());
    desk.issues.sheet_activate();
    desk.issues.sheet_move(1);
    desk.issues.sheet_toggle();
    desk.issues.sheet_move(2);
    desk.issues.sheet_toggle();
    assert_eq!(
        desk.issues
            .filter_rows()
            .into_iter()
            .map(|row| row.value)
            .collect::<Vec<_>>(),
        [
            "Closed",
            "Mentioning me",
            "Everywhere",
            "bug",
            "Grace",
            "Newest",
            "Shown",
            "Hidden"
        ]
    );
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::List(_)))
            .is_none(),
        "nothing is searched for while the filters are still being chosen"
    );
    desk.issues.sheet_back();
    let ask = desk.listing_ask(&Outlook::Local);
    let IssuesRequest::List(request) = ask.request else {
        unreachable!()
    };
    assert_eq!(
        request.filter,
        IssueFilter {
            state: IssueListState::Closed,
            labels: vec!["bug".to_owned()],
            assignee: Some("Grace".to_owned()),
            mentions: Some("@me".to_owned()),
            sort: IssueListSort::Created,
            ..IssueFilter::default()
        }
    );
    assert_eq!(request.hide_workspaces, [workspace("gears").id]);
    assert_eq!(desk.issues.filter().active(), 6);
    assert_eq!(desk.issues.view_label(), ("All open".to_owned(), true));
    desk.issues.open_filters_sheet();
    desk.issues.clear_filters();
    desk.issues.sheet_back();
    assert_eq!(desk.issues.filter().active(), 0);
}

#[test]
fn passing_over_issues_reads_a_few_and_the_one_stopped_on() {
    let mut desk = Desk::arrive(&[]);
    desk.lists(
        &Outlook::Local,
        (1..=9)
            .rev()
            .map(|key| summary("acme/widgets", &key.to_string(), key))
            .collect(),
    );
    for _ in 0..8 {
        desk.issues.select_next();
    }
    desk.gather();
    let asked = desk
        .asked
        .iter()
        .filter_map(|ask| match &ask.request {
            IssuesRequest::Detail(request) => Some(request.issue.key.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(asked, ["9", "8", "7"]);
    desk.reads(detail(summary("acme/widgets", "9", 9)));
    desk.detail_ask("1");
    assert_eq!(
        desk.issues.reading().unwrap().standing,
        IssueStanding::Reading
    );
}

#[test]
fn a_read_begun_before_a_change_never_undoes_it() {
    let mut desk = on_an_issue();
    desk.issues.refresh();
    let early_detail = desk.detail_ask("12");
    let early_listing = desk.listing_ask(&Outlook::Local);
    desk.issues.open_state_sheet();
    desk.issues.sheet_move(1);
    desk.issues.sheet_activate();
    let change = desk.change_ask();
    assert!(
        matches!(&change.request, IssuesRequest::SetState(request) if request.state == "Completed")
    );
    let mut after = summary("acme/widgets", "12", 600);
    after.state = closed();
    desk.answer(&change, IssuesResponse::Detail(Box::new(detail(after))));
    assert_eq!(desk.issues.sheet(), None);
    assert_eq!(desk.notice(), "Changed the state");
    // Both were read before the issue was closed.
    desk.answer(
        &early_detail,
        IssuesResponse::Detail(Box::new(detail(summary("acme/widgets", "12", 500)))),
    );
    assert_eq!(desk.detail().summary.state, closed());
    desk.answer(
        &early_listing,
        IssuesResponse::List(IssueListing {
            entries: vec![
                summary("acme/widgets", "12", 500),
                summary("acme/widgets", "11", 400),
            ],
            ..IssueListing::default()
        }),
    );
    assert_eq!(desk.keys(), ["#11"], "it is no longer among those open");
    assert_eq!(
        desk.issues.selected().unwrap().issue.key,
        "12",
        "its reader is left on it"
    );
    let again = desk.detail_ask("12");
    // Nor does an index yet to catch up put it back.
    desk.issues.refresh();
    let later = desk.listing_ask(&Outlook::Local);
    desk.answer(
        &later,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "12", 500)],
            ..IssueListing::default()
        }),
    );
    assert!(desk.keys().is_empty());
    assert!(again.id > change.id);
}

#[test]
fn one_change_to_an_issue_is_made_at_a_time_and_another_says_to_wait() {
    let mut desk = on_an_issue();
    desk.issues.open_comment_sheet();
    desk.issues.set_text("First".to_owned());
    desk.issues.sheet_submit();
    let comment_ask = desk.change_ask();
    // Left to go on by itself, another is asked for meanwhile.
    desk.issues.sheet_back();
    desk.issues.open_edit_sheet();
    desk.issues.set_text("Better title".to_owned());
    desk.issues.sheet_submit();
    let Some(IssuesSheet::Edit(sheet)) = desk.issues.sheet() else {
        panic!("the edit stays")
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("Another change to #12 isn't finished yet — try again once it is")
    );
    assert_eq!(sheet.title, "Better title");
    // The comment's answer is the comment's, and leaves the edit standing.
    desk.answer(
        &comment_ask,
        IssuesResponse::Comment(Box::new(comment("c1", 700))),
    );
    assert!(matches!(desk.issues.sheet(), Some(IssuesSheet::Edit(_))));
    assert_eq!(desk.detail().comments.len(), 1);
    assert_eq!(desk.detail().summary.comment_count, 1);
    desk.issues.sheet_submit();
    let edit = desk.change_ask();
    let IssuesRequest::Update(request) = &edit.request else {
        unreachable!()
    };
    assert_eq!(request.title.as_deref(), Some("Better title"));
    assert_eq!(request.body, None, "only what was edited is sent");
}

#[test]
fn a_change_refused_says_why_where_it_was_asked_and_reads_the_issue_again() {
    let mut desk = on_an_issue();
    desk.issues.open_edit_sheet();
    desk.issues.set_text("New".to_owned());
    desk.issues.sheet_submit();
    let edit = desk.change_ask();
    desk.settle(
        &edit,
        Err(failure(
            IssueErrorKind::InvalidInput,
            "the title is too long",
        )),
    );
    let Some(IssuesSheet::Edit(sheet)) = desk.issues.sheet() else {
        panic!("the edit stays")
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("Couldn't save the edit: The title is too long"),
        "in the server's own words"
    );
    assert!(!sheet.is_saving());
    desk.detail_ask("12");

    // A tracker dropping part of a change, or the scope no longer being a
    // Workspace's, is worded by the shared guidance.
    desk.issues.sheet_submit();
    let edit = desk.change_ask();
    desk.settle(
        &edit,
        Err(failure(IssueErrorKind::SilentWriteRejected, "dropped")),
    );
    let Some(IssuesSheet::Edit(sheet)) = desk.issues.sheet() else {
        panic!("the edit stays")
    };
    assert!(
        sheet
            .failure
            .as_deref()
            .unwrap()
            .contains("GitHub didn't make the change")
    );
    desk.issues.sheet_submit();
    let edit = desk.change_ask();
    desk.settle(&edit, Err(failure(IssueErrorKind::ReadOnly, "outside")));
    assert_eq!(
        desk.issues.reading().unwrap().badge,
        Some("Read-only · outside local workspaces")
    );
}

#[test]
fn a_state_naming_more_than_one_transition_offers_those_it_could_be() {
    let mut desk = on_an_issue();
    desk.issues.open_state_sheet();
    desk.issues.sheet_move(1);
    desk.issues.sheet_activate();
    let ask = desk.change_ask();
    desk.settle(
        &ask,
        Err(failure(
            IssueErrorKind::AmbiguousTransition {
                candidates: vec!["Completed".to_owned(), "Won't do".to_owned()],
            },
            "more than one",
        )),
    );
    let Some(IssuesSheet::State(sheet)) = desk.issues.sheet() else {
        panic!("the states stay")
    };
    assert_eq!(
        sheet
            .states
            .iter()
            .map(|state| state.name.as_str())
            .collect::<Vec<_>>(),
        ["Completed", "Won't do"]
    );
    assert!(
        sheet
            .failure
            .as_deref()
            .unwrap()
            .ends_with("More than one status matches — choose which one to move it to")
    );
}

#[test]
fn what_another_changed_while_editing_is_replaced_only_once_told_of() {
    let mut desk = on_an_issue();
    desk.issues.open_edit_sheet();
    desk.issues.sheet_next(true);
    desk.issues.set_text("My words".to_owned());
    desk.issues.refresh();
    let mut theirs = detail(summary("acme/widgets", "12", 900));
    theirs.summary.title = "Their title".to_owned();
    theirs.body = "Their words".to_owned();
    desk.reads(theirs);
    desk.issues.sheet_submit();
    let Some(IssuesSheet::Edit(sheet)) = desk.issues.sheet() else {
        panic!("the edit stays")
    };
    assert!(
        sheet
            .failure
            .as_deref()
            .unwrap()
            .starts_with("This issue changed while you were editing it")
    );
    assert_eq!(sheet.title, "Their title", "what was not edited is theirs");
    desk.issues.sheet_submit();
    let ask = desk.change_ask();
    let IssuesRequest::Update(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(request.title, None);
    assert_eq!(request.body.as_deref(), Some("My words"));
}

#[test]
fn words_typed_are_let_go_of_only_once_asked_twice() {
    let mut desk = on_an_issue();
    desk.issues.open_comment_sheet();
    desk.issues.sheet_back();
    assert_eq!(
        desk.issues.sheet(),
        None,
        "nothing typed is nothing to lose"
    );
    desk.issues.open_comment_sheet();
    desk.issues.set_text("Long thoughts".to_owned());
    desk.issues.sheet_back();
    let Some(IssuesSheet::Comment(sheet)) = desk.issues.sheet() else {
        panic!("the comment stays")
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("What you typed isn't saved. Press Esc again to discard it")
    );
    desk.issues.sheet_back();
    assert_eq!(desk.issues.sheet(), None);
}

#[test]
fn labels_chosen_are_changed_over_what_the_issue_holds_by_then() {
    let mut whole = detail(summary("acme/widgets", "12", 500));
    whole.summary.labels = vec![label("bug"), label("ui")];
    let mut desk = reading(whole);
    desk.issues.open_labels_sheet();
    let ask = desk.expect("the labels", |ask| {
        matches!(ask.request, IssuesRequest::Candidates(_))
    });
    desk.answer(
        &ask,
        IssuesResponse::Candidates(IssueCandidates {
            assignees: Vec::new(),
            labels: vec![label("bug"), label("docs"), label("ui")],
            assignee_search: false,
        }),
    );
    let rows = |desk: &Desk| {
        desk.issues
            .choices()
            .unwrap()
            .rows()
            .into_iter()
            .map(|row| (row.name, row.chosen))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(&desk),
        [
            ("bug".to_owned(), true),
            ("ui".to_owned(), true),
            ("docs".to_owned(), false)
        ]
    );
    desk.issues.sheet_toggle();
    desk.issues.set_text("doc".to_owned());
    desk.issues.sheet_toggle();
    // Someone adds a label meanwhile.
    desk.issues.refresh();
    let mut theirs = detail(summary("acme/widgets", "12", 900));
    theirs.summary.labels = vec![label("bug"), label("ui"), label("urgent")];
    desk.reads(theirs);
    desk.issues.sheet_activate();
    let change = desk.change_ask();
    let IssuesRequest::Update(request) = &change.request else {
        unreachable!()
    };
    assert_eq!(
        request.labels.as_deref().unwrap(),
        ["ui", "urgent", "docs"],
        "theirs stands beside what was chosen here"
    );
}

#[test]
fn people_a_tracker_searches_are_searched_for_one_query_at_a_time() {
    let mut desk = on_an_issue();
    desk.issues.open_assignees_sheet();
    let candidates = |ask: &IssuesAsk| matches!(ask.request, IssuesRequest::Candidates(_));
    let answer = |login: &str| {
        IssuesResponse::Candidates(IssueCandidates {
            assignees: vec![user(login)],
            labels: Vec::new(),
            assignee_search: true,
        })
    };
    let first = desk.expect("the people", candidates);
    desk.answer(&first, answer("ada"));
    desk.issues.set_text("g".to_owned());
    let second = desk.expect("those matching", candidates);
    desk.issues.set_text("gra".to_owned());
    assert!(desk.take(candidates).is_none());
    desk.answer(&second, answer("gus"));
    let third = desk.expect("those matching what is now typed", candidates);
    let IssuesRequest::Candidates(request) = &third.request else {
        unreachable!()
    };
    assert_eq!(request.query.as_deref(), Some("gra"));
    desk.answer(&third, answer("grace"));
    desk.issues.sheet_toggle();
    desk.issues.sheet_activate();
    let IssuesRequest::Update(request) = desk.change_ask().request else {
        unreachable!()
    };
    assert_eq!(request.assignees.as_deref().unwrap(), ["grace"]);
}

#[test]
fn a_reaction_is_given_to_a_comment_and_taken_back() {
    let mut whole = detail(summary("acme/widgets", "12", 500));
    whole.comments = vec![comment("c1", 100), comment("c2", 200)];
    let mut desk = reading(whole);
    desk.issues.open_reactions_sheet();
    assert_eq!(desk.issues.reacting_to().as_deref(), Some("This issue"));
    desk.issues.sheet_next(true);
    assert_eq!(
        desk.issues.reacting_to().as_deref(),
        Some("lin: Comment c2"),
        "the latest comment comes first"
    );
    desk.issues.sheet_move(6);
    desk.issues.sheet_activate();
    let ask = desk.change_ask();
    let IssuesRequest::React(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(
        (request.comment_id.as_deref(), request.reaction, request.add),
        (Some("c2"), IssueReactionKind::Rocket, true)
    );
    let given = vec![IssueReactionGroup {
        kind: IssueReactionKind::Rocket,
        count: 3,
        viewer_reacted: true,
    }];
    desk.answer(
        &ask,
        IssuesResponse::Reactions(IssueReactions {
            reactions: given.clone(),
        }),
    );
    assert_eq!(desk.detail().comments[1].reactions, given);
    assert!(desk.detail().reactions.is_empty());
    desk.issues.open_reactions_sheet();
    desk.issues.sheet_next(true);
    desk.issues.sheet_move(6);
    desk.issues.sheet_activate();
    let IssuesRequest::React(request) = desk.change_ask().request else {
        unreachable!()
    };
    assert!(!request.add);
}

#[test]
fn older_comments_stand_before_the_rest_and_outlive_a_refresh() {
    let mut whole = detail(summary("acme/widgets", "12", 500));
    whole.comments = vec![comment("c3", 300), comment("c4", 400)];
    whole.comments_cursor = Some("before-3".to_owned());
    whole.timeline = vec![IssueEvent {
        kind: IssueEventKind::Labeled,
        actor: Some(user("ada")),
        at: SessionTimestamp(350),
        label: Some("bug".to_owned()),
        assignee: None,
        previous_title: None,
        title: None,
        state: None,
        source_url: None,
        source_title: None,
    }];
    let mut desk = reading(whole.clone());
    desk.issues.load_older_comments();
    desk.issues.load_older_comments();
    let ask = desk.expect("the older comments", |ask| {
        matches!(ask.request, IssuesRequest::OlderComments(_))
    });
    assert!(desk.issues.reading().unwrap().reading_older);
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::OlderComments(_)))
            .is_none()
    );
    desk.answer(
        &ask,
        IssuesResponse::OlderComments(IssueCommentPage {
            comments: vec![comment("c1", 100), comment("c2", 200)],
            cursor: None,
        }),
    );
    let thread = |desk: &Desk| {
        desk.issues
            .thread()
            .into_iter()
            .map(|item| match item {
                ThreadItem::Comment(comment) => comment.id.clone(),
                ThreadItem::Event(event) => event_words(event),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        thread(&desk),
        ["c1", "c2", "c3", "added the label bug", "c4"]
    );
    desk.issues.toggle_timeline();
    assert_eq!(thread(&desk), ["c1", "c2", "c3", "c4"]);
    desk.issues.refresh();
    whole.comments.push(comment("c5", 500));
    desk.reads(whole);
    assert_eq!(thread(&desk), ["c1", "c2", "c3", "c4", "c5"]);
    assert_eq!(desk.detail().comments_cursor, None);
}

#[test]
fn what_happened_is_said_in_words_for_every_kind() {
    let event = |kind| IssueEvent {
        kind,
        actor: None,
        at: SessionTimestamp(1),
        label: Some("good\u{1b}[31m first issue".to_owned()),
        assignee: Some("grace".to_owned()),
        previous_title: Some("Old".to_owned()),
        title: Some("New".to_owned()),
        state: Some(IssueState {
            close_reason: Some("NOT_PLANNED".to_owned()),
            name: "In review".to_owned(),
            category: IssueStateCategory::Closed,
        }),
        source_url: None,
        source_title: Some("Fix the menu".to_owned()),
    };
    for (kind, words) in [
        (IssueEventKind::Closed, "closed this as not planned"),
        (IssueEventKind::Reopened, "reopened this"),
        (
            IssueEventKind::Labeled,
            "added the label good[31m first issue",
        ),
        (
            IssueEventKind::Unlabeled,
            "removed the label good[31m first issue",
        ),
        (IssueEventKind::Assigned, "assigned @grace"),
        (IssueEventKind::Unassigned, "unassigned @grace"),
        (IssueEventKind::Renamed, "renamed this from “Old” to “New”"),
        (
            IssueEventKind::Referenced,
            "mentioned this in “Fix the menu”",
        ),
        (IssueEventKind::StateChanged, "moved this to In review"),
        (IssueEventKind::Unknown, "changed this issue"),
    ] {
        assert_eq!(event_words(&event(kind)), words);
    }
}

#[test]
fn an_issue_says_nothing_that_acts_on_a_terminal() {
    let mut whole = detail(summary("acme/widgets", "12", 500));
    whole.summary.title = "Nice\u{1b}]0;owned\u{7}\ntitle".to_owned();
    whole.summary.url = "javascript:alert(1)".to_owned();
    whole.body = "One\u{1b}[2J\r\n\r\nTwo".to_owned();
    whole.comments = vec![IssueComment {
        body: "Hi\u{9b}31m".to_owned(),
        url: Some("https://a.test/\u{1b}\\".to_owned()),
        ..comment("c1", 1)
    }];
    let desk = reading(whole);
    let held = desk.detail();
    assert_eq!(held.summary.title, "Nice]0;owned title");
    assert_eq!(held.body, "One[2J\n\nTwo");
    assert_eq!(held.comments[0].body, "Hi31m");
    assert_eq!(held.comments[0].url, None);
    assert_eq!(desk.issues.open_on_tracker(), IssuesOutcome::Nothing);
}

#[test]
fn an_issue_not_read_says_why_and_is_not_asked_after_in_a_loop() {
    let mut desk = Desk::arrive(&[]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
    let ask = desk.detail_ask("12");
    desk.settle(&ask, Err(failure(rate_limited(NOW + 5_000), "spent")));
    let reading = desk.issues.reading().unwrap();
    assert_eq!(reading.standing, IssueStanding::Unread);
    assert_eq!(reading.summary.unwrap().title, "Issue 12");
    assert_eq!(
        reading.problem.unwrap().message,
        "GitHub rate limit reached — resuming in 5s"
    );
    let details = |ask: &IssuesAsk| matches!(ask.request, IssuesRequest::Detail(_));
    assert!(desk.take(details).is_none());
    desk.issues.tick(SessionTimestamp(NOW + 5_000));
    assert!(desk.take(details).is_some());
}

#[test]
fn the_sessions_linking_an_issue_are_found_on_every_server() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
    let linked_by = |title: &str, at| IssueLinkedSession {
        session_id: SessionId::new(),
        title: title.to_owned(),
        source: IssueLinkSource::Created,
        linked_at: SessionTimestamp(at),
    };
    for (origin, title) in [(Outlook::Local, "Here"), (studio(), "There")] {
        let ask = desk.expect("the linked sessions", |ask| {
            ask.origin == origin && matches!(ask.request, IssuesRequest::LinkedSessions(_))
        });
        desk.answer(
            &ask,
            IssuesResponse::LinkedSessions(IssueLinkedSessions {
                entries: vec![IssueLinkedSessionsEntry {
                    issue: scope("ACME/widgets").issue("12"),
                    sessions: vec![linked_by(title, 1)],
                }],
            }),
        );
    }
    let linked = desk.issues.linked_sessions();
    assert_eq!(
        linked
            .iter()
            .map(|linked| (linked.title.as_str(), linked.session.origin.clone()))
            .collect::<Vec<_>>(),
        [("Here", Outlook::Local), ("There", studio())]
    );
    assert_eq!(
        desk.issues
            .activate(&InspectorItem::Session(linked[1].session.clone())),
        IssuesOutcome::OpenSession(linked[1].session.clone())
    );

    // Taken off one, a read begun before says nothing newer of it.
    desk.issues.links_changed(&studio());
    let early = desk.expect("the linked sessions again", |ask| {
        ask.origin == studio() && matches!(ask.request, IssuesRequest::LinkedSessions(_))
    });
    let there = linked[1].session.clone();
    desk.issues.unlink(&there).unwrap();
    assert_eq!(
        desk.issues.unlink(&there).unwrap_err(),
        "Another change to that session's links isn't finished yet — try again once it is"
    );
    let unlink = desk.expect("the link taken away", |ask| {
        matches!(ask.request, IssuesRequest::Unlink { .. })
    });
    assert_eq!(unlink.origin, studio());
    desk.answer(
        &unlink,
        IssuesResponse::Links(SessionIssueLinks {
            session_id: there.session_id,
            links: Vec::new(),
        }),
    );
    assert_eq!(desk.issues.linked_sessions().len(), 1);
    desk.answer(
        &early,
        IssuesResponse::LinkedSessions(IssueLinkedSessions {
            entries: vec![IssueLinkedSessionsEntry {
                issue: scope("acme/widgets").issue("12"),
                sessions: vec![linked_by("There", 1)],
            }],
        }),
    );
    assert_eq!(desk.issues.linked_sessions().len(), 1);
}

#[test]
fn an_issue_is_linked_to_a_top_level_session_of_any_server() {
    let mut desk = on_an_issue();
    desk.issues.open_link_sheet();
    let ask = desk.expect("the sessions", |ask| ask.request == IssuesRequest::Sessions);
    let snapshot = crate::fixtures::snapshot();
    let session = snapshot.session.id;
    let linked = desk.expect("the existing reference", |ask| {
        matches!(ask.request, IssuesRequest::LinkedSessions(_))
    });
    desk.answer(
        &linked,
        IssuesResponse::LinkedSessions(IssueLinkedSessions {
            entries: vec![IssueLinkedSessionsEntry {
                issue: scope("acme/widgets").issue("12"),
                sessions: vec![IssueLinkedSession {
                    session_id: session,
                    title: "Fix the menu".into(),
                    source: IssueLinkSource::Referenced,
                    linked_at: SessionTimestamp(5),
                }],
            }],
        }),
    );
    assert_eq!(
        desk.issues.linked_sessions()[0].source,
        IssueLinkSource::Referenced
    );
    desk.answer(
        &ask,
        IssuesResponse::Sessions(vec![shaman_protocol::SessionSummary {
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: snapshot.session,
            title: "Fix the menu".to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            created_at: SessionTimestamp(1),
            updated_at: SessionTimestamp(1),
            linked_issues: Vec::new(),
        }]),
    );
    assert_eq!(desk.issues.link_rows().len(), 1);
    desk.issues.set_text("nothing like it".to_owned());
    assert!(desk.issues.link_rows().is_empty());
    desk.issues.set_text("menu".to_owned());
    desk.issues.sheet_activate();
    let link = desk.expect("the link", |ask| {
        matches!(ask.request, IssuesRequest::Link { .. })
    });
    let IssuesRequest::Link { request, .. } = &link.request else {
        unreachable!()
    };
    assert_eq!(request.source, IssueLinkSource::Manual);
    assert_eq!(request.link.title.as_deref(), Some("Issue 12"));
    assert!(desk.issues.link_rows()[0].changing);
    desk.answer(
        &link,
        IssuesResponse::Links(SessionIssueLinks {
            session_id: session,
            links: vec![SessionIssueLink {
                issue: scope("acme/widgets").issue("12"),
                display_key: "#12".to_owned(),
                title: "Issue 12".to_owned(),
                url: String::new(),
                source: IssueLinkSource::Manual,
                linked_at: SessionTimestamp(5),
            }],
        }),
    );
    let rows = desk.issues.link_rows();
    assert!(rows[0].linked && !rows[0].changing);
    assert_eq!(
        desk.issues.linked_sessions()[0].session,
        SessionReference::new(Outlook::Local, session)
    );
}

fn templates() -> IssueTemplates {
    IssueTemplates {
        templates: vec![IssueTemplate {
            name: "Bug report".to_owned(),
            about: "Something broke".to_owned(),
            title: "[bug] ".to_owned(),
            body: "### What happened\r\n\r\n### Version".to_owned(),
            labels: vec!["bug".to_owned()],
            assignees: Vec::new(),
        }],
        blank_issues_enabled: false,
        external_templates: vec![
            IssueExternalTemplate {
                name: "Ask a question".to_owned(),
                url: "https://forum.example.com/ask".to_owned(),
                about: String::new(),
            },
            IssueExternalTemplate {
                name: "Trap".to_owned(),
                url: "file:///etc/passwd".to_owned(),
                about: String::new(),
            },
        ],
        issues_enabled: true,
    }
}

#[test]
fn an_issue_is_filed_from_a_template_and_linked_to_the_session_behind() {
    let mut desk = Desk::arrive(&[]);
    desk.lists(&Outlook::Local, Vec::new());
    let active = SessionReference::new(Outlook::Local, SessionId::new());
    // Opened before the repositories are known, it waits for them.
    desk.issues.open_create(Some(ActiveSession {
        session: active.clone(),
        title: "Menus".to_owned(),
    }));
    assert!(desk.issues.template_rows().is_empty());
    desk.holds(
        &Outlook::Local,
        &[("widgets", &["fork/widgets", "acme/widgets"])],
    );
    let asked = |ask: &IssuesAsk| matches!(ask.request, IssuesRequest::Templates(_));
    let ask = desk.expect("its templates", asked);
    let IssuesRequest::Templates(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(
        request.scope.scope, "acme/widgets",
        "the fork that takes no issues is passed over"
    );
    // Turned to the fork and back, the first answer is no longer waited on.
    desk.issues.sheet_next(true);
    assert!(desk.take(asked).is_none());
    desk.issues.sheet_activate();
    let Some(IssuesSheet::Create(sheet)) = desk.issues.sheet() else {
        unreachable!()
    };
    assert_eq!(
        sheet.failure.as_deref(),
        Some("This fork doesn't take issues — choose another repository")
    );
    desk.issues.sheet_next(true);
    let current = desk.expect("its templates again", asked);
    desk.answer(&ask, IssuesResponse::Templates(templates()));
    assert!(desk.issues.template_rows().is_empty());
    desk.answer(&current, IssuesResponse::Templates(templates()));
    assert_eq!(
        desk.issues
            .template_rows()
            .iter()
            .map(TemplateRow::name)
            .collect::<Vec<_>>(),
        ["Bug report", "Ask a question"],
        "no blank issue where its repository takes none, nor an address no browser opens"
    );
    desk.issues.sheet_move(1);
    assert_eq!(
        desk.issues.sheet_activate(),
        IssuesOutcome::OpenLink("https://forum.example.com/ask".to_owned())
    );
    desk.issues.sheet_move(-1);
    desk.issues.sheet_activate();
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::CreateTitle, "[bug] "))
    );
    desk.issues.set_text("[bug] Menu wobbles".to_owned());
    desk.issues.sheet_activate();
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::CreateBody, "### What happened\n\n### Version"))
    );
    desk.issues.sheet_submit();
    desk.issues.sheet_submit();
    let create = desk.expect("the issue filed", |ask| {
        matches!(ask.request, IssuesRequest::Create(_))
    });
    assert!(
        desk.take(|ask| matches!(ask.request, IssuesRequest::Create(_)))
            .is_none(),
        "it is filed once however often it is asked"
    );
    let IssuesRequest::Create(request) = &create.request else {
        unreachable!()
    };
    assert_eq!(request.title, "[bug] Menu wobbles");
    assert_eq!(request.labels, ["bug"]);
    assert_eq!(request.session_id, Some(active.session_id));
    desk.answer(
        &create,
        IssuesResponse::Detail(Box::new(detail(summary("acme/widgets", "13", 800)))),
    );
    assert_eq!(desk.issues.sheet(), None);
    assert_eq!(desk.notice(), "Filed #13");
    assert_eq!(desk.issues.selected().unwrap().issue.key, "13");
    assert_eq!(desk.issues.focus(), IssuesFocus::Reader);
    assert_eq!(desk.keys(), ["#13"]);
    // An index yet to learn of it leaves it listed.
    desk.issues.refresh();
    desk.lists(&Outlook::Local, Vec::new());
    assert_eq!(desk.keys(), ["#13"]);
}

#[test]
fn an_issue_filed_elsewhere_is_linked_to_no_session_here() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.holds(&studio(), &[("gears", &["acme/gears"])]);
    desk.issues.open_create(Some(ActiveSession {
        session: SessionReference::new(Outlook::Local, SessionId::new()),
        title: "Menus".to_owned(),
    }));
    let ask = desk.expect("its templates", |ask| {
        matches!(ask.request, IssuesRequest::Templates(_))
    });
    assert_eq!(ask.origin, studio());
    desk.settle(
        &ask,
        Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
    );
    assert_eq!(
        desk.issues.template_rows(),
        [TemplateRow::Blank],
        "templates not read keep no one from filing"
    );
    desk.issues.sheet_activate();
    assert!(!desk.issues.create_fields().contains(&CreateField::Link));
    desk.issues.sheet_submit();
    let Some(IssuesSheet::Create(sheet)) = desk.issues.sheet() else {
        unreachable!()
    };
    assert_eq!(sheet.failure.as_deref(), Some("An issue needs a title"));
    desk.issues.set_text("Grinding".to_owned());
    desk.issues.sheet_submit();
    let create = desk.expect("the issue filed", |ask| {
        matches!(ask.request, IssuesRequest::Create(_))
    });
    let IssuesRequest::Create(request) = &create.request else {
        unreachable!()
    };
    assert_eq!(request.session_id, None);
    // Closed while it is filed, it answers aloud and moves no one.
    desk.issues.sheet_back();
    desk.issues.open_filters_sheet();
    desk.answer(
        &create,
        IssuesResponse::Detail(Box::new(detail(summary("acme/gears", "4", 800)))),
    );
    assert!(matches!(desk.issues.sheet(), Some(IssuesSheet::Filters(_))));
    assert_eq!(desk.notice(), "Filed #4");
}

#[test]
fn a_session_begins_in_the_workspace_the_issue_plainly_belongs_to() {
    let started = |workspaces: &[(&str, &[&str])]| {
        let mut desk = Desk::arrive(&[]);
        desk.holds(&Outlook::Local, workspaces);
        desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
        match desk.issues.start_session() {
            IssuesOutcome::StartSession(start) => *start,
            other => panic!("{other:?} begins no session"),
        }
    };
    let only = started(&[("widgets", &["acme/widgets"]), ("gears", &["acme/gears"])]);
    assert_eq!(only.workspace, Some(workspace("widgets")));
    assert_eq!(only.origin, Outlook::Local);
    assert_eq!(only.link.display_key.as_deref(), Some("#12"));
    assert_eq!(only.link.title.as_deref(), Some("Issue 12"));
    // A fork's clone has it as a second repository; the clone it is primary
    // to is the plain choice.
    let primary = started(&[
        ("fork", &["ada/widgets", "acme/widgets"]),
        ("widgets", &["acme/widgets"]),
    ]);
    assert_eq!(primary.workspace, Some(workspace("widgets")));
    assert_eq!(
        started(&[("one", &["acme/widgets"]), ("two", &["acme/widgets"])]).workspace,
        None,
        "two alike are the reader's to choose between"
    );
    assert_eq!(started(&[("gears", &["acme/gears"])]).workspace, None);
}

#[test]
fn a_remote_no_longer_paired_takes_its_issues_along() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    assert_eq!(desk.issues.selected().unwrap().origin, studio());
    let late = desk.detail_ask("2");
    desk.issues.set_remotes(["attic".to_owned()]);
    assert_eq!(desk.keys(), ["#1"]);
    desk.answer(
        &late,
        IssuesResponse::Detail(Box::new(detail(summary("acme/gears", "2", 20)))),
    );
    assert_eq!(desk.keys(), ["#1"]);
    desk.listing_ask(&Outlook::Remote("attic".to_owned()));
}

#[test]
fn a_sheet_open_on_a_remote_no_longer_paired_closes_and_says_so() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, Vec::new());
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    desk.reads(detail(summary("acme/gears", "2", 20)));
    desk.issues.open_comment_sheet();
    desk.issues.set_text("On it".to_owned());
    desk.issues.sheet_submit();
    let comment_ask = desk.change_ask();
    desk.issues.set_remotes([]);
    assert_eq!(desk.issues.sheet(), None);
    assert_eq!(
        desk.notice(),
        "studio is no longer paired with this machine"
    );
    desk.answer(
        &comment_ask,
        IssuesResponse::Comment(Box::new(comment("c1", 700))),
    );
    assert!(desk.issues.selected().is_none());
}

#[test]
fn an_address_resolved_late_moves_no_one_who_turned_elsewhere() {
    let resolved = IssuesResponse::ResolvedUrl(ResolvedIssueUrl {
        issue: scope("other/project").issue("9"),
        display_key: "#9".to_owned(),
        writable: false,
        workspace_ids: Vec::new(),
    });
    type Turn = fn(&mut IssuesBrowser);
    let turns: [(&str, Turn); 6] = [
        ("another issue", |issues| issues.select_next()),
        ("the issue selected", |issues| issues.open_selected()),
        ("another view", |issues| issues.next_view()),
        ("another origin", |issues| issues.cycle_origin()),
        ("a sheet, since closed", |issues| {
            issues.open_filters_sheet();
            issues.sheet_back();
        }),
        ("the sessions", |issues| issues.leave()),
    ];
    for (to, turn) in turns {
        let mut desk = Desk::arrive(&[]);
        desk.lists(
            &Outlook::Local,
            vec![
                summary("acme/widgets", "2", 20),
                summary("acme/widgets", "1", 10),
            ],
        );
        desk.issues.begin_search();
        desk.issues
            .set_text("https://github.com/other/project/issues/9".to_owned());
        desk.issues.confirm_search();
        let ask = desk.expect("the address", |ask| {
            matches!(ask.request, IssuesRequest::ResolveUrl(_))
        });
        turn(&mut desk.issues);
        let (selected, focus) = (desk.issues.selected(), desk.issues.focus());
        desk.answer(&ask, resolved.clone());
        assert_eq!(
            (desk.issues.selected(), desk.issues.focus()),
            (selected, focus),
            "turned to {to}"
        );
        // Nor does its failing say anything where nobody waits on it.
        let notice = desk.notice().to_owned();
        desk.settle(&ask, Err(failure(IssueErrorKind::NotFound, "gone")));
        assert_eq!(desk.notice(), notice);
    }
}

#[test]
fn a_link_that_failed_is_said_to_its_own_issue_alone() {
    let mut desk = Desk::arrive(&[]);
    desk.lists(
        &Outlook::Local,
        vec![
            summary("acme/widgets", "2", 20),
            summary("acme/widgets", "1", 10),
        ],
    );
    desk.reads(detail(summary("acme/widgets", "2", 20)));
    let session = SessionReference::new(Outlook::Local, SessionId::new());
    desk.issues.unlink(&session).unwrap();
    let unlink = desk.expect("the link taken away", |ask| {
        matches!(ask.request, IssuesRequest::Unlink { .. })
    });
    desk.issues.select_next();
    desk.reads(detail(summary("acme/widgets", "1", 10)));
    desk.issues.open_link_sheet();
    desk.settle(&unlink, Err(failure(IssueErrorKind::Forbidden, "no")));
    assert_eq!(desk.sheet_failure(), None);
    assert!(desk.notice().starts_with("Couldn't change the link: "));
}

#[test]
fn a_comment_left_as_it_is_sent_comes_back_should_it_fail() {
    let mut desk = on_an_issue();
    desk.issues.open_comment_sheet();
    desk.issues.set_text("Long thoughts".to_owned());
    desk.issues.sheet_submit();
    let ask = desk.change_ask();
    desk.issues.sheet_back();
    assert_eq!(desk.issues.sheet(), None);
    desk.settle(
        &ask,
        Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
    );
    assert_eq!(
        desk.issues.sheet(),
        None,
        "nothing opens over what now has the keys"
    );
    assert!(
        desk.notice()
            .ends_with("What you wrote is kept — comment on #12 again to go on with it"),
        "{}",
        desk.notice()
    );
    desk.reads(detail(summary("acme/widgets", "12", 500)));
    desk.issues.open_comment_sheet();
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::Comment, "Long thoughts"))
    );
    assert!(
        desk.sheet_failure()
            .unwrap()
            .starts_with("Couldn't add the comment: ")
    );
    // Sent at last, nothing of it is left to come back.
    desk.issues.sheet_submit();
    let ask = desk.change_ask();
    desk.issues.sheet_back();
    desk.answer(&ask, IssuesResponse::Comment(Box::new(comment("c1", 700))));
    desk.issues.open_comment_sheet();
    assert_eq!(desk.issues.text_field(), Some((TextField::Comment, "")));
}

#[test]
fn an_issue_left_as_it_is_filed_comes_back_should_it_fail() {
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("widgets", &["acme/widgets"])]);
    desk.lists(&Outlook::Local, Vec::new());
    desk.issues.open_create(None);
    let ask = desk.expect("its templates", |ask| {
        matches!(ask.request, IssuesRequest::Templates(_))
    });
    desk.settle(&ask, Err(failure(IssueErrorKind::NotFound, "none")));
    desk.issues.sheet_activate();
    desk.issues.set_text("Menu wobbles".to_owned());
    desk.issues.sheet_submit();
    let create = desk.expect("the issue filed", |ask| {
        matches!(ask.request, IssuesRequest::Create(_))
    });
    desk.issues.sheet_back();
    desk.issues.begin_search();
    desk.issues.set_text("wob".to_owned());
    desk.settle(
        &create,
        Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
    );
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::Search, "wob")),
        "the search being typed keeps the keys"
    );
    assert!(
        desk.notice()
            .ends_with("begin a new issue to go on with it")
    );
    desk.issues.clear_search();
    desk.issues.open_create(None);
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::CreateTitle, "Menu wobbles"))
    );
}

fn mentioning_me(desk: &mut Desk) {
    desk.issues.open_filters_sheet();
    desk.issues.sheet_move(1);
    for _ in 0..3 {
        desk.issues.sheet_toggle();
    }
    desk.issues.sheet_back();
}

#[test]
fn a_remote_too_old_to_know_who_is_mentioned_is_left_out_and_named() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    mentioning_me(&mut desk);
    let to_studio =
        |ask: &IssuesAsk| ask.origin == studio() && matches!(ask.request, IssuesRequest::List(_));
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "1", 10)]);
    assert!(
        desk.take(to_studio).is_none(),
        "it is not asked before it is known to understand"
    );
    assert!(desk.issues.is_reading());
    desk.speaks(Some(shaman_protocol::ISSUE_MENTIONS_AND_SORT_SINCE - 1));
    assert!(desk.take(to_studio).is_none());
    assert!(!desk.issues.is_reading());
    assert_eq!(desk.keys(), ["#1"]);
    let banners = desk.issues.banners();
    assert_eq!(
        banners[0].guidance.message,
        "studio can't tell which issues mention you, so none of its are shown — update Shaman \
         on studio"
    );
    // Without that filter it lists as it always has.
    desk.issues.apply_view(&ViewId::Preset(Preset::AllOpen));
    desk.lists(&Outlook::Local, Vec::new());
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    assert!(desk.issues.banners().is_empty());
    // Read again once updated, it is asked.
    mentioning_me(&mut desk);
    desk.issues.refresh();
    desk.speaks(Some(shaman_protocol::ISSUE_MENTIONS_AND_SORT_SINCE));
    desk.lists(&studio(), vec![summary("acme/gears", "3", 30)]);
    desk.lists(&Outlook::Local, Vec::new());
    assert_eq!(desk.keys(), ["#3"]);
    // Read afresh, what it listed shows while it is asked what it speaks.
    desk.issues.refresh();
    assert_eq!(desk.keys(), ["#3"]);
    assert!(desk.issues.is_reading());
    desk.speaks(Some(shaman_protocol::ISSUE_MENTIONS_AND_SORT_SINCE));
    assert_eq!(desk.keys(), ["#3"]);
    desk.lists(&studio(), vec![summary("acme/gears", "4", 40)]);
    assert_eq!(desk.keys(), ["#4"]);
}

#[test]
fn a_remote_too_old_to_read_the_newest_first_says_its_newest_may_be_missing() {
    let mut desk = Desk::arrive(&["studio"]);
    desk.speaks(Some(shaman_protocol::ISSUE_MENTIONS_AND_SORT_SINCE - 1));
    desk.asked.clear();
    desk.issues.open_filters_sheet();
    desk.issues.sheet_move(5);
    desk.issues.sheet_toggle();
    desk.issues.sheet_back();
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    assert_eq!(desk.keys(), ["#2"], "what it lists is no lie");
    assert_eq!(
        desk.issues.banners()[0].guidance.message,
        "studio reads its recently updated issues first, so its newest may be missing — update \
         Shaman on studio"
    );
}

#[test]
fn a_remote_that_cannot_be_asked_what_it_speaks_answers_for_itself() {
    let mut desk = Desk::arrive(&["studio"]);
    mentioning_me(&mut desk);
    let ask = desk.expect("what it speaks", |ask| ask.request == IssuesRequest::Speaks);
    desk.settle(&ask, Err(IssueFailure::new(None, "unreachable")));
    let ask = desk.expect("its listing", |ask| {
        ask.origin == studio()
            && matches!(&ask.request, IssuesRequest::List(request)
                if request.filter.mentions.is_some())
    });
    desk.settle(&ask, Err(IssueFailure::new(None, "unreachable")));
    assert_eq!(
        desk.issues.banners()[0].guidance.message,
        "studio couldn't answer: unreachable"
    );
    // Answering after all, it may have passed the filter over.
    desk.asked.clear();
    desk.issues.refresh();
    desk.gather();
    let ask = desk.expect("what it speaks", |ask| ask.request == IssuesRequest::Speaks);
    desk.settle(&ask, Err(IssueFailure::new(None, "unreachable")));
    desk.lists(&studio(), vec![summary("acme/gears", "2", 20)]);
    assert_eq!(desk.keys(), ["#2"]);
    assert_eq!(
        desk.issues.banners()[0].guidance.message,
        "Couldn't check that studio understands this filter, so what it lists may not match — \
         refresh to check again"
    );
}

#[test]
fn a_workspace_stood_in_before_it_is_listed_is_where_its_issues_begin() {
    let mut desk = Desk::arrive(&[]);
    desk.issues.stand_in(Outlook::Local, workspace("widgets"));
    desk.holds(&Outlook::Local, &[]);
    desk.issues.refresh();
    let ask = desk.expect("the scopes", |ask| ask.request == IssuesRequest::Scopes);
    desk.answer(
        &ask,
        IssuesResponse::Scopes(IssueScopes {
            scopes: vec![IssueScopeEntry {
                scope: scope("acme/widgets"),
                workspace_id: workspace("widgets").id,
                primary: true,
                remote: None,
                issues_enabled: Some(true),
                writable: true,
            }],
            url_patterns: Vec::new(),
        }),
    );
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
    assert_eq!(desk.issues.rows()[0].place, "widgets");
    let IssuesOutcome::StartSession(start) = desk.issues.start_session() else {
        panic!("a session is begun")
    };
    assert_eq!(start.workspace, Some(workspace("widgets")));
}

fn typed(desk: &mut Desk, words: &str) {
    desk.issues.open_comment_sheet();
    desk.issues.type_into(TextField::Comment, words.to_owned());
}

fn comment_written(desk: &Desk) -> &str {
    desk.issues
        .comment_written()
        .map_or("", |sheet| sheet.draft.as_str())
}

#[test]
fn a_comment_stands_where_it_was_written_whatever_opens_over_it() {
    let mut desk = on_an_issue();
    typed(&mut desk, "Half a thought");
    for open in [
        IssuesBrowser::open_labels_sheet as fn(&mut IssuesBrowser),
        IssuesBrowser::open_state_sheet,
        IssuesBrowser::open_link_sheet,
        IssuesBrowser::open_views_sheet,
        IssuesBrowser::open_edit_sheet,
    ] {
        open(&mut desk.issues);
        assert_eq!(comment_written(&desk), "Half a thought");
        desk.issues.sheet_back();
    }
    desk.issues.open_create(None);
    desk.issues.sheet_back();
    desk.issues.open_comment_sheet();
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::Comment, "Half a thought")),
        "and is gone on with as it was"
    );
}

#[test]
fn what_is_written_of_one_issue_is_never_shown_of_another() {
    let mut desk = Desk::arrive(&[]);
    desk.lists(
        &Outlook::Local,
        vec![
            summary("acme/widgets", "12", 500),
            summary("acme/widgets", "11", 400),
        ],
    );
    desk.reads(detail(summary("acme/widgets", "12", 500)));
    typed(&mut desk, "Of twelve");
    let rows = desk.issues.rows();
    desk.issues.select(&rows[1].at);
    desk.issues.settle_writing();
    assert!(desk.issues.sheet().is_none());
    assert_eq!(comment_written(&desk), "");
    desk.issues.select(&rows[0].at);
    assert_eq!(comment_written(&desk), "Of twelve");
}

#[test]
fn an_edit_set_aside_is_drawn_until_it_is_discarded() {
    let mut desk = on_an_issue();
    desk.issues.open_edit_sheet();
    desk.issues
        .type_into(TextField::EditBody, "A better body".to_owned());
    desk.issues
        .type_into(TextField::EditTitle, "A better title".to_owned());
    desk.issues.open_labels_sheet();
    desk.issues.sheet_back();
    let edit = desk.issues.edit_written().expect("the edit stands");
    assert_eq!(
        (edit.title.as_str(), edit.body.as_str()),
        ("A better title", "A better body")
    );
    desk.issues.discard_edit();
    assert!(desk.issues.edit_written().is_none());
}

#[test]
fn a_reaction_pressed_is_given_at_once_and_a_second_waits_aloud() {
    let mut desk = on_an_issue();
    desk.issues.react(None, IssueReactionKind::Heart);
    let IssuesRequest::React(request) = desk.change_ask().request else {
        panic!("a reaction is asked for");
    };
    assert_eq!(
        (request.comment_id, request.reaction, request.add),
        (None, IssueReactionKind::Heart, true)
    );
    desk.issues.react(None, IssueReactionKind::Eyes);
    assert_eq!(
        desk.notice(),
        "Another change to #12 isn't finished yet — try again once it is"
    );
}

#[test]
fn a_filter_chosen_outright_is_shown_at_once() {
    let mut desk = Desk::arrive(&[]);
    desk.holds(
        &Outlook::Local,
        &[("widgets", &["acme/widgets"]), ("gears", &["acme/gears"])],
    );
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
    let hidden = desk.issues.workspace_filters()[1].clone();
    assert_eq!((hidden.label.as_str(), hidden.shown), ("gears", true));
    for choice in [
        FilterChoice::State(IssueListState::Closed),
        FilterChoice::Involvement(Involvement::MentioningMe),
        FilterChoice::Sort(IssueListSort::Created),
        FilterChoice::Labels("bug, help wanted".to_owned()),
        FilterChoice::Assignee("@lin".to_owned()),
        FilterChoice::Workspace {
            origin: hidden.origin,
            id: hidden.id.clone(),
            shown: false,
        },
    ] {
        desk.issues.choose_filter(choice);
    }
    assert_eq!(desk.issues.filter().active(), 6);
    assert!(!desk.issues.workspace_filters()[1].shown);
    desk.gather();
    let last = desk
        .asked
        .iter()
        .rev()
        .find_map(|ask| match &ask.request {
            IssuesRequest::List(request) => Some(request.clone()),
            _ => None,
        })
        .expect("the filter is asked for");
    assert_eq!(last.filter.state, IssueListState::Closed);
    assert_eq!(last.filter.labels, ["bug", "help wanted"]);
    assert_eq!(last.filter.assignee.as_deref(), Some("lin"));
    assert_eq!(last.filter.mentions.as_deref(), Some("@me"));
    assert_eq!(last.hide_workspaces, [hidden.id]);
    desk.issues.reset_filters();
    assert_eq!(desk.issues.filter().active(), 0);
}

#[test]
fn a_saved_view_keeps_the_filters_shown_once_told_to() {
    let mut desk = Desk::arrive(&[]);
    let views = desk.expect("the views", |ask| ask.request == IssuesRequest::SavedViews);
    desk.answer(
        &views,
        IssuesResponse::SavedViews(IssueSavedViews {
            views: vec![IssueSavedView {
                id: "v1".to_owned(),
                name: "Triage".to_owned(),
                filter: IssueFilter::default(),
                hide_workspaces: Vec::new(),
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(1),
            }],
        }),
    );
    desk.issues.apply_view(&ViewId::Saved("v1".to_owned()));
    assert!(!desk.issues.may_refilter_view());
    desk.issues
        .choose_filter(FilterChoice::State(IssueListState::All));
    assert!(desk.issues.may_refilter_view());
    desk.issues.refilter_view();
    let ask = desk.expect("the view", |ask| {
        matches!(ask.request, IssuesRequest::ReplaceView { .. })
    });
    let IssuesRequest::ReplaceView { view_id, input } = &ask.request else {
        unreachable!()
    };
    assert_eq!((view_id.as_str(), input.name.as_str()), ("v1", "Triage"));
    assert_eq!(input.filter.state, IssueListState::All);
    let kept = IssueSavedView {
        id: "v1".to_owned(),
        name: input.name.clone(),
        filter: input.filter.clone(),
        hide_workspaces: Vec::new(),
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(2),
    };
    desk.answer(&ask, IssuesResponse::SavedView(Box::new(kept)));
    assert!(!desk.issues.may_refilter_view());
}

#[test]
fn a_repository_is_chosen_to_file_in_outright() {
    let mut desk = Desk::arrive(&[]);
    desk.holds(
        &Outlook::Local,
        &[("widgets", &["acme/widgets"]), ("gears", &["acme/gears"])],
    );
    desk.issues.open_create(None);
    let gears = desk.issues.create_targets()[1].clone();
    desk.issues.choose_create_target(&gears);
    let Some(IssuesSheet::Create(sheet)) = desk.issues.sheet() else {
        panic!("the form is open");
    };
    assert_eq!(sheet.target.as_ref(), Some(&gears));
    desk.gather();
    assert!(desk.asked.iter().any(|ask| matches!(
        &ask.request,
        IssuesRequest::Templates(request) if request.scope.scope == "acme/gears"
    )));
}

#[test]
fn a_run_that_ended_leaves_nothing_under_way_and_gives_back_what_was_written() {
    let mut desk = on_an_issue();
    typed(&mut desk, "On its way");
    desk.issues.sheet_submit();
    let sent = desk.change_ask();
    desk.issues.note_run_ended();
    let written = desk.issues.comment_written().expect("the comment is kept");
    assert_eq!(written.draft, "On its way");
    assert!(!written.is_saving());
    assert!(
        written
            .failure
            .as_deref()
            .is_some_and(|why| why.contains("the connection to the server was lost"))
    );
    assert!(desk.issues.reading().unwrap().changing.is_none());
    assert!(desk.issues.take_asks().is_empty(), "nobody carries one out");
    // The next run reads it all afresh, and the old one's answer is nothing.
    desk.asked.clear();
    desk.issues.reread();
    desk.answer(&sent, IssuesResponse::ViewRemoved);
    desk.lists(&Outlook::Local, vec![summary("acme/widgets", "12", 500)]);
    desk.reads(detail(summary("acme/widgets", "12", 500)));
    assert_eq!(comment_written(&desk), "On its way");
    desk.issues.sheet_submit();
    desk.change_ask();
}

#[test]
fn what_was_written_for_an_issue_now_read_only_is_given_back_to_copy() {
    let mut desk = on_an_issue();
    typed(&mut desk, "Worth keeping");
    desk.issues.sheet_submit();
    let ask = desk.change_ask();
    desk.issues.sheet_back();
    desk.settle(&ask, Err(failure(IssueErrorKind::ReadOnly, "read-only")));
    assert!(
        desk.notice()
            .ends_with("What you wrote is kept — comment on #12 again to copy it"),
        "{}",
        desk.notice()
    );
    desk.issues.open_comment_sheet();
    assert_eq!(
        desk.issues.text_field(),
        Some((TextField::Comment, "Worth keeping"))
    );
    assert!(
        desk.sheet_failure()
            .unwrap()
            .ends_with("What you wrote is kept here to copy")
    );
    desk.gather();
    desk.asked.clear();
    desk.issues.sheet_submit();
    desk.gather();
    assert!(desk.asked.is_empty(), "it cannot be sent");
    assert!(desk.sheet_failure().is_some());
    // With nothing kept, nothing is written of it.
    desk.issues.sheet_back();
    desk.issues.sheet_back();
    desk.issues.open_comment_sheet();
    assert_eq!(desk.issues.sheet(), None);
}

#[test]
fn a_failure_landing_while_the_reader_is_away_is_said_as_they_come_back() {
    let mut desk = on_an_issue();
    typed(&mut desk, "Long thoughts");
    desk.issues.sheet_submit();
    let comment = desk.change_ask();
    desk.issues.sheet_back();
    desk.issues.leave();
    desk.settle(
        &comment,
        Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
    );
    desk.issues.say("Filed #13", StatusRole::Success);
    desk.issues
        .say("Couldn't file the issue", StatusRole::Error);
    desk.issues.arrive([]);
    let said = desk.notice().to_owned();
    assert!(said.starts_with("Couldn't add the comment: "), "{said}");
    assert!(said.contains("comment on #12 again"), "{said}");
    assert!(said.ends_with("Couldn't file the issue"), "{said}");
    desk.issues.dismiss_notice();
    desk.issues.leave();
    desk.issues.arrive([]);
    assert_eq!(desk.notice(), "", "once seen it is not said again");
}

#[test]
fn two_issues_that_could_not_be_filed_are_both_kept() {
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("widgets", &["acme/widgets"])]);
    desk.lists(&Outlook::Local, Vec::new());
    let mut filed = Vec::new();
    for title in ["The first", "The second"] {
        desk.issues.open_create(None);
        let ask = desk.expect("its templates", |ask| {
            matches!(ask.request, IssuesRequest::Templates(_))
        });
        desk.settle(&ask, Err(failure(IssueErrorKind::NotFound, "none")));
        desk.issues.sheet_activate();
        desk.issues.set_text(title.to_owned());
        desk.issues.sheet_submit();
        filed.push(desk.expect("the issue filed", |ask| {
            matches!(ask.request, IssuesRequest::Create(_))
        }));
        desk.issues.sheet_back();
    }
    for ask in &filed {
        desk.settle(
            ask,
            Err(failure(IssueErrorKind::UpstreamUnavailable, "down")),
        );
    }
    for title in ["The first", "The second"] {
        desk.issues.open_create(None);
        assert_eq!(
            desk.issues.text_field(),
            Some((TextField::CreateTitle, title))
        );
        desk.issues.sheet_submit();
        let ask = desk.expect("the issue filed", |ask| {
            matches!(ask.request, IssuesRequest::Create(_))
        });
        desk.answer(
            &ask,
            IssuesResponse::Detail(Box::new(detail(summary("acme/widgets", title, 900)))),
        );
    }
}

#[test]
fn a_label_keeps_its_colour_as_a_narrower_search_reads_others() {
    let coloured = |name: &str, color: &str| IssueLabel {
        color: Some(color.to_owned()),
        ..label(name)
    };
    let candidates = |labels: Vec<IssueLabel>| {
        IssuesResponse::Candidates(IssueCandidates {
            labels,
            ..IssueCandidates::default()
        })
    };
    let mut desk = Desk::arrive(&[]);
    desk.holds(&Outlook::Local, &[("widgets", &["acme/widgets"])]);
    desk.lists(&Outlook::Local, Vec::new());
    desk.issues.open_create(None);
    let ask = desk.expect("its templates", |ask| {
        matches!(ask.request, IssuesRequest::Templates(_))
    });
    desk.answer(&ask, IssuesResponse::Templates(templates()));
    desk.issues.sheet_activate();
    desk.issues.read_draft_labels();
    for labels in [
        vec![coloured("bug", "d73a4a"), coloured("docs", "0075ca")],
        vec![coloured("docs", "ffffff")],
    ] {
        let ask = desk
            .take(|ask| matches!(ask.request, IssuesRequest::Candidates(_)))
            .unwrap_or_else(|| {
                desk.issues.focus_create_field(CreateField::Labels);
                desk.issues.sheet_activate();
                desk.expect("the labels", |ask| {
                    matches!(ask.request, IssuesRequest::Candidates(_))
                })
            });
        desk.answer(&ask, candidates(labels));
    }
    let Some(IssuesSheet::Create(sheet)) = desk.issues.sheet() else {
        panic!("the form is open");
    };
    let color = |name| sheet.label(name).color;
    assert_eq!(color("bug").as_deref(), Some("d73a4a"));
    assert_eq!(color("docs").as_deref(), Some("ffffff"), "as last read");
}
