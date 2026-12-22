//! The Issues browser, fed from fixtures as the runtime would answer it:
//! coming to it and leaving it, its three columns and what a narrow frame
//! makes of them, the reader's links and banners, what is read-only, filing
//! an issue, and the Landing a Session begun from one opens on.

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        AgentSelection, IssueCandidates, IssueCapabilities, IssueComment, IssueDetail,
        IssueErrorKind, IssueEvent, IssueEventKind, IssueExternalTemplate, IssueFilter, IssueLabel,
        IssueLinkSource, IssueLinkedPullRequest, IssueLinkedSession, IssueLinkedSessions,
        IssueLinkedSessionsEntry, IssueListError, IssueListing, IssueReactionGroup,
        IssueReactionKind, IssueSavedView, IssueSavedViews, IssueScopeEntry, IssueScopeRef,
        IssueScopes, IssueState, IssueStateCategory, IssueStateOption, IssueSummary, IssueTemplate,
        IssueTemplates, IssueTrackerKind, IssueUrlPattern, IssueUser, IssueViewerPermissions,
        ModelId, Origin, ProviderId, PullRequestState, PullRequestStatuses, Remote, RemoteStatus,
        Repository, RepositoryId, RepositoryLocation, ResolvedIssueUrl, ResolvedWorkspace,
        SessionId, SessionIssueLink, SessionIssueLinks, SessionSummary, SessionTimestamp,
        SourceControlAvailability, SourceControlCapabilities, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, IssuesAnswer, IssuesAsk,
        SemanticCommandId, WorkspaceResolutionSurface,
    },
};
use shaman_client_model::{
    issues::{IssueFailure, IssuesFocus, IssuesRequest, IssuesResponse, IssuesSheet},
    pull_request_statuses::PullRequestStatusesAnswer,
};

use crate::tui_rendering::support::{
    WorkspaceDir, buffer_rows, connected_application, fixture_instance_id, invoke, key,
    left_click_at, ready_health, rendered_application_buffer, rendered_application_rows,
    text_position, workspace_dir, workspace_resolution,
};

const NOW: u64 = 1_800_000_000_000;
/// Room for the inbox, the reader and the inspector.
const WIDE: (u16, u16) = (140, 44);
/// The narrowest frame with the inspector, and the widest without.
const THREE: (u16, u16) = (118, 40);
const TWO: (u16, u16) = (117, 40);
/// The narrowest frame with the inbox beside the reader, and the widest
/// without.
const NARROWEST_TWO: (u16, u16) = (88, 40);
const ONE: (u16, u16) = (87, 40);

fn scope(scope: &str) -> IssueScopeRef {
    IssueScopeRef {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        site: String::new(),
        scope: scope.to_owned(),
        connection_id: None,
    }
}

fn user(login: &str) -> IssueUser {
    IssueUser {
        id: format!("id-{login}"),
        login: login.to_owned(),
        name: None,
        avatar_url: None,
    }
}

/// Issue `key` of `repository`, changed `minutes` ago.
fn summary(repository: &str, key: &str, title: &str, minutes: u64) -> IssueSummary {
    IssueSummary {
        relationships: None,
        issue: scope(repository).issue(key),
        display_key: format!("#{key}"),
        title: title.to_owned(),
        state: IssueState {
            category: IssueStateCategory::Open,
            name: "Open".to_owned(),
            close_reason: None,
        },
        url: format!("https://github.com/{repository}/issues/{key}"),
        author: Some(user("ada")),
        labels: vec![IssueLabel {
            name: "bug".to_owned(),
            color: None,
            description: None,
        }],
        assignees: vec![user("grace")],
        comment_count: 1,
        created_at: SessionTimestamp(NOW - 86_400_000),
        updated_at: SessionTimestamp(NOW - minutes * 60_000),
        writable: true,
    }
}

fn detail(summary: IssueSummary) -> IssueDetail {
    let state = |name: &str, category, current| IssueStateOption {
        name: name.to_owned(),
        category,
        close_reason: None,
        current,
    };
    let may = summary.writable;
    IssueDetail {
        body: "The menu **wobbles**.\n\n\
               ![Menu screenshot](https://github.com/user-attachments/assets/menu.png)"
            .to_owned(),
        states: vec![
            state("Todo", IssueStateCategory::Open, false),
            state("Open", IssueStateCategory::Open, true),
            state("Done", IssueStateCategory::Closed, false),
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
            can_edit: may,
            can_comment: may,
            can_set_state: may,
            can_label: may,
            can_assign: may,
            can_react: may,
            can_edit_relationships: may,
        },
        comment_audiences: Vec::new(),
        linked_pull_requests: vec![IssueLinkedPullRequest {
            url: "https://github.com/acme/widgets/pull/40".to_owned(),
            display_key: "#40".to_owned(),
            title: "Steady the menu".to_owned(),
            state: PullRequestState::Open,
            closes_issue: true,
        }],
        reactions: vec![IssueReactionGroup {
            kind: IssueReactionKind::Rocket,
            count: 3,
            viewer_reacted: true,
        }],
        comments: vec![IssueComment {
            id: "c9".to_owned(),
            author: Some(user("lin")),
            body: "Seen it too <img src=\"https://github.com/user-attachments/assets/proof.gif\">"
                .to_owned(),
            created_at: SessionTimestamp(NOW - 120_000),
            updated_at: None,
            url: None,
            internal: false,
            reactions: Vec::new(),
        }],
        comments_cursor: Some("older".to_owned()),
        closed_at: None,
        relationship_errors: Vec::new(),
        timeline: vec![IssueEvent {
            kind: IssueEventKind::Labeled,
            actor: Some(user("ada")),
            at: SessionTimestamp(NOW - 600_000),
            label: Some("bug".to_owned()),
            assignee: None,
            previous_title: None,
            title: None,
            state: None,
            source_url: None,
            source_title: None,
        }],
        summary,
    }
}

/// A Git Repository's Workspace named `name` beneath `holder`.
fn workspace(holder: &WorkspaceDir, name: &str) -> Workspace {
    let root = holder.path().join(name);
    let mut workspace = Workspace::directory(root.clone());
    workspace.repository = Some(Box::new(Repository {
        id: RepositoryId(name.to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.join(".git"),
        location: RepositoryLocation::Main { root },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: None,
    }));
    workspace
}

/// An Application in its Issues browser, and the Servers it asks.
struct Desk {
    app: Application,
    holder: WorkspaceDir,
    asked: Vec<IssuesAsk>,
}

impl Desk {
    /// A Client that has come to the browser, nothing yet answered.
    fn arrive() -> Self {
        let holder = workspace_dir();
        let mut app =
            connected_application(holder.path()).with_session_clock(|| SessionTimestamp(NOW));
        assert_eq!(
            invoke(&mut app, SemanticCommandId::IssuesToggle),
            ApplicationTransition::Continue
        );
        let mut desk = Self {
            app,
            holder,
            asked: Vec::new(),
        };
        desk.gather();
        desk
    }

    /// One that has read an issue of `acme/widgets`, held by its Workspace.
    fn on_an_issue() -> Self {
        Self::reading(detail(summary("acme/widgets", "12", "The menu wobbles", 5)))
    }

    fn reading(whole: IssueDetail) -> Self {
        let mut desk = Self::arrive();
        desk.holds(&[("widgets", "acme/widgets", true)]);
        desk.lists(vec![
            whole.summary.clone(),
            summary("acme/widgets", "11", "Gears grind", 90),
        ]);
        desk.reads(whole);
        desk
    }

    fn gather(&mut self) {
        self.asked.extend(self.app.take_issues_asks());
    }

    fn take(&mut self, is: impl Fn(&IssuesRequest) -> bool) -> Option<IssuesAsk> {
        self.gather();
        let at = self.asked.iter().position(|ask| is(&ask.request))?;
        Some(self.asked.remove(at))
    }

    fn expect(&mut self, what: &str, is: impl Fn(&IssuesRequest) -> bool) -> IssuesAsk {
        self.take(is)
            .unwrap_or_else(|| panic!("{what} is asked for, of {:?}", self.asked))
    }

    fn settle(&mut self, ask: &IssuesAsk, result: Result<IssuesResponse, IssueFailure>) {
        self.app
            .handle_event(ApplicationEvent::Issues(IssuesAnswer {
                id: ask.id,
                result,
            }))
            .expect("the answer lands");
        self.gather();
    }

    fn answer(&mut self, ask: &IssuesAsk, response: IssuesResponse) {
        self.settle(ask, Ok(response));
    }

    /// Answers the Workspaces, each by its name, its repository, and whether
    /// that takes issues.
    fn holds(&mut self, workspaces: &[(&str, &str, bool)]) {
        let held = workspaces
            .iter()
            .map(|(name, ..)| workspace(&self.holder, name))
            .collect::<Vec<_>>();
        let scopes = workspaces
            .iter()
            .zip(&held)
            .map(|((_, repository, enabled), workspace)| IssueScopeEntry {
                scope: scope(repository),
                workspace_id: workspace.id.clone(),
                primary: true,
                remote: None,
                issues_enabled: Some(*enabled),
                writable: true,
            })
            .collect();
        let ask = self.expect("the workspaces", |request| {
            *request == IssuesRequest::Workspaces
        });
        self.answer(&ask, IssuesResponse::Workspaces(held));
        let ask = self.expect("the scopes", |request| *request == IssuesRequest::Scopes);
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

    fn lists(&mut self, entries: Vec<IssueSummary>) {
        self.lists_with(entries, Vec::new());
    }

    fn lists_with(&mut self, entries: Vec<IssueSummary>, errors: Vec<IssueListError>) {
        let ask = self.expect("a listing", |request| {
            matches!(request, IssuesRequest::List(_))
        });
        self.answer(
            &ask,
            IssuesResponse::List(IssueListing {
                entries,
                errors,
                ..IssueListing::default()
            }),
        );
    }

    fn reads(&mut self, whole: IssueDetail) {
        let key = whole.summary.issue.key.clone();
        let ask = self.expect(
            "the issue",
            |request| matches!(request, IssuesRequest::Detail(request) if request.issue.key == key),
        );
        self.answer(&ask, IssuesResponse::Detail(Box::new(whole)));
    }

    /// Presses `code` with nothing held.
    fn press(&mut self, code: KeyCode) -> ApplicationTransition {
        let transition = key(&mut self.app, code);
        self.gather();
        transition
    }

    fn hold(&mut self, character: char) -> ApplicationTransition {
        let transition = self
            .app
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char(character),
                KeyModifiers::CONTROL,
            )))
            .expect("deliver a key press");
        self.gather();
        transition
    }

    /// Ctrl+X, then `character`.
    fn lead(&mut self, character: char) -> ApplicationTransition {
        self.hold('x');
        self.press(KeyCode::Char(character))
    }

    fn write(&mut self, text: &str) {
        for character in text.chars() {
            self.press(KeyCode::Char(character));
        }
    }

    fn rows(&self, (width, height): (u16, u16)) -> Vec<String> {
        buffer_rows(&rendered_application_buffer(&self.app, width, height))
    }

    fn frame(&self, size: (u16, u16)) -> String {
        self.rows(size).join("\n")
    }

    fn click(&mut self, size: (u16, u16), text: &str) -> ApplicationTransition {
        let buffer = rendered_application_buffer(&self.app, size.0, size.1);
        let transition = left_click_at(&mut self.app, text_position(&buffer, text));
        self.gather();
        transition
    }

    fn focus(&self) -> IssuesFocus {
        self.app.issues().focus()
    }
}

