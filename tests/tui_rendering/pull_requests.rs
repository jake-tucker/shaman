//! A Session's work on pull requests, fed from fixtures as the runtime would
//! answer it: what the Sidebar and the header say of it, its links and
//! watches, its git actions, and a pull request checked out onto a Landing.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use shaman::{
    managed_client::{ManagedEvent, SessionEvent},
    protocol::{
        AgentSelection, AsideVisibility, CheckoutAssociation, CheckoutId, CheckoutKind,
        CheckoutRevision, CheckoutStateChanged, CheckoutSummary, CopyProvenance, EffectiveSettings,
        ExecutionDirectory, ForgeKind, GeneratedCommitMessage, GeneratedPullRequestDraft,
        GitActionError, GitActionErrorKind, GitActionEvent, GitActionEventKind, GitActionId,
        GitActionOutcome, GitActionPhase, GitCommitOutcome, GitHookStream, GitStackedAction,
        IssueLinkSource, IssueRef, IssueTrackerKind, ModelId, ProviderId, PullRequestCheck,
        PullRequestCheckState, PullRequestCheckout, PullRequestChecksState, PullRequestLinkSource,
        PullRequestMergeability, PullRequestRef, PullRequestReviewDecision, PullRequestSnapshot,
        PullRequestState, PullRequestStatus, PullRequestStatuses, PullRequestWatchSummary,
        PullRequestWatchUntil, PushTarget, Repository, RepositoryId, RepositoryLocation,
        ResolvedPullRequest, ResolvedWorkspace, SessionIssueLink, SessionListItem,
        SessionPullRequestLink, SessionSnapshot, SessionTimestamp, SettingsSnapshot,
        SidebarRowDensity, SidebarVisibility, SourceControlAvailability, SourceControlCapabilities,
        WatchKind, WatchPullRequestAnswer, WatchSummary, WorkingTreeChange, WorkingTreeFile,
        WorkingTreeStatus, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, SemanticCommandId, WorkAnswer,
        WorkAsk, WorkspaceResolutionSurface,
    },
};
use shaman_client_model::pull_request_work::{
    CONFIRMS_AFTER_MS, WorkFailure, WorkRequest, WorkResponse,
};

use crate::tui_rendering::support::{
    WorkspaceDir, buffer_rows, connected_application, deliver_settings, enter_session,
    fixture_instance_id, invoke, left_click_at, listed_session, ready_health,
    rendered_application_buffer, text_position, workspace_dir, workspace_resolution,
};

const NOW: u64 = 1_800_000_000_000;
const WIDE: (u16, u16) = (140, 44);
const BRANCH: &str = "steady-menu";

fn named(number: u64) -> PullRequestRef {
    PullRequestRef {
        forge: ForgeKind::GitHub,
        host: "github.com".to_owned(),
        repository: "acme/widgets".to_owned(),
        number,
    }
}

fn snapshot_of(title: &str) -> PullRequestSnapshot {
    PullRequestSnapshot {
        state: PullRequestState::Open,
        is_draft: false,
        title: title.to_owned(),
        head_branch: BRANCH.to_owned(),
        base_branch: "main".to_owned(),
        author: Some("octocat".to_owned()),
        checks_state: PullRequestChecksState::Pending,
        review_decision: PullRequestReviewDecision::ReviewRequired,
        mergeability: PullRequestMergeability::Mergeable,
        additions: 1,
        deletions: 1,
        changed_files: 1,
        updated_at: SessionTimestamp(NOW),
        synced_at: SessionTimestamp(NOW),
    }
}

fn link(number: u64, title: &str) -> SessionPullRequestLink {
    SessionPullRequestLink {
        pull_request: named(number),
        url: Some(named(number).page()),
        source: PullRequestLinkSource::Created,
        linked_at: SessionTimestamp(NOW),
        snapshot: Some(snapshot_of(title)),
        watch: None,
    }
}

fn watched(
    mut link: SessionPullRequestLink,
    until: PullRequestWatchUntil,
    holding: bool,
) -> SessionPullRequestLink {
    link.watch = Some(PullRequestWatchSummary {
        until,
        holding,
        checks_pending: Some(holding),
        started_at: SessionTimestamp(NOW - 600_000),
        holding_since: holding.then_some(SessionTimestamp(NOW - 120_000)),
        last_checked_at: Some(SessionTimestamp(NOW - 12 * 60_000)),
    });
    link
}

fn issue_link() -> SessionIssueLink {
    SessionIssueLink {
        issue: IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: "github.com".to_owned(),
            site: String::new(),
            scope: "acme/widgets".to_owned(),
            key: "1050".to_owned(),
            connection_id: None,
        },
        display_key: "#1050".to_owned(),
        title: "The menu wobbles".to_owned(),
        url: "https://github.com/acme/widgets/issues/1050".to_owned(),
        source: IssueLinkSource::Manual,
        linked_at: SessionTimestamp(NOW),
    }
}

fn tree(repository: RepositoryId, changed: &[&str]) -> WorkingTreeStatus {
    WorkingTreeStatus {
        repository_id: repository,
        branch: Some(BRANCH.to_owned()),
        head_sha: Some("a".repeat(40)),
        staged: Vec::new(),
        unstaged: changed
            .iter()
            .map(|path| WorkingTreeFile {
                path: (*path).to_owned(),
                change: WorkingTreeChange::Modified,
            })
            .collect(),
        untracked: Vec::new(),
        is_default_branch: false,
        has_upstream: true,
        upstream_ref: Some(format!("origin/{BRANCH}")),
        ahead_count: 0,
        behind_count: 0,
        ahead_of_default_count: 0,
        default_base_branch: Some("origin/main".to_owned()),
        shipped_by_merged_pr: false,
        pull_request: None,
        push_target: Some(PushTarget {
            remote: "origin".to_owned(),
            branch: Some(BRANCH.to_owned()),
            repository: Some("acme/widgets".to_owned()),
            host: Some("github.com".to_owned()),
        }),
        new_branch_push_target: None,
        base_branches: vec!["main".to_owned(), "release/0.9".to_owned()],
    }
}

/// An Application with a Session open in a Worktree on [`BRANCH`], and the
/// asks it makes of its Server.
struct Desk {
    app: Application,
    holder: WorkspaceDir,
    session: SessionSnapshot,
    checkout: CheckoutAssociation,
    settings: EffectiveSettings,
    asked: Vec<WorkAsk>,
    /// How far past [`NOW`] the Session clock stands, in milliseconds.
    elapsed: Arc<AtomicU64>,
}

impl Desk {
    fn open() -> Self {
        Self::linking(Vec::new(), Vec::new())
    }