fn assert_shows(frame: &str, expected: &[&str]) {
    for text in expected {
        assert!(frame.contains(text), "{text:?} is drawn in\n{frame}");
    }
}

fn assert_hides(frame: &str, hidden: &[&str]) {
    for text in hidden {
        assert!(!frame.contains(text), "{text:?} is not drawn in\n{frame}");
    }
}

#[test]
fn the_browser_opens_and_closes_by_its_command_its_chord_and_its_way_back() {
    let holder = workspace_dir();
    let mut app = connected_application(holder.path()).with_session_clock(|| SessionTimestamp(NOW));
    let before = rendered_application_rows(&app);
    assert!(
        !before.join("\n").to_lowercase().contains("issues"),
        "the sidebar offers no way in of its own"
    );
    // The slash command, from the composer.
    for character in "/issues".chars() {
        key(&mut app, KeyCode::Char(character));
    }
    key(&mut app, KeyCode::Enter);
    assert!(app.issues().is_open());
    let browsing = rendered_application_rows(&app).join("\n");
    assert_shows(&browsing, &["← Sessions", "[r] [+]", "/ Search issues"]);

    // Esc, the chord, and a press on the way back each leave it as it was.
    let mut desk = Desk {
        app,
        holder,
        asked: Vec::new(),
    };
    desk.press(KeyCode::Esc);
    assert!(!desk.app.issues().is_open());
    assert_eq!(rendered_application_rows(&desk.app), before);
    desk.lead('i');
    assert!(desk.app.issues().is_open());
    desk.lead('i');
    assert_eq!(rendered_application_rows(&desk.app), before);
    desk.lead('i');
    desk.click(WIDE, "← Sessions");
    assert!(!desk.app.issues().is_open());
    assert_eq!(rendered_application_rows(&desk.app), before);
}

#[test]
fn palette_shortcut_over_issues_leaves_the_next_key_to_issues() {
    let mut desk = Desk::arrive();
    desk.lead('/');
    assert!(!desk.frame(WIDE).contains("Command palette"));
    desk.press(KeyCode::Esc);
    assert!(!desk.app.issues().is_open());
}

#[test]
fn three_columns_hold_the_inbox_the_reader_and_the_inspector() {
    let mut desk = Desk::on_an_issue();
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "All open ▾ · Everywhere",
            "Filters",
            "●",
            "#12 widgets",
            "· 5m",
            "The menu wobbles",
            "Gears grind",
            "● Open · acme/widgets #12 · by ada · 5m",
            "The menu wobbles.",
            "[image: Menu screenshot ↗]",
            "🚀",
            "[m] React",
            "1 comment",
            "[t] Hide timeline",
            "[L] Load older comments…",
            "ada added the label bug · 10m",
            "▎ lin · 2m",
            "▎ Seen it too [image: proof.gif ↗]",
            "[c] Add comment   [e] Edit issue",
            "[S] Start a session",
            "[K] Link to session…",
            "State [s]",
            "Labels [l]",
            "@grace",
            "Linked pull requests (1)",
            "#40 · open · closes this",
            "Linked sessions (0)",
            "github.com · this machine",
            "[o] Open on GitHub ↗",
        ],
    );
    assert_hides(&frame, &["Read-only", "[K] Link to session…  [s] State"]);

    // Tab goes round the three, `h` goes back to the first.
    assert_eq!(desk.focus(), IssuesFocus::Inbox);
    desk.press(KeyCode::Char('j'));
    assert_eq!(desk.app.issues().selected().unwrap().issue.key, "11");
    desk.press(KeyCode::Char('k'));
    for part in [
        IssuesFocus::Reader,
        IssuesFocus::Inspector,
        IssuesFocus::Inbox,
        IssuesFocus::Reader,
    ] {
        desk.press(KeyCode::Tab);
        assert_eq!(desk.focus(), part);
    }
    desk.press(KeyCode::Char('h'));
    assert_eq!(desk.focus(), IssuesFocus::Inbox);

    // The columns answer to the sidebar's and the aside's own acts.
    desk.lead('b');
    assert_hides(&desk.frame(WIDE), &["/ Search issues"]);
    assert_shows(
        &desk.frame(WIDE),
        &["← Sessions (Esc)", "[S] Start a session"],
    );
    desk.lead('b');
    assert_eq!(desk.focus(), IssuesFocus::Inbox);
    assert_shows(&desk.frame(WIDE), &["/ Search issues"]);
    desk.lead('a');
    assert_eq!(desk.focus(), IssuesFocus::Inspector);
    desk.lead('a');
    let frame = desk.frame(WIDE);
    assert_hides(&frame, &["Linked pull requests (1)"]);
    assert_shows(
        &frame,
        &[
            "[S] Start a session  [K] Link to session…  [s] State  [l] Labels",
            "Labels: bug · Assignees: grace · Pull requests: 1 · Sessions: 0",
        ],
    );
}

#[test]
fn a_linked_pull_request_says_how_its_checks_stand_once_they_are_read() {
    let mut desk = Desk::on_an_issue();
    let asks = desk.app.take_pull_request_asks();
    let [ask] = asks.as_slice() else {
        panic!("the issue's reading asks once: {asks:?}");
    };
    assert_eq!(
        ask.pull_requests
            .iter()
            .map(|pull_request| pull_request.page())
            .collect::<Vec<_>>(),
        ["https://github.com/acme/widgets/pull/40"]
    );
    assert_hides(&desk.frame(WIDE), &["checks"]);
    let status = serde_json::from_value(serde_json::json!({
        "pull_request": ask.pull_requests[0],
        "snapshot": {
            "state": "open",
            "title": "Steady the menu",
            "head_branch": "steady",
            "base_branch": "main",
            "checks_state": "failure",
            "review_decision": "none",
            "mergeability": "mergeable",
            "updated_at": 1,
            "synced_at": 1,
        },
    }))
    .expect("a pull request's status");
    desk.app
        .handle_event(ApplicationEvent::PullRequestStatuses(
            PullRequestStatusesAnswer {
                id: ask.id,
                result: Ok(PullRequestStatuses {
                    statuses: vec![status],
                }),
            },
        ))
        .expect("the answer lands");
    assert_shows(
        &desk.frame(WIDE),
        &[
            "#40 · open · closes this",
            "Steady the menu",
            "checks failing",
        ],
    );
    assert!(
        desk.app.take_pull_request_asks().is_empty(),
        "drawing asks nothing"
    );
}