    fn linking(pull_requests: Vec<SessionPullRequestLink>, issues: Vec<SessionIssueLink>) -> Self {
        let holder = workspace_dir();
        let elapsed = Arc::new(AtomicU64::new(0));
        let clock = Arc::clone(&elapsed);
        let mut app = connected_application(holder.path())
            .with_session_clock(move || SessionTimestamp(NOW + clock.load(Ordering::SeqCst)));
        let mut settings = EffectiveSettings::default();
        settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
        settings.aside.initial_visibility = AsideVisibility::Hidden;
        deliver_settings(&mut app, settings.clone());
        let (_, mut session) = enter_session(&mut app, holder.path());
        let repository = RepositoryId::from_metadata("git", holder.path());
        let checkout = CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: CheckoutId::from_root(&repository, holder.path()),
            repository,
            root: holder.path().to_owned(),
            kind: CheckoutKind::Main,
        };
        session.title = "Steady the menu".to_owned();
        session.session.checkout = Some(checkout.clone());
        session.linked_pull_requests = pull_requests;
        session.linked_issues = issues;
        let mut desk = Self {
            app,
            holder,
            session,
            checkout,
            settings,
            asked: Vec::new(),
            elapsed,
        };
        desk.show();
        desk.app
            .handle_event(ApplicationEvent::Managed(
                ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
                    checkout_id: desk.checkout.id.clone(),
                    checkout_state: Some(desk.summary()),
                }),
            ))
            .unwrap();
        desk.gather();
        desk
    }

    fn summary(&self) -> CheckoutSummary {
        CheckoutSummary {
            association: self.checkout.clone(),
            revision: Some(CheckoutRevision::Branch {
                name: BRANCH.to_owned(),
                commit: Some("a".repeat(40)),
            }),
            availability: SourceControlAvailability::Available,
        }
    }

    /// Lands the Session as it stands on the open view.
    fn show(&mut self) {
        self.app
            .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
                self.session.clone(),
            )))
            .unwrap();
    }

    fn gather(&mut self) {
        self.asked.extend(self.app.take_work_asks());
    }

    fn take(&mut self, is: impl Fn(&WorkRequest) -> bool) -> Option<WorkAsk> {
        self.gather();
        let at = self.asked.iter().position(|ask| is(&ask.request))?;
        Some(self.asked.remove(at))
    }

    fn expect(&mut self, what: &str, is: impl Fn(&WorkRequest) -> bool) -> WorkAsk {
        self.take(is)
            .unwrap_or_else(|| panic!("{what} is asked for, of {:?}", self.asked))
    }

    fn settle(
        &mut self,
        ask: &WorkAsk,
        result: Result<WorkResponse, WorkFailure>,
    ) -> ApplicationTransition {
        let transition = self
            .app
            .handle_event(ApplicationEvent::Work(WorkAnswer { id: ask.id, result }))
            .expect("the answer lands");
        self.gather();
        transition
    }

    fn answer(&mut self, ask: &WorkAsk, response: WorkResponse) -> ApplicationTransition {
        self.settle(ask, Ok(response))
    }

    /// Answers how the Worktree stands.
    fn stands(&mut self, status: WorkingTreeStatus) {
        let ask = self.expect("the working tree", |request| {
            matches!(request, WorkRequest::WorkingTree { .. })
        });
        self.answer(&ask, WorkResponse::WorkingTree(Box::new(status)));
    }

    fn changes(&mut self, files: &[&str]) {
        let status = tree(self.checkout.repository.clone(), files);
        self.stands(status);
    }

    fn press(&mut self, code: KeyCode) -> ApplicationTransition {
        self.chord(code, KeyModifiers::NONE)
    }

    fn chord(&mut self, code: KeyCode, modifiers: KeyModifiers) -> ApplicationTransition {
        let transition = self
            .app
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
            .unwrap();
        self.gather();
        transition
    }

    fn leader(&mut self, letter: char) {
        self.chord(KeyCode::Char('x'), KeyModifiers::CONTROL);
        self.press(KeyCode::Char(letter));
    }

    fn write(&mut self, text: &str) {
        for character in text.chars() {
            self.press(KeyCode::Char(character));
        }
    }

    fn frame(&self, (width, height): (u16, u16)) -> String {
        let buffer = rendered_application_buffer(&self.app, width, height);
        buffer_rows(&buffer).join("\n")
    }

    /// Reads what is drawn, for long enough that the next press is meant.
    fn look(&mut self) {
        self.frame(WIDE);
        self.elapsed.fetch_add(CONFIRMS_AFTER_MS, Ordering::SeqCst);
    }

    fn header(&self, width: u16) -> String {
        self.frame((width, 30))
            .lines()
            .next()
            .expect("a header")
            .to_owned()
    }

    fn click(&mut self, size: (u16, u16), text: &str) -> ApplicationTransition {
        let buffer = rendered_application_buffer(&self.app, size.0, size.1);
        let at = text_position(&buffer, text);
        let transition = left_click_at(&mut self.app, at);
        self.gather();
        transition
    }

    /// Lists the open Session, holding `items` beside it, in a Sidebar whose
    /// rows are drawn at `density`.
    fn list(&mut self, density: SidebarRowDensity, beside: Vec<SessionListItem>) {
        self.settings.sidebar.initial_visibility = SidebarVisibility::Shown;
        self.settings.sidebar.row_density = density;
        let transition = self
            .app
            .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
                SettingsSnapshot {
                    settings: self.settings.clone(),
                    pinned: Default::default(),
                    diagnostics: Vec::new(),
                },
            )))
            .unwrap();
        let request = match transition {
            ApplicationTransition::ListSessions(request) => request,
            // Shown already, it is hidden and shown again to be listed anew.
            _ => (0..2)
                .find_map(
                    |_| match invoke(&mut self.app, SemanticCommandId::SidebarToggle) {
                        ApplicationTransition::ListSessions(request) => Some(request),
                        _ => None,
                    },
                )
                .expect("a Sidebar shown lists its Sessions"),
        };
        let mut sessions = vec![self.row()];
        sessions.extend(beside);
        self.app
            .handle_event(ApplicationEvent::SessionsListed { request, sessions })
            .unwrap();
        self.gather();
    }

    fn row(&self) -> SessionListItem {
        let mut item = listed_session(
            self.session.session.id,
            &self.session.title,
            self.holder.path(),
            NOW,
            NOW,
        );
        if let SessionListItem::Readable(summary) = &mut item {
            summary.session.checkout = Some(self.checkout.clone());
            summary.checkout_state = Some(self.summary());
            summary.linked_pull_requests = self.session.linked_pull_requests.clone();
        }
        item
    }
}

#[track_caller]
fn assert_shows(frame: &str, expected: &[&str]) {
    for text in expected {
        assert!(frame.contains(text), "{text:?} is not shown in:\n{frame}");
    }
}

#[track_caller]
fn assert_hides(frame: &str, unexpected: &[&str]) {
    for text in unexpected {
        assert!(!frame.contains(text), "{text:?} is shown in:\n{frame}");
    }
    assert!(!frame.contains('👁'), "no eye stands anywhere in the TUI");
}

/// The rows of `frame` as the Sidebar's column has them, with no padding.
fn column(frame: &str) -> Vec<String> {
    frame
        .lines()
        .map(|line| line.split('│').next().unwrap_or_default().trim().to_owned())
        .collect()
}

// ---- The Sidebar ----

#[test]
fn a_row_says_its_pull_request_by_its_density_and_nothing_of_its_watch() {
    let held = watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Checks,
        true,
    );
    let mut desk = Desk::linking(vec![held], Vec::new());
    desk.list(SidebarRowDensity::Detailed, Vec::new());
    let frame = desk.frame(WIDE);
    let rows = column(&frame);
    let title = rows
        .iter()
        .position(|row| row.contains("Steady the menu"))
        .expect("the row's title");
    assert!(
        rows[title + 1].contains(BRANCH) && rows[title + 1].ends_with("● #142"),
        "{:?}",
        &rows[title..title + 2]
    );
    assert_hides(&frame, &["Pull request ─", "(until: checks)"]);

    desk.list(SidebarRowDensity::Balanced, Vec::new());
    let rows = column(&desk.frame(WIDE));
    let title = rows
        .iter()
        .position(|row| row.contains("Steady the menu"))
        .expect("the row's title");
    assert!(rows[title].ends_with("now"), "{:?}", rows[title]);
    assert!(
        rows[title + 1].contains(BRANCH)
            && rows[title + 1].ends_with(" #142")
            && !rows[title + 1].contains('●'),
        "{:?}",
        rows[title + 1]
    );
}

#[test]
fn a_row_of_one_line_leaves_the_rest_to_a_card_at_the_foot() {
    let held = watched(
        link(142, "Steady the menu for good"),
        PullRequestWatchUntil::Checks,
        true,
    );
    let mut desk = Desk::linking(vec![held], Vec::new());
    desk.list(SidebarRowDensity::Compact, Vec::new());
    let frame = desk.frame(WIDE);
    let rows = column(&frame);
    let row = rows
        .iter()
        .find(|row| row.contains("Steady the menu") && row.ends_with("now"))
        .expect("the row");
    assert!(row.ends_with("#142 now"), "{row:?}");
    assert_shows(
        &frame,
        &[
            " Pull request ",
            "● #142 Steady the menu for good",
            "checks running",
            "Watching · holding (until: checks)",
        ],
    );
    let foot = frame.lines().count() - 1;
    assert!(
        frame.lines().nth(foot).is_some_and(|row| row.contains('└')),
        "the card stands at the column's foot:\n{frame}"
    );
    // Too short a column keeps its room for the list.
    assert_hides(&desk.frame((140, 13)), &[" Pull request "]);

    desk.session.linked_pull_requests = vec![watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Merged,
        false,
    )];
    desk.session.revision.0 += 1;
    desk.show();
    assert_shows(&desk.frame(WIDE), &["Watching · quiet (until: merged)"]);
}

#[test]
fn a_row_linking_none_says_what_is_not_pushed_and_a_settled_one_its_pull_request() {
    for density in [
        SidebarRowDensity::Detailed,
        SidebarRowDensity::Balanced,
        SidebarRowDensity::Compact,
    ] {
        let mut desk = Desk::open();
        let mut status = tree(desk.checkout.repository.clone(), &[]);
        status.ahead_count = 3;
        desk.stands(status);
        let mut settled = listed_session(
            shaman::protocol::SessionId::new(),
            "An older thing",
            desk.holder.path(),
            NOW,
            NOW,
        );
        if let SessionListItem::Readable(summary) = &mut settled {
            summary.settled_at = Some(SessionTimestamp(NOW));
            let mut merged = link(138, "An older thing");
            merged.snapshot.as_mut().unwrap().state = PullRequestState::Merged;
            summary.linked_pull_requests = vec![merged];
        }
        desk.list(density, vec![settled]);
        desk.click(WIDE, "▸ Settled");
        let frame = desk.frame(WIDE);
        assert_shows(&frame, &["↑3"]);
        assert_hides(&frame, &[" Pull request "]);
        let rows = column(&frame);
        let row = rows
            .iter()
            .find(|row| row.contains("An older thing"))
            .expect("the settled row");
        assert!(row.contains(" #138 ") && !row.contains('◈'), "{row:?}");
    }
}

// ---- The header and the Aside ----

#[test]
fn the_header_says_what_is_linked_and_wanted_by_the_room_it_has() {
    let held = watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Checks,
        true,
    );
    let mut desk = Desk::linking(vec![held], vec![issue_link()]);
    desk.changes(&["menu.rs"]);
    let wide = desk.header(140);
    assert!(
        wide.trim_end()
            .ends_with("● #142 ⠸ · checks +1 ▾  [Commit, push & PR ▾]"),
        "{wide:?}"
    );
    assert_shows(&wide, &[BRANCH, "Steady the menu"]);
    for (width, says, never) in [
        (100, "· checks +1 ▾  [Commit, push & PR ▾]", ""),
        (99, "● #142 ⠸ +1 ▾  [Commit, push & PR ▾]", "· checks"),
        (88, "[Commit, push & PR ▾]", "· checks"),
        (87, "● #142 ⠸ +1 ▾  [git ▾]", "Commit"),
        (50, "● #142 ⠸ +1 ▾  [git ▾]", "Commit"),
    ] {
        let header = desk.header(width);
        assert!(header.contains(says), "at {width}: {header:?}");
        assert!(
            never.is_empty() || !header.contains(never),
            "at {width}: {header:?}"
        );
    }
    // However narrow it is, nothing runs into anything else.
    for width in 28..=200 {
        let header = desk.header(width);
        if let Some(at) = header.find('●')
            && let Some(title) = header.find("Steady")
        {
            assert!(
                header[..at].len() >= title + 2 && header[..at].ends_with("  ")
                    || header[..at].trim_end().ends_with(BRANCH)
                    || header[..at].contains('…'),
                "at {width}: {header:?}"
            );
        }
        assert!(header.chars().count() <= usize::from(width), "{header:?}");
    }
}

#[test]
fn the_header_links_nothing_where_nothing_is_linked_and_an_issue_where_only_one_is() {
    let mut desk = Desk::open();
    desk.changes(&[]);
    let header = desk.header(140);
    assert!(header.trim_end().ends_with("[git ▾]"), "{header:?}");
    assert_hides(&header, &["#", "●"]);
    let issues = Desk::linking(Vec::new(), vec![issue_link()]);
    assert_shows(&issues.header(140), &["⊙ #1050 ▾  [git ▾]"]);
}

#[test]
fn each_part_of_the_header_opens_what_it_says() {
    let size = (140, 30);
    let mut desk = Desk::linking(vec![link(142, "Steady the menu")], Vec::new());
    desk.changes(&["menu.rs"]);
    desk.click(size, "● #142");
    assert_shows(&desk.frame(WIDE), &["Links and watches"]);
    desk.press(KeyCode::Esc);
    desk.click(size, "[Commit, push");
    assert_shows(&desk.frame(WIDE), &["Git actions · steady-menu"]);
    desk.press(KeyCode::Esc);
    desk.click(size, BRANCH);
    assert_shows(&desk.frame(WIDE), &["Checkout pull request"]);
}

#[test]
fn the_aside_is_as_it_was_whatever_the_session_links() {
    let aside = |links: Vec<SessionPullRequestLink>| {
        let mut desk = Desk::linking(links, Vec::new());
        desk.settings.aside.initial_visibility = AsideVisibility::Shown;
        invoke(&mut desk.app, SemanticCommandId::AsideToggle);
        let buffer = rendered_application_buffer(&desk.app, 180, 40);
        let (from, _) = text_position(&buffer, "Subagents");
        let area = Rect::new(from, 0, 180 - from, 40);
        area.positions()
            .map(|at| buffer[at].symbol().to_owned())
            .collect::<String>()
    };
    let linked = watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Checks,
        true,
    );
    assert_eq!(aside(vec![linked]), aside(Vec::new()));
}

// ---- Links and watches ----

fn is_watch(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::Watch { .. })
}