#[test]
fn a_narrow_frame_drops_the_inspector_then_shows_one_part_at_a_time() {
    let mut desk = Desk::on_an_issue();
    assert_shows(
        &desk.frame(THREE),
        &["/ Search issues", "Linked pull requests (1)"],
    );
    let frame = desk.frame(TWO);
    assert_shows(
        &frame,
        &[
            "/ Search issues",
            "[S] Start a session",
            "[K] Link to session…",
            "Pull requests: 1 · Sessions: 0",
        ],
    );
    assert_hides(&frame, &["Linked pull requests (1)"]);
    // With no inspector on screen, Tab passes it over.
    desk.press(KeyCode::Tab);
    desk.press(KeyCode::Tab);
    assert_eq!(desk.focus(), IssuesFocus::Inbox);
    assert_shows(
        &desk.frame(NARROWEST_TWO),
        &["/ Search issues", "[S] Start a session"],
    );

    let frame = desk.frame(ONE);
    assert_shows(&frame, &["← Sessions", "/ Search issues", "#12", "#11"]);
    assert_hides(&frame, &["[S] Start a session", "The menu wobbles."]);
    desk.press(KeyCode::Enter);
    let frame = desk.frame(ONE);
    assert_shows(
        &frame,
        &["← Inbox (Esc)", "[S] Start a session", "The menu wobbles."],
    );
    assert_hides(&frame, &["/ Search issues", "Gears grind"]);
    desk.press(KeyCode::Esc);
    assert!(desk.app.issues().is_open());
    assert_shows(&desk.frame(ONE), &["/ Search issues"]);
    desk.press(KeyCode::Esc);
    assert!(!desk.app.issues().is_open());
}

/// A top-level Session as its Server lists it, called `title`.
fn listed_session(title: &str) -> SessionSummary {
    SessionSummary {
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session: shaman::protocol::Session::for_tests(Workspace::directory(
            std::path::PathBuf::from("work"),
        )),
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(NOW),
        updated_at: SessionTimestamp(NOW),
        linked_issues: Vec::new(),
    }
}

/// Says the terminal is now `size`, drawing nothing yet.
fn resize(desk: &mut Desk, size: (u16, u16)) {
    desk.app
        .handle_terminal_event(InputEvent::Resize(size.0, size.1))
        .expect("deliver a resize");
}

#[test]
fn a_column_with_no_room_is_never_given_the_keys() {
    let mut desk = Desk::on_an_issue();
    desk.frame(TWO);
    for open in ['a', 'a'] {
        desk.lead(open);
        assert_ne!(desk.focus(), IssuesFocus::Inspector);
        assert_shows(
            &desk.frame(TWO),
            &["The inspector needs a terminal 118 columns wide"],
        );
        desk.press(KeyCode::Enter);
        assert!(
            desk.app.issues().is_open(),
            "Enter starts no session from an inspector nobody sees"
        );
    }
    // One part at a time, the inbox's act turns to the inbox.
    desk.frame(ONE);
    desk.press(KeyCode::Enter);
    assert_eq!(desk.focus(), IssuesFocus::Reader);
    desk.lead('b');
    assert_shows(&desk.frame(ONE), &["/ Search issues"]);
    desk.lead('b');
    assert_shows(&desk.frame(ONE), &["/ Search issues"]);
}

#[test]
fn a_column_a_narrower_terminal_takes_away_gives_up_the_keys() {
    // Whether or not a frame is drawn before the next key.
    for drawn in [true, false] {
        for narrow in [TWO, ONE] {
            let mut desk = Desk::on_an_issue();
            desk.frame(WIDE);
            desk.lead('a');
            assert_eq!(desk.focus(), IssuesFocus::Inspector);
            if drawn {
                desk.frame(narrow);
            } else {
                resize(&mut desk, narrow);
            }
            desk.press(KeyCode::Enter);
            assert_eq!(desk.focus(), IssuesFocus::Reader, "at {narrow:?}");
            assert!(desk.app.issues().is_open());
            desk.press(KeyCode::Char('x'));
            assert!(
                desk.take(|request| matches!(request, IssuesRequest::Unlink { .. }))
                    .is_none()
            );
        }
        // The inbox hidden beside the reader is turned to once there is room
        // for one part alone, and stays hidden once there is more.
        let mut desk = Desk::on_an_issue();
        desk.frame(TWO);
        desk.lead('b');
        assert_eq!(desk.focus(), IssuesFocus::Reader);
        if drawn {
            desk.frame(ONE);
        } else {
            resize(&mut desk, ONE);
        }
        desk.press(KeyCode::Esc);
        assert_eq!(desk.focus(), IssuesFocus::Inbox);
        if drawn {
            desk.frame(TWO);
        } else {
            resize(&mut desk, TWO);
        }
        desk.press(KeyCode::Down);
        assert_eq!(desk.focus(), IssuesFocus::Reader);
        assert_eq!(
            desk.app.issues().selected().unwrap().issue.key,
            "12",
            "no key moves a list nobody sees"
        );
    }
}

#[test]
fn every_letter_does_what_its_label_says() {
    let sheet = |desk: &Desk| {
        match desk.app.issues().sheet() {
            None => "none",
            Some(IssuesSheet::Views(_)) => "views",
            Some(IssuesSheet::Filters(_)) => "filters",
            Some(IssuesSheet::State(_)) => "state",
            Some(IssuesSheet::Choices(sheet)) => sheet.kind.title(),
            Some(IssuesSheet::Reactions(_)) => "reactions",
            Some(IssuesSheet::Comment(_)) => "comment",
            Some(IssuesSheet::Edit(_)) => "edit",
            Some(IssuesSheet::Link(_)) => "link",
            Some(IssuesSheet::Create(_)) => "create",
        }
        .to_owned()
    };
    for (letter, opens) in [
        ('v', "views"),
        ('f', "filters"),
        ('s', "state"),
        ('l', "Labels"),
        ('a', "Assignees"),
        ('m', "reactions"),
        ('c', "comment"),
        ('e', "edit"),
        ('K', "link"),
        ('n', "create"),
        ('+', "create"),
    ] {
        let mut desk = Desk::on_an_issue();
        desk.frame(WIDE);
        desk.press(KeyCode::Char(letter));
        assert_eq!(sheet(&desk), opens, "{letter}");
    }

    let mut desk = Desk::on_an_issue();
    desk.press(KeyCode::Char('t'));
    assert_shows(&desk.frame(WIDE), &["[t] Show timeline"]);
    assert_hides(&desk.frame(WIDE), &["added the label"]);
    desk.press(KeyCode::Char('t'));
    assert_shows(&desk.frame(WIDE), &["added the label"]);

    desk.press(KeyCode::Char('O'));
    assert_shows(&desk.frame(WIDE), &["This machine"]);
    desk.press(KeyCode::Char('O'));
    assert_shows(&desk.frame(WIDE), &["Everywhere"]);
}

#[test]
fn the_letter_that_loads_more_loads_what_the_part_in_hand_has_more_of() {
    let mut desk = Desk::on_an_issue();
    desk.press(KeyCode::Char('r'));
    let ask = desk.expect("the listing again", |request| {
        matches!(request, IssuesRequest::List(_))
    });
    desk.answer(
        &ask,
        IssuesResponse::List(IssueListing {
            entries: vec![summary("acme/widgets", "12", "The menu wobbles", 5)],
            next_cursors: [("github.com#0".to_owned(), "next".to_owned())].into(),
            ..IssueListing::default()
        }),
    );
    assert_shows(&desk.frame(WIDE), &["[L] Load more issues…"]);
    desk.press(KeyCode::Char('L'));
    assert!(
        desk.take(|request| {
            matches!(request, IssuesRequest::List(request) if !request.cursors.is_empty())
        })
        .is_some()
    );
    assert_shows(&desk.frame(WIDE), &["Reading more issues…"]);
    desk.press(KeyCode::Tab);
    desk.press(KeyCode::Char('L'));
    assert!(
        desk.take(|request| matches!(request, IssuesRequest::OlderComments(_)))
            .is_some()
    );
}

#[test]
fn a_reaction_and_a_session_link_are_made_by_key_alone() {
    let mut desk = Desk::on_an_issue();
    desk.press(KeyCode::Char('m'));
    assert_shows(&desk.frame(WIDE), &["To: This issue", "you reacted"]);
    desk.press(KeyCode::Enter);
    assert!(
        desk.take(|request| {
            matches!(request, IssuesRequest::React(request)
                if request.reaction == IssueReactionKind::ThumbsUp && request.add)
        })
        .is_some()
    );
    desk.press(KeyCode::Esc);

    desk.press(KeyCode::Char('K'));
    let ask = desk.expect("the sessions", |request| {
        *request == IssuesRequest::Sessions
    });
    let listed = listed_session("Steady the menu");
    let session_id = listed.session.id;
    desk.answer(&ask, IssuesResponse::Sessions(vec![listed]));
    assert_shows(&desk.frame(WIDE), &["› [ ] Steady the menu"]);
    desk.press(KeyCode::Char(' '));
    let ask = desk.expect("the link", |request| {
        matches!(request, IssuesRequest::Link { .. })
    });
    desk.answer(
        &ask,
        IssuesResponse::Links(SessionIssueLinks {
            session_id,
            links: vec![SessionIssueLink {
                issue: scope("acme/widgets").issue("12"),
                display_key: "#12".to_owned(),
                title: "The menu wobbles".to_owned(),
                url: String::new(),
                source: IssueLinkSource::Manual,
                linked_at: SessionTimestamp(NOW),
            }],
        }),
    );
    assert_shows(&desk.frame(WIDE), &["[x] Steady the menu"]);
    desk.press(KeyCode::Esc);

    // Let go of from the inspector, by the letter beside it.
    desk.lead('a');
    for _ in 0..6 {
        desk.press(KeyCode::Down);
    }
    assert_shows(&desk.frame(WIDE), &["›↗ Steady the menu"]);
    desk.press(KeyCode::Char('x'));
    assert!(
        desk.take(|request| {
            matches!(request, IssuesRequest::Unlink { session_id: unlinked, .. }
                if *unlinked == session_id)
        })
        .is_some()
    );
}