#[test]
fn the_links_are_listed_watched_expanded_and_let_go_of_by_their_keys() {
    let mut desk = Desk::linking(
        vec![
            link(142, "Steady\u{1b}]8;;https://evil.test\u{7} the menu"),
            watched(
                link(9, "Polish the bar"),
                PullRequestWatchUntil::Merged,
                false,
            ),
        ],
        vec![issue_link()],
    );
    desk.leader('k');
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "Pull requests (2) · Issues (1)",
            "[a] + Link…",
            "● #142 Steady]8;;https://evil.test the menu",
            "opened here",
            "steady-menu → main · ⠸ checks running · review required · mergeable",
            "Not watched [w] Watch [e] Checks",
            "Watching · quiet · checked within the last 12m until: checks | merged",
            "⊙ #1050 The menu wobbles",
        ],
    );
    assert_hides(&frame, &["\u{1b}", "\u{7}"]);

    // It opens on the one the header says, which is watched already.
    assert_shows(&frame, &["› ● #9 Polish the bar"]);
    desk.press(KeyCode::Home);
    desk.press(KeyCode::Char('w'));
    assert_shows(&desk.frame(WIDE), &["Changing…"]);
    let ask = desk.expect("a watch", is_watch);
    desk.answer(&ask, WorkResponse::Watched(Box::default()));
    assert_shows(
        &desk.frame(WIDE),
        &["Watching #142 until its checks finish"],
    );
    let held = watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Checks,
        true,
    );
    desk.session.linked_pull_requests[0] = held;
    desk.session.revision.0 += 1;
    desk.show();
    desk.gather();
    assert_shows(
        &desk.frame(WIDE),
        &["Watching · holding 2m until: checks | merged [w] Stop watching"],
    );
    assert_eq!(
        desk.app.work_wakeup(),
        Some(std::time::Duration::from_secs(60)),
        "it wakes the reader as the minutes it says move, and not before"
    );
    desk.press(KeyCode::Char('u'));
    let ask = desk.expect("until another moment", is_watch);
    assert!(matches!(&ask.request, WorkRequest::Watch { request, .. }
        if request.until == Some(PullRequestWatchUntil::Merged)));

    desk.press(KeyCode::Char('e'));
    let ask = desk.expect("its checks", |request| {
        matches!(request, WorkRequest::Checks { .. })
    });
    desk.answer(
        &ask,
        WorkResponse::Checks(PullRequestStatuses {
            statuses: vec![PullRequestStatus {
                pull_request: named(142),
                url: None,
                snapshot: None,
                checks: Some(vec![
                    PullRequestCheck {
                        name: "build / linux".to_owned(),
                        state: PullRequestCheckState::Pending,
                        url: None,
                        required: true,
                    },
                    PullRequestCheck {
                        name: "lint".to_owned(),
                        state: PullRequestCheckState::Failure,
                        url: None,
                        required: false,
                    },
                ]),
                problem: None,
            }],
        }),
    );
    assert_shows(
        &desk.frame(WIDE),
        &[
            "⠸ build / linux  running · required",
            "✗ lint  failed",
            "[e] Hide checks",
        ],
    );
    desk.press(KeyCode::End);
    assert_shows(&desk.frame(WIDE), &["› ⊙ #1050"]);
    assert!(desk.app.work_wakeup().is_some(), "its ages are still drawn");
    desk.press(KeyCode::Esc);
    assert_hides(&desk.frame(WIDE), &["Links and watches"]);
    assert_eq!(desk.app.work_wakeup(), None);
}

#[test]
fn a_link_opens_its_page_and_a_linked_issue_opens_among_the_issues() {
    let mut desk = Desk::linking(vec![link(142, "Steady the menu")], vec![issue_link()]);
    desk.leader('k');
    assert_eq!(
        desk.press(KeyCode::Char('o')),
        ApplicationTransition::OpenHyperlink("https://github.com/acme/widgets/pull/142".to_owned())
    );
    desk.press(KeyCode::Char('j'));
    desk.press(KeyCode::Char('o'));
    assert!(desk.app.issues().is_open() && !desk.app.work().is_open());
    assert_eq!(desk.app.issues().selected().unwrap().issue.key, "1050");
}

#[test]
fn something_more_is_linked_by_what_is_written_of_it() {
    let mut desk = Desk::open();
    desk.leader('k');
    assert_shows(&desk.frame(WIDE), &["Press a to link one"]);
    desk.press(KeyCode::Char('a'));
    assert_shows(
        &desk.frame(WIDE),
        &["(●) Pull request   ( ) Issue", "Reference: #159"],
    );
    desk.press(KeyCode::Tab);
    assert_shows(&desk.frame(WIDE), &["( ) Pull request   (●) Issue"]);
    desk.press(KeyCode::Tab);
    desk.write("#159");
    desk.press(KeyCode::Enter);
    let ask = desk.expect("what it names", |request| {
        matches!(request, WorkRequest::ResolvePullRequest(_))
    });
    assert_shows(&desk.frame(WIDE), &["Reference: #159", "Linking…"]);
    desk.settle(
        &ask,
        Err(WorkFailure::said("there is no such pull request")),
    );
    assert_shows(
        &desk.frame(WIDE),
        &["Reference: #159", "There is no such pull request"],
    );
    desk.press(KeyCode::Esc);
    assert_shows(&desk.frame(WIDE), &["Links and watches"]);
}

#[test]
fn watching_by_a_command_is_said_beside_the_composer() {
    let mut desk = Desk::linking(vec![link(142, "Steady the menu")], Vec::new());
    desk.write("/watch merged");
    desk.press(KeyCode::Esc);
    desk.press(KeyCode::Enter);
    let ask = desk.expect("a watch", is_watch);
    desk.answer(
        &ask,
        WorkResponse::Watched(Box::new(WatchPullRequestAnswer {
            linked_pull_requests: Vec::new(),
            already_ended_state: Some(PullRequestState::Closed),
        })),
    );
    desk.gather();
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &["#142 is closed already, so there's nothing left to watch"],
    );
    assert_hides(&frame, &["/watch merged"]);

    let mut none = Desk::open();
    none.write("/watch");
    none.press(KeyCode::Esc);
    none.press(KeyCode::Enter);
    assert!(none.take(is_watch).is_none());
    assert_shows(&none.frame(WIDE), &["No pull request is linked to watch"]);
}

#[test]
fn escape_in_an_empty_composer_stops_what_holds_a_session_monitoring() {
    let held = watched(
        link(142, "Steady the menu"),
        PullRequestWatchUntil::Checks,
        true,
    );
    let mut desk = Desk::linking(vec![held], Vec::new());
    desk.session.session.status = shaman::protocol::SessionStatus::Idle;
    desk.session.session.monitoring_since = Some(SessionTimestamp(NOW - 120_000));
    desk.session.watches = vec![WatchSummary {
        description: "Watching pull request #142".to_owned(),
        started_at: SessionTimestamp(NOW - 120_000),
        kind: WatchKind::PullRequest,
    }];
    desk.session.revision.0 += 1;
    desk.show();
    assert_shows(
        &desk.frame(WIDE),
        &["Monitoring", "Watching pull request #142"],
    );
    desk.press(KeyCode::Esc);
    let ApplicationTransition::InterruptSession { session } = desk.press(KeyCode::Esc) else {
        panic!("its watches are stopped");
    };
    assert_eq!(session.session_id, desk.session.session.id);
}

// ---- Stacked git actions ----

fn is_message(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::WriteCommitMessage(_))
}

fn is_draft(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::WritePullRequest(_))
}

fn is_begin(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::BeginAction(_))
}

fn event(seq: u64, event: GitActionEventKind) -> WorkResponse {
    WorkResponse::ActionEvent(Box::new(GitActionEvent {
        seq,
        at: SessionTimestamp(NOW),
        event,
    }))
}

fn outcome() -> GitActionOutcome {
    GitActionOutcome {
        branch: None,
        commit: None,
        push: None,
        pr: None,
        failed_phase: None,
        error: None,
    }
}

/// Begins the action set out, answering the ask following it.
fn begin(desk: &mut Desk) -> (WorkAsk, WorkAsk) {
    desk.look();
    desk.press(KeyCode::Enter);
    let begun = desk.expect("the action", is_begin);
    desk.answer(&begun, WorkResponse::ActionBegun(GitActionId::default()));
    let follow = desk.expect("its events", |request| {
        matches!(request, WorkRequest::FollowAction { .. })
    });
    (begun, follow)
}

#[test]
fn an_action_is_set_out_file_by_file_with_words_its_reader_may_change() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["bar.rs", "menu\u{202e}.rs"]);
    let message = desk.expect("a commit message", is_message);
    let draft = desk.expect("a draft", is_draft);
    assert_shows(&desk.frame(WIDE), &["Writing…"]);
    desk.answer(
        &message,
        WorkResponse::CommitMessage(Box::new(GeneratedCommitMessage {
            subject: "Change bar.rs and menu.rs".to_owned(),
            body: String::new(),
            branch: None,
            provenance: CopyProvenance {
                generated_by_errand: false,
                fallback_reason: Some("the provider took too long".to_owned()),
            },
        })),
    );
    desk.answer(
        &draft,
        WorkResponse::PullRequestDraft(Box::new(GeneratedPullRequestDraft {
            title: "Steady the menu".to_owned(),
            body: "## Summary".to_owned(),
            base_branch: "main".to_owned(),
            template: Some(".github/PULL_REQUEST_TEMPLATE.md".to_owned()),
            provenance: CopyProvenance {
                generated_by_errand: true,
                fallback_reason: None,
            },
        })),
    );
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "[1] Commit",
            "[5] Commit, push & PR",
            "[b] [ ] New branch",
            "[d] [ ] Draft",
            "[B] Base: default (main)",
            "[f] Files: all changes (2)",
            "Phases: ○ Commit → ○ Push → ○ Create PR",
            "Change bar.rs and menu.rs",
            "This says only what Git does of the change: the provider took too long",
            "Follows .github/PULL_REQUEST_TEMPLATE.md",
            "## Summary",
            "Commits 2 files to steady-menu: “Change bar.rs and menu.rs”",
            "Pushes it to origin (acme/widgets)",
            "Opens a pull request into main: “Steady the menu”",
            "Everything to commit (2)",
            "  M bar.rs",
            "[r] Regenerate",
            "Enter commit, push & PR",
        ],
    );
    desk.press(KeyCode::Char('f'));
    desk.press(KeyCode::Char('j'));
    desk.press(KeyCode::Char(' '));
    assert_shows(
        &desk.frame(WIDE),
        &[
            "Files: selected (1/2)",
            "  [x] M bar.rs",
            "› [ ] M menu.rs",
            "The changes have moved since this was written",
        ],
    );
    desk.press(KeyCode::Char('e'));
    desk.write("!");
    assert_shows(&desk.frame(WIDE), &["Change bar.rs and menu.rs!"]);
    // A field being written in is never off the frame, however short it is.
    assert_shows(&desk.frame((80, 18)), &["Change bar.rs and menu.rs!"]);
    desk.chord(KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_shows(
        &desk.frame(WIDE),
        &[
            "Commit message  (yours)  [e] edit",
            "Pull request  (Repository conventions)  [p] edit",
        ],
    );
    // Its reader's words are kept, which they are told.
    desk.press(KeyCode::Char('r'));
    assert_shows(
        &desk.frame(WIDE),
        &[
            "Change bar.rs and menu.rs!",
            "Kept the message you wrote — clear it to have it regenerated",
        ],
    );
    let draft = desk.expect("another draft", is_draft);
    desk.settle(&draft, Err(WorkFailure::said("not just now")));
    desk.look();
    desk.press(KeyCode::Enter);
    let ask = desk.expect("the action", is_begin);
    let WorkRequest::BeginAction(request) = &ask.request else {
        unreachable!();
    };
    assert_eq!(request.action, GitStackedAction::CommitPushPr);
    assert_eq!(request.file_paths, Some(vec!["bar.rs".to_owned()]));
    assert_eq!(
        request.commit_message.as_deref(),
        Some("Change bar.rs and menu.rs!")
    );
    assert_eq!(request.pr_title.as_deref(), Some("Steady the menu"));
}

#[test]
fn a_base_is_taken_from_the_branches_known_to_be_there() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    desk.press(KeyCode::Char('B'));
    assert_shows(
        &desk.frame(WIDE),
        &["Merge into:", "Tab takes the first:  main  release/0.9"],
    );
    desk.write("rel");
    assert_shows(&desk.frame(WIDE), &["Tab takes the first:  release/0.9"]);
    desk.press(KeyCode::Tab);
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &["Merge into: release/0.9", "pull request into release/0.9"],
    );
    assert_hides(&frame, &["Tab takes the first"]);
    // What is taken is written on from its end.
    desk.write("1");
    assert_shows(&desk.frame(WIDE), &["Merge into: release/0.91"]);
}

#[test]
fn a_worktree_a_session_works_in_refuses_a_commit_by_name() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    let mut other = listed_session(
        shaman::protocol::SessionId::new(),
        "Redraw the bar",
        desk.holder.path(),
        NOW,
        NOW,
    );
    if let SessionListItem::Readable(summary) = &mut other {
        summary.session.checkout = Some(desk.checkout.clone());
        summary.session.working_since = Some(SessionTimestamp(NOW));
        summary.session.status = shaman::protocol::SessionStatus::Active;
    }
    desk.list(SidebarRowDensity::Detailed, vec![other]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    let refusal = "“Redraw the bar” is working in this worktree";
    let size = (170, 44);
    assert_shows(&desk.frame(size), &[refusal]);
    desk.press(KeyCode::Enter);
    assert!(desk.take(is_begin).is_none());
    desk.press(KeyCode::Char('2'));
    assert_hides(&desk.frame(size), &[refusal]);
    desk.look();
    desk.press(KeyCode::Enter);
    desk.expect("a push", is_begin);
}

#[test]
fn an_action_is_watched_stopped_part_way_and_tried_again_from_there() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.write("/commit-push");
    desk.press(KeyCode::Enter);
    desk.changes(&["menu.rs"]);
    let (_, follow) = begin(&mut desk);
    for (seq, kind) in [
        (
            1,
            GitActionEventKind::ActionStarted {
                action: GitStackedAction::CommitPush,
                phases: vec![GitActionPhase::Commit, GitActionPhase::Push],
            },
        ),
        (
            2,
            GitActionEventKind::PhaseStarted {
                phase: GitActionPhase::Commit,
            },
        ),
        (
            3,
            GitActionEventKind::HookStarted {
                hook: "pre-commit".to_owned(),
            },
        ),
    ] {
        desk.answer(&follow, event(seq, kind));
    }
    for line in 1..=60 {
        desk.answer(
            &follow,
            event(
                3 + line,
                GitActionEventKind::HookOutput {
                    stream: GitHookStream::Stdout,
                    text: format!("\u{1b}[31mlinting {line:02}\u{1b}[0m"),
                },
            ),
        );
    }
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &["⠋ Commit → ○ Push", "linting 60 ", "[Esc] Cancel"],
    );
    assert_hides(&frame, &["linting 01", "\u{1b}", "[0m", "[31m"]);
    assert_shows(&desk.header(140), &["Commit…]"]);
    // Read back through, it stays where its reader is as more is written.
    desk.press(KeyCode::Home);
    assert_shows(&desk.frame(WIDE), &["linting 01"]);
    desk.answer(
        &follow,
        event(
            64,
            GitActionEventKind::HookOutput {
                stream: GitHookStream::Stdout,
                text: "linting 61".to_owned(),
            },
        ),
    );
    assert_shows(&desk.frame(WIDE), &["linting 01"]);
    desk.press(KeyCode::End);
    assert_shows(&desk.frame(WIDE), &["linting 61"]);

    // Hidden, it goes on, and the header says so.
    desk.leader('c');
    assert_hides(&desk.frame(WIDE), &["[Esc] Cancel"]);
    assert_shows(&desk.header(140), &["Commit…]"]);
    desk.leader('c');
    desk.answer(
        &follow,
        event(
            65,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    commit: Some(GitCommitOutcome {
                        sha: "c0ffee1234".to_owned(),
                        subject: "fix: steady the menu".to_owned(),
                        copy: None,
                        index_problem: Some(
                            "the commit was made, but what is staged could not be brought up to \
                             it: run `git reset` before you commit again"
                                .to_owned(),
                        ),
                    }),
                    failed_phase: Some(GitActionPhase::Push),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::HookFailed,
                        "the pre-push hook refused",
                    )),
                    ..outcome()
                }),
            },
        ),
    );
    assert_shows(
        &desk.frame(WIDE),
        &[
            "✓ Commit → ✗ Push",
            "Committed c0ffee1 fix: steady the menu",
            "could not be brought up to it: run `git reset` before",
            "you commit again",
            "The pre-push hook refused",
            "[r] Retry from Push",
            "What's done already stays done",
        ],
    );
    // Until how it left the Worktree is read, nothing is tried again.
    desk.press(KeyCode::Char('r'));
    assert_shows(&desk.frame(WIDE), &["Still reading what's changed here"]);
    // What was asked as the actions were opened again may not have seen it.
    desk.changes(&[]);
    let pushes = "Pushes steady-menu to origin (acme/widgets)";
    assert_hides(&desk.frame(WIDE), &[pushes]);
    desk.changes(&[]);
    assert_shows(&desk.frame(WIDE), &[pushes]);
    desk.look();
    desk.press(KeyCode::Char('r'));
    let again = desk.expect("the rest of it", is_begin);
    assert!(matches!(&again.request, WorkRequest::BeginAction(request)
        if request.action == GitStackedAction::Push && request.commit_message.is_none()));
}