#[test]
fn a_saved_view_is_renamed_and_removed_by_key() {
    let mut desk = Desk::on_an_issue();
    let ask = desk.expect("the saved views", |request| {
        *request == IssuesRequest::SavedViews
    });
    desk.answer(
        &ask,
        IssuesResponse::SavedViews(IssueSavedViews {
            views: vec![IssueSavedView {
                id: "v1".to_owned(),
                name: "Bugs".to_owned(),
                filter: IssueFilter::default(),
                hide_workspaces: Vec::new(),
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(1),
            }],
        }),
    );
    desk.press(KeyCode::Char('v'));
    for _ in 0..3 {
        desk.press(KeyCode::Down);
    }
    desk.press(KeyCode::Char('r'));
    assert_shows(&desk.frame(WIDE), &["Rename view", "› Bugs"]);
    desk.write(" first");
    desk.press(KeyCode::Enter);
    let ask = desk.expect("the rename", |request| {
        matches!(request, IssuesRequest::ReplaceView { input, .. } if input.name == "Bugs first")
    });
    desk.settle(&ask, Err(IssueFailure::new(None, "down")));
    desk.press(KeyCode::Esc);
    desk.press(KeyCode::Char('d'));
    assert_shows(
        &desk.frame(WIDE),
        &["Remove Bugs? Press d again to confirm"],
    );
    desk.press(KeyCode::Char('d'));
    assert!(
        desk.take(|request| matches!(request, IssuesRequest::RemoveView { .. }))
            .is_some()
    );
}

/// What no cell may hold: a terminal escape of each sort, every way of
/// turning text about, and what draws nothing.
const POISON: &str = "\u{1b}]0;x\u{7}\u{1b}[2J\u{9b}31m\u{90}q\u{9c}\u{202a}\u{202e}\u{2066}\u{2069}\
                      \u{200e}\u{200f}\u{200b}\u{feff}\u{e0041}\r\n\t\u{0}";

/// `value` with [`POISON`] put in the middle of every string a tracker or a
/// Server writes, whatever it is for; a name of one of a set of kinds reads
/// as that kind or not at all.
fn poisoned(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                if !matches!(
                    name.as_str(),
                    "tracker" | "category" | "kind" | "source" | "session_id" | "workspace_id"
                ) {
                    poisoned(field);
                }
            }
        }
        serde_json::Value::Array(entries) => entries.iter_mut().for_each(poisoned),
        serde_json::Value::String(text) => {
            let middle = text.len() / 2;
            let middle = (0..=middle)
                .rev()
                .find(|at| text.is_char_boundary(*at))
                .unwrap_or(0);
            text.insert_str(middle, POISON);
        }
        _ => {}
    }
}

fn poison<T: serde::Serialize + serde::de::DeserializeOwned>(of: &T) -> T {
    let mut value = serde_json::to_value(of).expect("it is written");
    poisoned(&mut value);
    serde_json::from_value(value).expect("it is read")
}

/// Fails where any cell of `desk`'s frame at `size` holds what acts on a
/// terminal, turns text about or draws nothing.
fn assert_clean(desk: &Desk, size: (u16, u16), showing: &str) {
    let buffer = rendered_application_buffer(&desk.app, size.0, size.1);
    for cell in buffer.content() {
        assert!(
            !cell.symbol().chars().any(|character| {
                character.is_control()
                    || matches!(character,
                        '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e0fff}')
            }),
            "{:?} is drawn, showing {showing} at {size:?}",
            cell.symbol()
        );
    }
}

#[test]
fn no_field_a_tracker_or_a_server_writes_reaches_a_cell_unclean() {
    let mut whole = detail(summary("acme/widgets", "12", "The menu wobbles", 5));
    whole.comments[0].updated_at = Some(SessionTimestamp(NOW));
    whole.comments[0].internal = true;
    for kind in [
        IssueEventKind::Closed,
        IssueEventKind::Assigned,
        IssueEventKind::Renamed,
        IssueEventKind::Referenced,
        IssueEventKind::StateChanged,
    ] {
        whole.timeline.push(IssueEvent {
            kind,
            assignee: Some("grace".to_owned()),
            previous_title: Some("Old".to_owned()),
            title: Some("New".to_owned()),
            state: Some(IssueState {
                category: IssueStateCategory::Closed,
                name: "Closed".to_owned(),
                close_reason: Some("completed".to_owned()),
            }),
            source_url: Some("https://github.com/acme/widgets/pull/1".to_owned()),
            source_title: Some("A fix".to_owned()),
            ..whole.timeline[0].clone()
        });
    }
    let whole = poison(&whole);
    let key = whole.summary.issue.key.clone();
    let error = |kind| {
        poison(&IssueListError {
            tracker: IssueTrackerKind::GitHub,
            host: "ghe.example.com".to_owned(),
            scopes: vec!["acme/secret".to_owned()],
            kind,
            message: "the scope was refused".to_owned(),
        })
    };
    let errors = vec![
        error(IssueErrorKind::NotFound),
        error(IssueErrorKind::HostDisabled),
        error(IssueErrorKind::InvalidInput),
        error(IssueErrorKind::NotConfigured),
    ];

    // Nothing read but errors, then an issue whole under them.
    let mut blocked = Desk::arrive();
    blocked.lists_with(Vec::new(), errors.clone());
    let mut desk = Desk::arrive();
    let ask = desk.expect("the saved views", |request| {
        *request == IssuesRequest::SavedViews
    });
    desk.answer(
        &ask,
        IssuesResponse::SavedViews(poison(&IssueSavedViews {
            views: vec![IssueSavedView {
                id: "v1".to_owned(),
                name: "Bugs".to_owned(),
                filter: IssueFilter {
                    labels: vec!["bug".to_owned()],
                    assignee: Some("ada".to_owned()),
                    ..IssueFilter::default()
                },
                hide_workspaces: Vec::new(),
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(1),
            }],
        })),
    );
    let ask = desk.expect("the scopes", |request| *request == IssuesRequest::Scopes);
    desk.answer(
        &ask,
        IssuesResponse::Scopes(poison(&IssueScopes {
            scopes: vec![IssueScopeEntry {
                scope: scope("acme/widgets"),
                workspace_id: workspace(&desk.holder, "widgets").id,
                primary: true,
                remote: Some("origin".to_owned()),
                issues_enabled: Some(true),
                writable: true,
            }],
            url_patterns: Vec::new(),
        })),
    );
    desk.lists_with(vec![whole.summary.clone()], errors);
    let ask = desk.expect("the issue", |request| {
        matches!(request, IssuesRequest::Detail(request) if request.issue.key.starts_with('1'))
    });
    desk.answer(&ask, IssuesResponse::Detail(Box::new(whole.clone())));
    let ask = desk.expect("the linked sessions", |request| {
        matches!(request, IssuesRequest::LinkedSessions(_))
    });
    desk.answer(
        &ask,
        IssuesResponse::LinkedSessions(IssueLinkedSessions {
            entries: vec![IssueLinkedSessionsEntry {
                issue: whole.summary.issue.clone(),
                sessions: vec![poison(&IssueLinkedSession {
                    session_id: SessionId::new(),
                    title: "Steady the menu".to_owned(),
                    source: IssueLinkSource::Agent,
                    linked_at: SessionTimestamp(NOW),
                })],
            }],
        }),
    );
    for size in [WIDE, TWO, ONE, (200, 60)] {
        assert_clean(&blocked, size, "errors alone");
        assert_clean(&desk, size, "the issue");
    }
    assert_shows(&desk.frame(WIDE), &["menu"]);
    for letter in ['v', 'f', 's', 'l', 'a', 'm', 'c', 'e', 'K', 'n'] {
        desk.press(KeyCode::Char(letter));
        assert!(
            desk.app.issues().sheet().is_some(),
            "{letter} opens a sheet"
        );
        if let Some(ask) = desk.take(|request| matches!(request, IssuesRequest::Candidates(_))) {
            desk.answer(
                &ask,
                IssuesResponse::Candidates(poison(&IssueCandidates {
                    assignees: vec![IssueUser {
                        name: Some("Ada".to_owned()),
                        ..user("ada")
                    }],
                    labels: vec![IssueLabel {
                        name: "docs".to_owned(),
                        color: Some("ff0000".to_owned()),
                        description: Some("Words".to_owned()),
                    }],
                    assignee_search: false,
                })),
            );
        }
        if let Some(ask) = desk.take(|request| matches!(request, IssuesRequest::Templates(_))) {
            desk.answer(&ask, IssuesResponse::Templates(poison(&templates())));
        }
        for size in [WIDE, ONE] {
            assert_clean(&desk, size, &format!("the sheet {letter} opens"));
        }
        if letter == 'n' {
            desk.press(KeyCode::Enter);
            assert_clean(&desk, WIDE, "the form");
        }
        while desk.app.issues().sheet().is_some() {
            desk.press(KeyCode::Esc);
        }
    }

    // What is said as a change must wait, or fails, is the Server's too.
    desk.press(KeyCode::Char('s'));
    desk.press(KeyCode::Up);
    desk.press(KeyCode::Enter);
    let change = desk.expect("the state", |request| {
        matches!(request, IssuesRequest::SetState(_))
    });
    desk.press(KeyCode::Esc);
    desk.press(KeyCode::Char('s'));
    desk.press(KeyCode::Up);
    desk.press(KeyCode::Enter);
    assert_shows(&desk.frame(WIDE), &["Another change to"]);
    assert_clean(&desk, WIDE, "the refusal of a second change");
    desk.press(KeyCode::Esc);
    desk.settle(
        &change,
        Err(IssueFailure {
            kind: Some(IssueErrorKind::InvalidInput),
            message: format!("no{POISON} such state"),
        }),
    );
    assert_clean(&desk, WIDE, "a failure");
    assert!(key.contains('\u{1b}'), "the key itself was poisoned");

    desk.press(KeyCode::Char('S'));
    for size in [WIDE, TWO, ONE] {
        assert_clean(&desk, size, "the Landing");
    }
}