#[test]
fn a_key_pressed_twice_to_open_the_actions_begins_none() {
    for command in ["/commit", "/push", "/pr", "/commit-push", "/commit-push-pr"] {
        let mut desk = Desk::open();
        desk.changes(&["menu.rs"]);
        desk.write(command);
        desk.press(KeyCode::Enter);
        desk.press(KeyCode::Enter);
        assert_shows(&desk.frame(WIDE), &["Still reading what's changed here"]);
        desk.changes(&["menu.rs"]);
        // Read and drawn, and the second press comes right after.
        desk.frame(WIDE);
        desk.press(KeyCode::Enter);
        assert!(desk.take(is_begin).is_none(), "{command}");
        assert_shows(&desk.frame(WIDE), &["That was too quick to have been read"]);
        desk.look();
        desk.press(KeyCode::Enter);
        desk.expect(command, is_begin);
    }
}

#[test]
fn an_action_drawn_in_part_or_changed_since_it_was_drawn_is_not_begun_by_a_press() {
    let size = (140, 40);
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    // A frame too short to say what it does has not said it.
    let small = (60, 12);
    for _ in 0..3 {
        assert_shows(
            &desk.frame(small),
            &["Make the terminal taller to confirm", "Esc close"],
        );
        desk.elapsed.fetch_add(CONFIRMS_AFTER_MS, Ordering::SeqCst);
        desk.press(KeyCode::Enter);
        assert!(desk.take(is_begin).is_none());
    }
    assert_shows(&desk.frame(WIDE), &["Look over what this does first"]);
    desk.look();
    // An Agent changes another file before a press on the very words.
    let transition = desk
        .app
        .handle_event(ApplicationEvent::Managed(
            ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
                checkout_id: desk.checkout.id.clone(),
                checkout_state: Some(desk.summary()),
            }),
        ))
        .unwrap();
    // Nothing but the Sidebar catching up with it.
    assert!(matches!(transition, ApplicationTransition::ListSessions(_)));
    desk.gather();
    desk.changes(&["bar.rs", "menu.rs"]);
    desk.look();
    desk.click(size, "Enter commit, push & PR");
    assert!(desk.take(is_begin).is_none());
    assert_shows(
        &desk.frame(size),
        &["What's here has changed since it was shown"],
    );
    desk.look();
    desk.click(size, "Enter commit, push & PR");
    desk.expect("the action", is_begin);
}

/// The smallest terminal most have: what a press is answered with there never
/// takes the room that what it confirms is shown in.
const USUAL: (u16, u16) = (80, 24);

#[test]
fn every_action_may_be_confirmed_and_tried_again_in_a_terminal_of_the_usual_size() {
    for (digit, command) in ('1'..='5').zip([
        "Commit",
        "Push",
        "Create PR",
        "Commit & push",
        "Commit, push & PR",
    ]) {
        let mut desk = Desk::open();
        desk.changes(&["menu.rs"]);
        desk.leader('c');
        desk.changes(&["bar.rs", "menu.rs"]);
        desk.press(KeyCode::Char(digit));
        for stopped in [false, true] {
            let key = if stopped {
                KeyCode::Char('r')
            } else {
                KeyCode::Enter
            };
            // Pressed too soon, it says so, and the next confirms all the
            // same.
            let frame = desk.frame(USUAL);
            assert_hides(&frame, &["Make the terminal taller"]);
            desk.press(key);
            assert!(desk.take(is_begin).is_none(), "{command}");
            let frame = desk.frame(USUAL);
            assert_shows(&frame, &["That was too quick to have been read"]);
            assert_hides(&frame, &["Make the terminal taller"]);
            desk.elapsed.fetch_add(CONFIRMS_AFTER_MS, Ordering::SeqCst);
            desk.press(key);
            let begun = desk.expect(command, is_begin);
            desk.answer(&begun, WorkResponse::ActionBegun(GitActionId::default()));
            let follow = desk.expect("its events", |request| {
                matches!(request, WorkRequest::FollowAction { .. })
            });
            let committed = (digit != '2' && digit != '3').then(|| GitCommitOutcome {
                sha: "c0ffee1234".to_owned(),
                subject: "fix: steady the menu ".repeat(6),
                copy: Some(CopyProvenance {
                    generated_by_errand: false,
                    fallback_reason: Some("the provider took too long ".repeat(6)),
                }),
                index_problem: Some("run `git reset` before you commit again ".repeat(6)),
            });
            let phase = match digit {
                '1' => GitActionPhase::Commit,
                '2' | '4' => GitActionPhase::Push,
                _ => GitActionPhase::Pr,
            };
            desk.answer(
                &follow,
                event(
                    1,
                    GitActionEventKind::ActionFailed {
                        outcome: Box::new(GitActionOutcome {
                            commit: committed.filter(|_| digit != '1'),
                            failed_phase: Some(phase),
                            error: Some(GitActionError::new(
                                GitActionErrorKind::HookFailed,
                                "it was refused, and at some length ".repeat(20),
                            )),
                            ..outcome()
                        }),
                    },
                ),
            );
            desk.changes(&["bar.rs", "menu.rs"]);
        }
    }
}

#[test]
fn however_tall_a_terminal_is_a_press_confirms_or_is_told_why_it_cannot() {
    for width in [60, 80, 140] {
        let mut confirmed = 0;
        for height in 8..=44 {
            let size = (width, height);
            let mut desk = Desk::open();
            desk.changes(&["menu.rs"]);
            desk.leader('c');
            desk.changes(&["bar.rs", "menu.rs"]);
            for _ in 0..2 {
                desk.frame(size);
                desk.press(KeyCode::Enter);
            }
            assert!(desk.take(is_begin).is_none());
            let room = !desk.frame(size).contains("Make the terminal taller");
            desk.elapsed.fetch_add(CONFIRMS_AFTER_MS, Ordering::SeqCst);
            desk.press(KeyCode::Enter);
            assert_eq!(desk.take(is_begin).is_some(), room, "at {size:?}");
            confirmed += u32::from(room);
        }
        assert!(confirmed > 10, "at {width}");
    }
}

#[test]
fn a_step_cut_short_says_so_and_is_read_whole_by_scrolling_with_every_file() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    let files = (1..=40)
        .map(|file| format!("file-{file:02}.rs"))
        .collect::<Vec<_>>();
    desk.changes(&files.iter().map(String::as_str).collect::<Vec<_>>());
    desk.press(KeyCode::Char('1'));
    desk.press(KeyCode::Char('e'));
    let subject = (1..=14)
        .map(|word| format!("subject-{word:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    desk.write(&subject);
    desk.chord(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let frame = desk.frame(USUAL);
    assert_shows(&frame, &["Commits 40 files to steady-menu: “subject-01"]);
    assert!(
        frame
            .lines()
            .any(|row| row.contains("Commits 40 files") && row.contains('…')),
        "{frame}"
    );
    let mut read = String::new();
    for _ in 0..70 {
        read.push_str(&desk.frame(USUAL));
        desk.press(KeyCode::Char('j'));
    }
    for word in subject.split(' ').chain(files.iter().map(String::as_str)) {
        assert!(read.contains(word), "{word} is never drawn");
    }
    desk.press(KeyCode::Home);
    assert_hides(&desk.frame(USUAL), &["file-40.rs"]);
}

#[test]
fn however_long_an_error_is_the_way_on_stays_and_the_whole_of_it_is_scrolled_to() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    desk.press(KeyCode::Char('2'));
    let (_, follow) = begin(&mut desk);
    let message = (1..=120)
        .map(|word| format!("reason-{word:03}"))
        .collect::<Vec<_>>()
        .join(" ")
        + "\nand the last line of it";
    desk.answer(
        &follow,
        event(
            1,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    failed_phase: Some(GitActionPhase::Push),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::HookFailed,
                        message.clone(),
                    )),
                    ..outcome()
                }),
            },
        ),
    );
    desk.changes(&["menu.rs"]);
    for size in [WIDE, (80, 24)] {
        let frame = desk.frame(size);
        assert_shows(
            &frame,
            &[
                "Reason-001",
                "[r] Retry from Push",
                "[n] Set out another",
                "j/k scroll",
                "and the last line of it",
            ],
        );
        // Every word of it may be scrolled to.
        let mut read = String::new();
        desk.press(KeyCode::Home);
        for _ in 0..40 {
            read.push_str(&desk.frame(size));
            desk.press(KeyCode::Down);
        }
        for word in message.split_whitespace() {
            assert!(read.contains(word), "{word} is never drawn at {size:?}");
        }
        desk.press(KeyCode::End);
    }
}

#[test]
fn escape_cancels_an_action_before_it_leaves_it() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    desk.press(KeyCode::Char('2'));
    begin(&mut desk);
    desk.press(KeyCode::Esc);
    desk.expect("its cancelling", |request| {
        matches!(request, WorkRequest::CancelAction { .. })
    });
    assert_shows(&desk.frame(WIDE), &["Stopping…"]);
    desk.chord(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!desk.app.work().is_open());
}

#[test]
fn the_wheel_scrolls_what_hooks_wrote() {
    let mut desk = Desk::open();
    desk.changes(&["menu.rs"]);
    desk.leader('c');
    desk.changes(&["menu.rs"]);
    desk.press(KeyCode::Char('2'));
    let (_, follow) = begin(&mut desk);
    for line in 1..=60 {
        desk.answer(
            &follow,
            event(
                line,
                GitActionEventKind::HookOutput {
                    stream: GitHookStream::Stderr,
                    text: format!("pushing {line:02}"),
                },
            ),
        );
    }
    assert_shows(&desk.frame(WIDE), &["pushing 60"]);
    desk.app
        .handle_terminal_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 70,
            row: 20,
            modifiers: KeyModifiers::NONE,
        }))
        .unwrap();
    assert_hides(&desk.frame(WIDE), &["pushing 58"]);
    assert_shows(&desk.frame(WIDE), &["pushing 57"]);
}

// ---- Checking out onto a Landing ----

fn repository(desk: &Desk) -> Repository {
    Repository {
        id: desk.checkout.repository.clone(),
        system: "git".to_owned(),
        metadata_directory: desk.holder.path().join(".git"),
        location: RepositoryLocation::Main {
            root: desk.holder.path().to_owned(),
        },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: None,
    }
}

fn resolved(number: u64, title: &str, fork: Option<bool>) -> ResolvedPullRequest {
    ResolvedPullRequest {
        pull_request: named(number),
        url: named(number).page(),
        snapshot: snapshot_of(title),
        head_sha: "b".repeat(40),
        head_repository: Some(
            if fork.is_some() {
                "maya/widgets"
            } else {
                "acme/widgets"
            }
            .to_owned(),
        ),
        is_cross_repository: fork.is_some(),
        maintainer_can_modify: fork.unwrap_or_default(),
        base_remote: Some("origin".to_owned()),
        body: String::new(),
    }
}

/// Stands the Landing of `desk` in its Worktree, as its Server resolves it.
fn land(desk: &mut Desk) {
    desk.app
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424).with_new_session_agent_selection(Some(
                AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt"),
                    options: Vec::new(),
                },
            )),
        )))
        .unwrap();
    invoke(&mut desk.app, SemanticCommandId::SessionNew);
    let transition = invoke(&mut desk.app, SemanticCommandId::WorktreeList);
    let directory = desk.holder.path().to_owned();
    resolve(desk, &transition, &directory);
}

fn resolve(desk: &mut Desk, transition: &ApplicationTransition, directory: &std::path::Path) {
    let (origin, surface, request_id, _) =
        workspace_resolution(transition).expect("a resolution is asked for");
    let mut workspace = Workspace::directory(desk.holder.path().to_owned());
    workspace.repository = Some(Box::new(repository(desk)));
    workspace.source_control = SourceControlAvailability::Available;
    let resolved = ResolvedWorkspace {
        workspace,
        execution_directory: Some(ExecutionDirectory {
            path: directory.to_owned(),
        }),
        checkout: Some(desk.checkout.clone()),
        checkouts: vec![desk.summary()],
        ..ResolvedWorkspace::directory(directory.to_owned())
    };
    desk.app
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin,
            surface,
            request_id,
            result: Ok(resolved),
        })
        .unwrap();
    desk.gather();
}

/// Finds and checks out what `desk`'s sheet is to, as `found`, answering what
/// the Client does of it.
fn check_out(desk: &mut Desk, found: &ResolvedPullRequest) -> ApplicationTransition {
    let ask = desk.expect("the pull request", |request| {
        matches!(request, WorkRequest::ResolvePullRequest(_))
    });
    desk.answer(&ask, WorkResponse::PullRequest(Box::new(found.clone())));
    desk.press(KeyCode::Enter);
    let ask = desk.expect("its checkout", |request| {
        matches!(request, WorkRequest::CheckOut(_))
    });
    assert_shows(&desk.frame(WIDE), &["Checking it out…"]);
    let mut link = link(found.pull_request.number, &found.snapshot.title);
    link.source = PullRequestLinkSource::Checkout;
    let directory = desk.holder.path().join(".worktrees").join("pr");
    desk.answer(
        &ask,
        WorkResponse::CheckedOut(Box::new(PullRequestCheckout {
            pull_request: found.clone(),
            execution_directory: ExecutionDirectory { path: directory },
            branch: BRANCH.to_owned(),
            is_on_pr_head: true,
            reused_worktree: false,
            pushable: !found.is_cross_repository || found.maintainer_can_modify,
            link,
            suggested_prompt: String::new(),
        })),
    )
}