#[test]
fn every_frame_size_draws_without_a_fault() {
    let mut desk = Desk::on_an_issue();
    for open in [None, Some('f'), Some('v'), Some('e'), Some('n'), Some('K')] {
        if let Some(open) = open {
            desk.press(KeyCode::Char(open));
            assert!(desk.app.issues().sheet().is_some(), "{open} opens a sheet");
        }
        for width in [40, 60, 87, 88, 117, 118, 200] {
            for height in [8, 12, 24, 60] {
                desk.frame((width, height));
            }
        }
        while desk.app.issues().sheet().is_some() {
            desk.press(KeyCode::Esc);
        }
    }
}

#[test]
fn a_picture_is_a_link_opened_by_a_press_or_a_key() {
    let mut desk = Desk::on_an_issue();
    assert_eq!(
        desk.click(WIDE, "Menu screenshot"),
        ApplicationTransition::OpenHyperlink(
            "https://github.com/user-attachments/assets/menu.png".to_owned()
        )
    );
    desk.frame(WIDE);
    assert_eq!(
        desk.press(KeyCode::Char('g')),
        ApplicationTransition::OpenHyperlink(
            "https://github.com/user-attachments/assets/menu.png".to_owned()
        )
    );
    assert_eq!(
        desk.press(KeyCode::Char('o')),
        ApplicationTransition::OpenHyperlink(
            "https://github.com/acme/widgets/issues/12".to_owned()
        )
    );
    assert_eq!(
        desk.click(WIDE, "#40 · open"),
        ApplicationTransition::OpenHyperlink("https://github.com/acme/widgets/pull/40".to_owned())
    );
}

#[test]
fn a_link_is_pressed_where_it_is_drawn_whatever_is_cleaned_before_it() {
    let mut whole = detail(summary("acme/widgets", "12", "The menu wobbles", 5));
    whole.body = "日\u{3000}本\u{115F}語\u{3000}\u{200B}[zebra](https://a.test/p) after".to_owned();
    let mut desk = Desk::reading(whole);
    let buffer = rendered_application_buffer(&desk.app, WIDE.0, WIDE.1);
    let (_, row) = text_position(&buffer, "zebra");
    // By its cells, since what is before it is drawn two to a character.
    let column = (0..WIDE.0 - 5)
        .find(|column| {
            "zebra"
                .chars()
                .zip(*column..)
                .all(|(letter, at)| buffer[(at, row)].symbol() == letter.to_string())
        })
        .unwrap();
    let open = ApplicationTransition::OpenHyperlink("https://a.test/p".to_owned());
    for (at, opens) in [
        (column - 1, false),
        (column, true),
        (column + 4, true),
        (column + 5, false),
    ] {
        desk.frame(WIDE);
        assert_eq!(
            left_click_at(&mut desk.app, (at, row)) == open,
            opens,
            "column {at}, of a link at {column}"
        );
    }
}

/// Markdown reads a character reference as its character once the body is
/// already clean, so what is drawn is cleaned after.
#[test]
fn a_hidden_character_written_by_reference_is_drawn_no_more_than_one_written_as_itself() {
    let mut whole = detail(summary("acme/widgets", "12", "The menu wobbles", 5));
    whole.body = "pay&#x202E;&zwj;&#xE0041;one **pay&#8203;two** [pay&rlm;three](https://a.test) \
                  ![pay&#x202E;four](https://a.test/b.png) <b>pay&#x200B;five</b>"
        .to_owned();
    let desk = Desk::reading(whole);
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &["payone", "paytwo", "paythree", "payfour", "payfive"],
    );
    assert!(
        !frame.chars().any(|character| matches!(
            character,
            '\u{202e}' | '\u{200b}' | '\u{200d}' | '\u{200f}' | '\u{e0041}'
        )),
        "{frame:?}"
    );
}

#[test]
fn nothing_an_issue_says_reaches_the_terminal_as_a_control() {
    let mut whole = detail(summary(
        "acme/widgets",
        "12",
        "Owned\u{1b}]0;title\u{7}\u{202e}",
        5,
    ));
    whole.summary.labels[0].name = "bug\u{1b}[31m".to_owned();
    whole.summary.state.name = "Open\u{9b}2J".to_owned();
    whole.summary.author = Some(user("ada\u{1b}c"));
    whole.body = "See [here](https://a.test/\u{1b}]8;;x) and \u{1b}[2Jgone \
                  ![x](javascript:alert) `co\u{7}de`"
        .to_owned();
    whole.comments[0].body = "\u{1b}P1;2|\u{90}evil".to_owned();
    whole.timeline[0].label = Some("\u{1b}[5mblink".to_owned());
    let desk = Desk::reading(whole);
    for size in [WIDE, TWO, ONE] {
        let buffer = rendered_application_buffer(&desk.app, size.0, size.1);
        for cell in buffer.content() {
            assert!(
                !cell
                    .symbol()
                    .chars()
                    .any(|character| character.is_control() || character == '\u{202e}'),
                "{:?}",
                cell.symbol()
            );
        }
    }
    assert_shows(&desk.frame(WIDE), &["Owned]0;title"]);
}

#[test]
fn a_rate_limit_counts_down_above_what_is_still_shown() {
    let mut desk = Desk::on_an_issue();
    desk.press(KeyCode::Char('r'));
    let error = |host: &str, kind| IssueListError {
        tracker: IssueTrackerKind::GitHub,
        host: host.to_owned(),
        scopes: vec!["acme/widgets".to_owned()],
        kind,
        message: "refused".to_owned(),
    };
    desk.lists_with(
        vec![summary("acme/widgets", "12", "The menu wobbles", 5)],
        vec![error(
            "github.com",
            IssueErrorKind::RateLimited {
                retry_at: Some(SessionTimestamp(NOW + 4 * 60_000)),
                secondary: false,
            },
        )],
    );
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "GitHub rate limit reached — resuming in 4m · Showing cached data",
            "The menu wobbles.",
        ],
    );
    assert_eq!(
        desk.app.issues_wakeup(),
        Some(std::time::Duration::from_secs(60)),
        "it is drawn again only as the minutes it says change"
    );
    desk.press(KeyCode::Esc);
    desk.frame(WIDE);
    assert_eq!(
        desk.app.issues_wakeup(),
        None,
        "a countdown nobody can see wakes nothing"
    );
}

/// A Client paired with `studio`, whose issues its browser reads beside this
/// machine's.
fn beside_a_remote() -> Desk {
    let holder = workspace_dir();
    let mut app = connected_application(holder.path()).with_session_clock(|| SessionTimestamp(NOW));
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
        ready_health(fixture_instance_id(), 42_424).with_new_session_agent_selection(Some(
            AgentSelection {
                provider: ProviderId::new("codex"),
                model: ModelId::new("gpt"),
                options: Vec::new(),
            },
        )),
    )))
    .expect("the Server says which agent the Landing begins on");
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(vec![
        Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        },
    ])))
    .expect("the Server says which Remotes it is paired with");
    invoke(&mut app, SemanticCommandId::IssuesToggle);
    let mut desk = Desk {
        app,
        holder,
        asked: Vec::new(),
    };
    desk.gather();
    desk
}

impl Desk {
    /// Answers the listing asked of `origin`.
    fn lists_on(
        &mut self,
        origin: &Origin,
        entries: Vec<IssueSummary>,
        errors: Vec<IssueListError>,
    ) {
        self.gather();
        let at = self
            .asked
            .iter()
            .position(|ask| ask.origin == *origin && matches!(ask.request, IssuesRequest::List(_)))
            .expect("the listing is asked for");
        let ask = self.asked.remove(at);
        self.answer(
            &ask,
            IssuesResponse::List(IssueListing {
                entries,
                errors,
                ..IssueListing::default()
            }),
        );
    }
}

#[test]
fn a_remote_not_signed_in_is_named_above_this_machines_issues() {
    let mut desk = beside_a_remote();
    desk.lists_on(
        &Origin::Local,
        vec![summary("acme/widgets", "12", "The menu wobbles", 5)],
        Vec::new(),
    );
    desk.lists_on(
        &Origin::Remote("studio".to_owned()),
        Vec::new(),
        vec![IssueListError {
            tracker: IssueTrackerKind::GitHub,
            host: "github.com".to_owned(),
            scopes: vec!["acme/gears".to_owned()],
            kind: IssueErrorKind::NotConfigured,
            message: "none".to_owned(),
        }],
    );
    assert_shows(
        &desk.frame((160, 40)),
        &[
            "GitHub isn't signed in on studio — sign in with gh or add a token in studio's",
            "#12",
            "The menu wobbles",
        ],
    );
    assert_hides(&desk.frame(WIDE), &["Open Integrations settings"]);
}

#[test]
fn a_session_begins_on_the_remote_its_issue_is_reached_through() {
    let mut desk = beside_a_remote();
    let mut settings = shaman_protocol::SettingsSnapshot::default();
    settings.settings.worktree.new_for_issues = true;
    desk.app
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            settings,
        )))
        .expect("settings enable new worktrees for issues");
    let studio = Origin::Remote("studio".to_owned());
    let gears = workspace(&desk.holder, "gears");
    // What this machine holds is of no account to it.
    for (origin, held) in [
        (Origin::Local, Vec::new()),
        (studio.clone(), vec![gears.clone()]),
    ] {
        for (is, response) in [
            (
                IssuesRequest::Workspaces,
                IssuesResponse::Workspaces(held.clone()),
            ),
            (
                IssuesRequest::Scopes,
                IssuesResponse::Scopes(IssueScopes {
                    scopes: held
                        .iter()
                        .map(|workspace| IssueScopeEntry {
                            scope: scope("acme/gears"),
                            workspace_id: workspace.id.clone(),
                            primary: true,
                            remote: None,
                            issues_enabled: Some(true),
                            writable: true,
                        })
                        .collect(),
                    url_patterns: Vec::new(),
                }),
            ),
        ] {
            let at = desk
                .asked
                .iter()
                .position(|ask| ask.origin == origin && ask.request == is)
                .expect("each Server is asked what it holds");
            let ask = desk.asked.remove(at);
            desk.answer(&ask, response);
        }
    }
    desk.lists_on(&Origin::Local, Vec::new(), Vec::new());
    desk.lists_on(
        &studio,
        vec![summary("acme/gears", "3", "Gears grind", 5)],
        Vec::new(),
    );
    assert_shows(&desk.frame(WIDE), &["#3 gears [studio]"]);
    let ApplicationTransition::MoveLandingAndResolveWorkspace {
        origin,
        request_id,
        request,
        catalog_origins,
    } = desk.press(KeyCode::Char('S'))
    else {
        panic!("the landing moves to the remote as it lands")
    };
    assert_eq!(origin, studio);
    assert!(catalog_origins.contains(&studio));
    assert_eq!(request.workspace_id.as_ref(), Some(&gears.id));
    let mut resolved = ResolvedWorkspace::directory(gears.path.clone());
    resolved.workspace = gears;
    desk.app
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin,
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            result: Ok(resolved),
        })
        .expect("the Landing is resolved");
    assert!(
        !desk
            .app
            .take_asked_again()
            .iter()
            .any(|ask| matches!(ask, ApplicationTransition::RememberLandingChoice(_))),
        "where an issue belongs is not where the reader chose to begin"
    );
    // Which agent the Remote begins on is the Remote's to say, and the new
    // worktree waits to know whom it is made for.
    desk.app
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: studio,
            event: ManagedEvent::Connected(
                ready_health(uuid::Uuid::new_v4(), 7).with_new_session_agent_selection(Some(
                    AgentSelection {
                        provider: ProviderId::new("claude"),
                        model: ModelId::new("opus"),
                        options: Vec::new(),
                    },
                )),
            ),
        })
        .expect("the Remote answers");
    assert_shows(
        &desk.frame((200, 40)),
        &["#3 Gears grind [×]", "studio", "New worktree on submit"],
    );
}

#[test]
fn nothing_signed_in_offers_the_settings_that_fix_it() {
    let mut desk = Desk::arrive();
    let ask = desk.expect("a listing", |request| {
        matches!(request, IssuesRequest::List(_))
    });
    desk.settle(
        &ask,
        Err(IssueFailure::new(
            Some(IssueErrorKind::NotConfigured),
            "none",
        )),
    );
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "No issues could be read",
            "GitHub isn't signed in on this machine · [i] Open Integrations settings",
        ],
    );
    desk.click(WIDE, "GitHub isn't signed in");
    assert_shows(&desk.frame(WIDE), &["GitHub hosts", "Settings"]);
    assert!(desk.app.issues().is_open(), "the panel stands over it");
    // As its key does, with no pointer to be had.
    desk.press(KeyCode::Esc);
    assert_hides(&desk.frame(WIDE), &["GitHub hosts"]);
    desk.press(KeyCode::Char('i'));
    assert_shows(&desk.frame(WIDE), &["GitHub hosts", "Settings"]);
}

#[test]
fn an_issue_outside_every_workspace_is_read_and_not_changed() {
    let mut desk = Desk::arrive();
    desk.holds(&[("widgets", "acme/widgets", true)]);
    desk.lists(Vec::new());
    desk.press(KeyCode::Char('/'));
    let url = "https://github.com/other/project/issues/9";
    desk.app
        .handle_terminal_event(InputEvent::Paste(url.to_owned()))
        .unwrap();
    desk.press(KeyCode::Enter);
    let ask = desk.expect("the address", |request| {
        *request == IssuesRequest::ResolveUrl(url.to_owned())
    });
    desk.answer(
        &ask,
        IssuesResponse::ResolvedUrl(ResolvedIssueUrl {
            issue: scope("other/project").issue("9"),
            display_key: "#9".to_owned(),
            writable: false,
            workspace_ids: Vec::new(),
        }),
    );
    desk.reads(detail(IssueSummary {
        writable: false,
        ..summary("other/project", "9", "Elsewhere", 5)
    }));
    for size in [WIDE, TWO, ONE] {
        let frame = desk.frame(size);
        assert_shows(
            &frame,
            &[
                "Read-only · outside local workspaces",
                "outside your local workspaces, so it can be read here",
                "[S] Start a session",
            ],
        );
        assert_hides(
            &frame,
            &[
                "[c] Add comment",
                "[e] Edit",
                "[m] React",
                "[s]",
                "[l]",
                "[a]",
            ],
        );
    }
    desk.press(KeyCode::Char('e'));
    assert!(desk.app.issues().sheet().is_none());
    assert_shows(
        &desk.frame(WIDE),
        &["This issue is outside your local workspaces"],
    );
}

#[test]
fn a_comment_is_written_over_lines_and_sent_with_ctrl_s() {
    let mut desk = Desk::on_an_issue();
    desk.press(KeyCode::Char('c'));
    desk.write("Looks god");
    desk.press(KeyCode::Left);
    desk.press(KeyCode::Char('o'));
    desk.press(KeyCode::End);
    desk.press(KeyCode::Enter);
    desk.write("Thanks");
    desk.press(KeyCode::Up);
    desk.press(KeyCode::Home);
    desk.press(KeyCode::Delete);
    desk.press(KeyCode::Char('l'));
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &["Add comment", "looks good", "Thanks", "Ctrl+S add comment"],
    );
    desk.hold('s');
    let ask = desk.expect("the comment", |request| {
        matches!(request, IssuesRequest::Comment(_))
    });
    let IssuesRequest::Comment(request) = &ask.request else {
        unreachable!()
    };
    assert_eq!(request.body, "looks good\nThanks");
    assert_shows(&desk.frame(WIDE), &["Adding the comment…"]);
    desk.answer(
        &ask,
        IssuesResponse::Comment(Box::new(IssueComment {
            id: "c10".to_owned(),
            author: Some(user("octocat")),
            body: "looks good\nThanks".to_owned(),
            created_at: SessionTimestamp(NOW),
            updated_at: None,
            url: None,
            internal: false,
            reactions: Vec::new(),
        })),
    );
    assert_shows(
        &desk.frame(WIDE),
        &["▎ octocat · now", "2 comments", "Added the comment"],
    );
}

#[test]
fn the_state_is_chosen_among_those_the_issue_offers() {
    let mut desk = Desk::on_an_issue();
    desk.click(WIDE, "● Open ");
    desk.press(KeyCode::Char('s'));
    let frame = desk.frame(WIDE);
    assert_shows(&frame, &["● Todo", "● Open (now)", "✓ Done"]);
    // Pointing at a row focuses it, and Enter takes it.
    desk.click(WIDE, "✓ Done");
    desk.press(KeyCode::Enter);
    let ask = desk.expect("the state", |request| {
        matches!(request, IssuesRequest::SetState(_))
    });
    assert!(matches!(&ask.request, IssuesRequest::SetState(request) if request.state == "Done"));
    desk.settle(
        &ask,
        Err(IssueFailure::new(
            Some(IssueErrorKind::ReopenRequired),
            "closed",
        )),
    );
    assert_shows(
        &desk.frame(WIDE),
        &["Couldn't change the state: Reopen the issue before changing this"],
    );
}