#[test]
fn a_pull_request_is_checked_out_from_the_worktree_selector_and_begun_on() {
    let mut desk = Desk::open();
    land(&mut desk);
    let frame = desk.frame(WIDE);
    assert_shows(&frame, &["New worktree", "Checkout pull request…"]);
    let row = |text: &str| {
        frame
            .lines()
            .position(|line| line.contains(text))
            .expect("a row")
    };
    assert_eq!(
        row("Checkout pull request…"),
        row("New worktree") + 1,
        "{frame}"
    );
    desk.press(KeyCode::Down);
    desk.press(KeyCode::Enter);
    assert_shows(
        &desk.frame(WIDE),
        &["Checkout pull request", "Pull request: #159"],
    );
    desk.write("164");
    desk.press(KeyCode::Enter);
    let transition = check_out(&mut desk, &resolved(164, "Steady the menu", Some(false)));
    let directory = desk.holder.path().join(".worktrees").join("pr");
    let (_, surface, _, request) =
        workspace_resolution(&transition).expect("where it is is resolved");
    assert_eq!(surface, WorkspaceResolutionSurface::WorkspacePicker);
    assert_eq!(request.path, directory);
    resolve(&mut desk, &transition, &directory);
    assert!(
        !desk
            .app
            .take_asked_again()
            .iter()
            .any(|ask| matches!(ask, ApplicationTransition::RememberLandingChoice(_))),
        "where it is checked out is not where the reader chose to begin"
    );
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "● #164 · checkout  Steady the menu [×]",
            "Read-only: pushes don't reach this pull request",
        ],
    );
    assert_hides(
        &frame,
        &["preamble", "first turn", "New worktree on submit"],
    );
    let ApplicationTransition::CreateSession(request) = desk.press(KeyCode::Enter) else {
        panic!("a session is begun where it is checked out");
    };
    assert_eq!(request.prompt.text, "Work on PR #164: Steady the menu");
    assert_eq!(request.execution_directory.path, directory);
    assert_eq!(request.linked_pull_requests.len(), 1);
    assert_eq!(
        request.linked_pull_requests[0].source,
        PullRequestLinkSource::Checkout
    );
}

#[test]
fn a_fork_says_whether_it_may_be_pushed_to_before_it_is_checked_out() {
    for (modify, says) in [
        (
            true,
            "From maya/widgets · maintainers may push to its branch",
        ),
        (
            false,
            "From maya/widgets · read-only: you can't push to its branch",
        ),
    ] {
        let mut desk = Desk::open();
        desk.changes(&["menu.rs"]);
        desk.write("/checkout-pr 164");
        desk.press(KeyCode::Esc);
        desk.press(KeyCode::Enter);
        let ask = desk.expect("the pull request", |request| {
            matches!(request, WorkRequest::ResolvePullRequest(request)
                if request.reference == "164")
        });
        desk.answer(
            &ask,
            WorkResponse::PullRequest(Box::new(resolved(164, "Steady the menu", Some(modify)))),
        );
        let frame = desk.frame(WIDE);
        assert_shows(
            &frame,
            &[
                "● #164 Steady the menu",
                "steady-menu → main · by octocat · ⠸ checks running",
                says,
                "(●) New managed worktree",
                "( ) This worktree, switching its branch",
                "it has uncommitted changes, which keep it from switching",
            ],
        );
        desk.press(KeyCode::Tab);
        assert_shows(
            &desk.frame(WIDE),
            &["(●) This worktree, switching its branch"],
        );
    }
}

#[test]
fn the_pull_request_is_taken_off_the_landing_by_ctrl_d_backspace_or_a_press() {
    for way in ["ctrl+d", "backspace", "press"] {
        let mut desk = Desk::open();
        invoke(&mut desk.app, SemanticCommandId::PullRequestCheckout);
        desk.write("142");
        desk.press(KeyCode::Enter);
        let transition = check_out(&mut desk, &resolved(142, "Steady the menu", None));
        let directory = desk.holder.path().join(".worktrees").join("pr");
        resolve(&mut desk, &transition, &directory);
        let pill = "● #142 · checkout  Steady the menu";
        assert_shows(&desk.frame(WIDE), &[pill]);
        match way {
            "ctrl+d" => {
                desk.chord(KeyCode::Char('d'), KeyModifiers::CONTROL);
            }
            "backspace" => {
                desk.press(KeyCode::Backspace);
            }
            _ => {
                desk.click(WIDE, "[×]");
            }
        }
        assert_hides(&desk.frame(WIDE), &[pill]);
        assert_ne!(desk.frame(WIDE), "", "{way}");
    }
}

#[test]
fn a_landing_asks_no_word_of_a_pull_request_its_reader_was_not_shown() {
    let mut desk = Desk::open();
    invoke(&mut desk.app, SemanticCommandId::PullRequestCheckout);
    desk.write("142");
    desk.press(KeyCode::Enter);
    let transition = check_out(&mut desk, &resolved(142, &"Steady ".repeat(40), None));
    let directory = desk.holder.path().join(".worktrees").join("pr");
    resolve(&mut desk, &transition, &directory);
    desk.frame((40, 5));
    assert_eq!(desk.press(KeyCode::Enter), ApplicationTransition::Continue);
    assert_shows(&desk.frame(WIDE), &["isn't shown in full"]);
    let frame = desk.frame(WIDE);
    let ApplicationTransition::CreateSession(request) = desk.press(KeyCode::Enter) else {
        panic!("shown whole, it is asked");
    };
    assert!(request.prompt.text.ends_with('…'));
    assert!(frame.contains('…'));
}

#[test]
fn the_sheets_are_drawn_whatever_room_there_is() {
    let mut desk = Desk::linking(vec![link(142, "Steady the menu")], vec![issue_link()]);
    desk.changes(&["menu.rs"]);
    for open in [
        SemanticCommandId::LinksToggle,
        SemanticCommandId::GitActionsToggle,
        SemanticCommandId::PullRequestCheckout,
    ] {
        invoke(&mut desk.app, open);
        assert!(desk.app.work().is_open());
        for width in [28, 40, 60, 100] {
            for height in [5, 8, 12, 30] {
                desk.frame((width, height));
            }
        }
        desk.press(KeyCode::Esc);
        assert!(!desk.app.work().is_open(), "{open:?}");
    }
}

#[test]
fn a_server_naming_a_branch_to_fool_a_terminal_names_no_more_than_words() {
    let mut desk = Desk::open();
    let mut status = tree(desk.checkout.repository.clone(), &["menu.rs"]);
    status.branch = Some("steady\u{1b}]0;owned\u{7}\u{202e}".to_owned());
    desk.stands(status.clone());
    desk.leader('c');
    desk.stands(status);
    let frame = desk.frame(WIDE);
    assert_shows(&frame, &["Git actions · steady]0;owned"]);
    assert_hides(&frame, &["\u{1b}", "\u{7}", "\u{202e}"]);
}

#[test]
fn a_run_can_be_watched_and_stopped_without_a_pull_request() {
    use shaman::protocol::{ServerWatchSummary, SessionWatches};
    let mut desk = Desk::open();
    let url = "https://github.com/acme/widget/actions/runs/45";
    desk.write(&format!("/watch {url}"));
    desk.press(KeyCode::Esc);
    desk.press(KeyCode::Enter);
    let start = desk.expect(
        "the run",
        |request| matches!(request, WorkRequest::WatchWorkflowRun{request,..} if request.url==url),
    );
    let result = WorkResponse::SessionWatches(SessionWatches {
        watches: vec![ServerWatchSummary {
            id: "run".to_owned(),
            kind: WatchKind::WorkflowRun,
            description: "Release · main".to_owned(),
            status: "Waiting for approval".to_owned(),
            started_at: SessionTimestamp(NOW),
            url: Some(url.to_owned()),
        }],
        detail: None,
    });
    desk.answer(&start, result.clone());
    desk.write("/watches");
    desk.press(KeyCode::Enter);
    let list = desk.expect("the watch list", |request| {
        matches!(request, WorkRequest::SessionWatches { .. })
    });
    desk.answer(&list, result);
    assert_shows(
        &desk.frame(WIDE),
        &["Release · main", "Waiting for approval", "Stop watching"],
    );
    desk.press(KeyCode::Char('x'));
    let stop = desk.expect(
        "stop",
        |request| matches!(request,WorkRequest::StopServerWatch{ request,..} if request.id=="run"),
    );
    desk.answer(
        &stop,
        WorkResponse::SessionWatches(SessionWatches::default()),
    );
    assert_shows(&desk.frame(WIDE), &["No pull requests or workflow runs"]);
}