#[test]
fn views_are_turned_by_brackets_and_kept_from_their_sheet() {
    let mut desk = Desk::on_an_issue();
    let ask = desk.expect("the saved views", |request| {
        *request == IssuesRequest::SavedViews
    });
    desk.answer(&ask, IssuesResponse::SavedViews(IssueSavedViews::default()));
    desk.press(KeyCode::Char(']'));
    assert_shows(&desk.frame(WIDE), &["Assigned to me ▾"]);
    desk.press(KeyCode::Char('['));
    desk.press(KeyCode::Char('v'));
    assert_shows(
        &desk.frame(WIDE),
        &["› ● All open", "Assigned to me", "Created by me"],
    );
    desk.press(KeyCode::Char('n'));
    desk.write("Mine, now");
    assert_shows(
        &desk.frame(WIDE),
        &["Save filters as a view", "› Mine, now"],
    );
    desk.press(KeyCode::Enter);
    assert!(
        desk.take(|request| {
            matches!(request, IssuesRequest::AddView(input) if input.name == "Mine, now")
        })
        .is_some()
    );
    desk.press(KeyCode::Esc);
    desk.press(KeyCode::Esc);

    desk.press(KeyCode::Char('f'));
    assert_shows(
        &desk.frame(WIDE),
        &[
            "› State",
            "Involvement",
            "Recently updated",
            "widgets",
            "Shown",
        ],
    );
    desk.press(KeyCode::Char(' '));
    desk.press(KeyCode::Esc);
    assert_shows(&desk.frame(WIDE), &["All open* ▾", "Filters(1)"]);
}

fn templates() -> IssueTemplates {
    IssueTemplates {
        templates: vec![IssueTemplate {
            name: "Bug report".to_owned(),
            about: "Something broke".to_owned(),
            title: String::new(),
            body: "### What happened".to_owned(),
            labels: vec!["bug".to_owned()],
            assignees: Vec::new(),
        }],
        blank_issues_enabled: true,
        external_templates: vec![IssueExternalTemplate {
            name: "Ask a question".to_owned(),
            url: "https://forum.example.com/ask".to_owned(),
            about: "Our forum".to_owned(),
        }],
        issues_enabled: true,
    }
}

#[test]
fn an_issue_is_filed_in_two_steps_from_its_repositorys_templates() {
    let mut desk = Desk::arrive();
    desk.holds(&[
        ("widgets", "acme/widgets", true),
        ("fork", "ada/widgets", false),
    ]);
    desk.lists(Vec::new());
    desk.press(KeyCode::Char('n'));
    let ask = desk.expect("the templates", |request| {
        matches!(request, IssuesRequest::Templates(_))
    });
    assert_shows(&desk.frame(WIDE), &["Reading its templates…"]);
    desk.answer(&ask, IssuesResponse::Templates(templates()));
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "New issue",
            "● acme/widgets in widgets",
            "○ ada/widgets in fork (issues are turned off)",
            "› Bug report",
            "Something broke",
            "Ask a question ↗",
            "Blank issue",
        ],
    );
    // A fork that takes none says so and goes no further.
    desk.press(KeyCode::Tab);
    desk.press(KeyCode::Enter);
    assert_shows(
        &desk.frame(WIDE),
        &["This fork doesn't take issues — choose another repository"],
    );
    desk.press(KeyCode::BackTab);
    let ask = desk.expect("the templates again", |request| {
        matches!(request, IssuesRequest::Templates(_))
    });
    desk.answer(&ask, IssuesResponse::Templates(templates()));
    desk.press(KeyCode::Down);
    assert_eq!(
        desk.press(KeyCode::Enter),
        ApplicationTransition::OpenHyperlink("https://forum.example.com/ask".to_owned())
    );
    desk.press(KeyCode::Up);
    desk.press(KeyCode::Enter);
    let frame = desk.frame(WIDE);
    assert_shows(
        &frame,
        &[
            "New issue in acme/widgets",
            "### What happened",
            "Labels: bug",
            "Assignees: none",
            "Ctrl+S file issue",
        ],
    );
    assert_hides(&frame, &["Link to this session"]);
    desk.write("Menu wobbles");
    desk.hold('s');
    let ask = desk.expect("the issue filed", |request| {
        matches!(request, IssuesRequest::Create(_))
    });
    desk.answer(
        &ask,
        IssuesResponse::Detail(Box::new(detail(summary(
            "acme/widgets",
            "13",
            "Menu wobbles",
            0,
        )))),
    );
    assert_shows(
        &desk.frame(WIDE),
        &["Filed #13", "● Open · acme/widgets #13", "Menu wobbles"],
    );
}

#[test]
fn linked_sessions_are_listed_opened_and_let_go_of() {
    let mut desk = Desk::on_an_issue();
    let ask = desk.expect("the linked sessions", |request| {
        matches!(request, IssuesRequest::LinkedSessions(_))
    });
    let session_id = SessionId::new();
    desk.answer(
        &ask,
        IssuesResponse::LinkedSessions(IssueLinkedSessions {
            entries: vec![IssueLinkedSessionsEntry {
                issue: scope("acme/widgets").issue("12"),
                sessions: vec![IssueLinkedSession {
                    session_id,
                    title: "Steady the menu".to_owned(),
                    source: IssueLinkSource::Created,
                    linked_at: SessionTimestamp(NOW),
                }],
            }],
        }),
    );
    assert_shows(
        &desk.frame(WIDE),
        &["Linked sessions (1)", "↗ Steady the menu", "started here"],
    );
    desk.click(WIDE, "[x] Unlink");
    assert!(
        desk.take(|request| matches!(request, IssuesRequest::Unlink { .. }))
            .is_some()
    );
    assert_shows(&desk.frame(WIDE), &["Changing…"]);
    assert!(matches!(
        desk.click(WIDE, "↗ Steady the menu"),
        ApplicationTransition::ViewAndAttachSession(opened) if opened.session_id == session_id
    ));
    assert!(!desk.app.issues().is_open(), "the session is what is shown");
}

/// Answers what the Landing asked to be resolved with `workspace`.
fn resolve(app: &mut Application, transition: &ApplicationTransition, workspace: Workspace) {
    let (origin, surface, request_id, _) =
        workspace_resolution(transition).expect("the Landing is resolved");
    let path = workspace.path.clone();
    let mut resolved = ResolvedWorkspace::directory(path);
    resolved.workspace = workspace;
    app.handle_event(ApplicationEvent::WorkspaceResolved {
        origin,
        surface,
        request_id,
        result: Ok(resolved),
    })
    .expect("the Landing is resolved");
}

#[test]
fn a_session_begins_from_an_issue_on_a_landing_made_ready_for_it() {
    let mut desk = Desk::on_an_issue();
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
        .expect("the Server says which agent the Landing begins on");
    let transition = desk.press(KeyCode::Char('S'));
    assert!(!desk.app.issues().is_open());
    let widgets = workspace(&desk.holder, "widgets");
    resolve(&mut desk.app, &transition, widgets);
    let frame = desk.frame(WIDE);
    assert_shows(&frame, &["#12 The menu wobbles [×]"]);
    assert_hides(
        &frame,
        &[
            "New worktree on submit",
            "preamble",
            "context",
            "first turn",
        ],
    );

    // With nothing written, what it is asked is the issue's own.
    let ApplicationTransition::CreateSession(request) = desk.press(KeyCode::Enter) else {
        panic!("a session begins directly in the current worktree")
    };
    assert_eq!(request.prompt.text, "Work on #12: The menu wobbles");
    assert_eq!(request.linked_issues.len(), 1);
}

#[test]
fn the_landing_shows_every_word_an_issue_has_it_ask_or_asks_none_of_them() {
    let title = "Wobbling ".repeat(40);
    let mut desk = Desk::reading(detail(summary("acme/widgets", "12", &title, 5)));
    let transition = desk.press(KeyCode::Char('S'));
    let widgets = workspace(&desk.holder, "widgets");
    resolve(&mut desk.app, &transition, widgets);
    // Too short a terminal to show it in, it is asked of no one.
    desk.frame((40, 5));
    assert_eq!(
        desk.press(KeyCode::Enter),
        ApplicationTransition::Continue,
        "nothing is asked its reader was not shown"
    );
    assert_shows(&desk.frame((120, 30)), &["isn't shown in full"]);

    let shown = desk
        .rows((60, 30))
        .iter()
        .map(|row| row.trim().to_owned())
        .skip_while(|row| !row.starts_with("#12"))
        .take_while(|row| !row.starts_with('┌'))
        .collect::<Vec<_>>()
        .join(" ");
    let asked = match desk.press(KeyCode::Enter) {
        ApplicationTransition::PrepareCheckout { request, .. } => request.prompt.text,
        ApplicationTransition::CreateSession(request) => request.prompt.text,
        other => panic!("a session is begun, not {other:?}"),
    };
    assert_eq!(
        asked
            .strip_prefix("Work on ")
            .map(|asked| asked.replace(':', "")),
        Some(shown.trim_end_matches("[×]").trim_end().to_owned())
    );
    assert!(
        asked.ends_with('…'),
        "a title this long is cut short: {asked}"
    );
}

#[test]
fn the_issue_is_taken_off_the_landing_by_a_press_or_by_backspace() {
    for by_press in [true, false] {
        let mut desk = Desk::on_an_issue();
        let transition = desk.press(KeyCode::Char('S'));
        let widgets = workspace(&desk.holder, "widgets");
        resolve(&mut desk.app, &transition, widgets);
        desk.write("x");
        desk.press(KeyCode::Backspace);
        assert_shows(&desk.frame(WIDE), &["#12 The menu wobbles [×]"]);
        if by_press {
            desk.click(WIDE, "[×]");
        } else {
            desk.press(KeyCode::Backspace);
        }
        assert_hides(&desk.frame(WIDE), &["#12 The menu wobbles"]);
    }
}

#[test]
fn an_issue_no_workspace_holds_asks_which_to_begin_in() {
    let mut desk = Desk::arrive();
    desk.holds(&[]);
    desk.lists(vec![summary("acme/widgets", "12", "The menu wobbles", 5)]);
    assert_eq!(
        desk.press(KeyCode::Char('S')),
        ApplicationTransition::DetachSession
    );
    assert!(matches!(
        desk.app.take_asked_again().as_slice(),
        [ApplicationTransition::ListWorkspaces(_)]
    ));
    assert_shows(&desk.frame(WIDE), &["Workspaces"]);
    desk.press(KeyCode::Esc);
    assert_shows(&desk.frame(WIDE), &["#12 The menu wobbles [×]"]);
}

/// What is picked for an issue is where that issue begins. What the reader
/// picks after it is where they choose to begin, and is remembered.
#[test]
fn a_workspace_picked_for_an_issue_is_not_remembered_and_one_picked_later_is() {
    let root = crate::tui_rendering::support::workspace_dir();
    let mut desk = Desk::arrive();
    desk.holds(&[]);
    desk.lists(vec![summary("acme/widgets", "12", "The menu wobbles", 5)]);
    desk.press(KeyCode::Char('S'));
    let ApplicationTransition::ListWorkspaces(for_the_issue) =
        desk.app.take_asked_again().remove(0)
    else {
        panic!("the reader picks a workspace for it")
    };
    let pick = |desk: &mut Desk, request, moves: usize| {
        desk.app
            .handle_event(ApplicationEvent::WorkspacesListed {
                request,
                listing: crate::tui_rendering::support::workspace_listing(vec![
                    Workspace::directory(root.path().to_owned()),
                ]),
            })
            .expect("the workspaces are listed");
        for _ in 0..moves {
            desk.press(KeyCode::Down);
        }
        let chosen = desk.press(KeyCode::Enter);
        crate::tui_rendering::support::answer_workspace_resolution(&mut desk.app, chosen);
        desk.app
            .take_asked_again()
            .into_iter()
            .filter(|ask| matches!(ask, ApplicationTransition::RememberLandingChoice(_)))
            .count()
    };
    assert_eq!(pick(&mut desk, for_the_issue, 1), 0);
    assert_eq!(
        desk.app.client_model().landing().workspace().path,
        shaman::paths::canonical(root.path()).unwrap()
    );
    let ApplicationTransition::ListWorkspaces(later) = desk
        .app
        .handle_event(ApplicationEvent::Command(
            shaman::tui::CommandId::InvokeSemantic(SemanticCommandId::WorkspaceList),
        ))
        .unwrap()
    else {
        panic!("the picker lists the workspaces")
    };
    assert_eq!(pick(&mut desk, later, 0), 1);
}

#[test]
fn the_wheel_moves_what_it_stands_over() {
    let mut desk = Desk::on_an_issue();
    let long = (0..80)
        .map(|line| format!("Line {line}\n\n"))
        .collect::<String>();
    desk.press(KeyCode::Char('r'));
    let mut whole = detail(summary("acme/widgets", "12", "The menu wobbles", 5));
    whole.body = long;
    desk.reads(whole);
    assert_shows(&desk.frame(WIDE), &["Line 0"]);
    let wheel = |desk: &mut Desk, column| {
        desk.app
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column,
                row: 20,
                modifiers: KeyModifiers::NONE,
            }))
            .unwrap();
    };
    wheel(&mut desk, 60);
    wheel(&mut desk, 60);
    assert_hides(&desk.frame(WIDE), &["Line 0 "]);
    wheel(&mut desk, 5);
    assert_eq!(desk.app.issues().selected().unwrap().issue.key, "11");
}

#[test]
fn issue_descriptions_and_comments_render_mermaid_and_toggle_independently() {
    let mut whole = detail(summary("acme/widgets", "12", "Diagram review", 5));
    whole.body = concat!(
        "Architecture:\n\n",
        "```mermaid\nstateDiagram-v2\n  [*] --> Open\n  Open --> Closed\n```\n\n",
        "```mermaid\npie title Share\n  \"A\" : 10\n```"
    )
    .to_owned();
    whole.comments[0].body = "```mermaid\nflowchart TD\n  A[Ask] --> B[Answer]\n```".to_owned();
    let mut desk = Desk::reading(whole);

    let buffer = rendered_application_buffer(&desk.app, WIDE.0, WIDE.1);
    let screen = buffer_rows(&buffer).join("\n");
    assert!(screen.contains("State diagram · Show source"), "{screen}");
    assert!(
        screen.contains("Open") && screen.contains("Closed"),
        "{screen}"
    );
    assert!(
        screen.contains("mermaid · Unsupported diagram type: pie"),
        "{screen}"
    );
    assert!(screen.contains("Flowchart · Show source"), "{screen}");
    assert!(
        screen.contains("Ask") && screen.contains("Answer"),
        "{screen}"
    );

    // Clicking the description diagram toggles only the description diagram to source.
    left_click_at(
        &mut desk.app,
        text_position(&buffer, "State diagram · Show source"),
    );
    let toggled = desk.frame(WIDE);
    assert!(
        toggled.contains("mermaid · State diagram · Show diagram")
            && toggled.contains("[*] --> Open"),
        "issue description diagram should switch to source:\n{toggled}"
    );
    assert!(
        toggled.contains("Flowchart · Show source") && !toggled.contains("A[Ask] --> B[Answer]"),
        "comment diagram must stay rendered independently:\n{toggled}"
    );
}

#[test]
fn issue_reader_keyboard_diagram_toggle_respects_viewport_and_body_extent() {
    let tall_flow = concat!(
        "flowchart TD\n",
        "  A[Alpha] --> B[Bravo]\n",
        "  B --> C[Charlie]\n",
        "  C --> D[Delta]\n",
        "  D --> E[Echo]"
    );
    let tail = (0..30)
        .map(|i| format!("Issue tail line {i}."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut whole = detail(summary("acme/widgets", "12", "Diagram keyboard toggle", 5));
    whole.body = format!("```mermaid\n{tall_flow}\n```\n\n{tail}");
    whole.comments.clear();
    let mut desk = Desk::reading(whole);
    let short: (u16, u16) = (WIDE.0, 20);

    // 1. Diagram visible at top: Ctrl+X D toggles to source and back.
    let initial = desk.frame(short);
    assert!(
        initial.contains("Flowchart · Show source") && initial.contains("Alpha"),
        "expected rendered diagram at top of issue reader:\n{initial}"
    );
    desk.lead('d');
    let after_key = desk.frame(short);
    assert!(
        after_key.contains("mermaid · Flowchart · Show diagram")
            && after_key.contains("A[Alpha] --> B[Bravo]"),
        "Ctrl+X D in issue reader should toggle visible diagram to source:\n{after_key}"
    );
    desk.lead('d');
    let restored = desk.frame(short);
    assert!(
        restored.contains("Flowchart · Show source") && !restored.contains("A[Alpha] --> B[Bravo]"),
        "second Ctrl+X D in issue reader should restore Unicode rendering:\n{restored}"
    );

    let scroll_reader = |desk: &mut Desk, kind: MouseEventKind| {
        desk.app
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: 60,
                row: 10,
                modifiers: KeyModifiers::NONE,
            }))
            .unwrap();
    };

    // 2. Scroll so the diagram's header is above the viewport while its body ("Echo") is visible.
    let mut body_only = String::new();
    for _ in 0..20 {
        scroll_reader(&mut desk, MouseEventKind::ScrollDown);
        let frame = desk.frame(short);
        if frame.contains("Echo") && !frame.contains("Show source") {
            body_only = frame;
            break;
        }
    }
    assert!(
        body_only.contains("Echo") && !body_only.contains("Show source"),
        "expected diagram header scrolled off-screen with body visible:\n{body_only}"
    );
    desk.lead('d');
    for _ in 0..20 {
        scroll_reader(&mut desk, MouseEventKind::ScrollUp);
    }
    let after_body_toggle = desk.frame(short);
    assert!(
        after_body_toggle.contains("mermaid · Flowchart · Show diagram")
            && after_body_toggle.contains("A[Alpha] --> B[Bravo]"),
        "Ctrl+X D should toggle when only the diagram body is in view:\n{after_body_toggle}"
    );
    // Restore to Unicode before testing off-screen no-op.
    desk.lead('d');
    assert!(desk.frame(short).contains("Flowchart · Show source"));

    // 3. Scroll completely past the diagram: Ctrl+X D must be a no-op.
    for _ in 0..40 {
        scroll_reader(&mut desk, MouseEventKind::ScrollDown);
    }
    let offscreen = desk.frame(short);
    assert!(
        offscreen.contains("Issue tail line 29.")
            && !offscreen.contains("Show source")
            && !offscreen.contains("Echo"),
        "expected reader scrolled past all diagrams:\n{offscreen}"
    );
    desk.lead('d');
    for _ in 0..50 {
        scroll_reader(&mut desk, MouseEventKind::ScrollUp);
    }
    let back_at_top = desk.frame(short);
    assert!(
        back_at_top.contains("Flowchart · Show source")
            && !back_at_top.contains("A[Alpha] --> B[Bravo]"),
        "Ctrl+X D with no diagram in view must not toggle an off-screen diagram:\n{back_at_top}"
    );
}
