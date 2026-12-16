//! The work on pull requests as a reader meets it: the window as the executable opens it, driven by what is pressed and
//! typed, answered as [`World`] says its Servers would, and read by what it draws.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::pull_request_work::{
    CONFIRMS_AFTER_MS, WorkAnswer, WorkAsk, WorkFailure, WorkRequest, WorkResponse,
};
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    GitActionError, GitActionErrorKind, GitActionEventKind as Heard, GitActionOutcome,
    GitActionPhase, GitCommitOutcome, GitHookStream, GitStackedAction, PullRequestCheckoutMode,
    PullRequestChecksState, PullRequestReviewDecision, PullRequestState, PullRequestWatchUntil,
    SessionTimestamp, SidebarRowDensity, StackedGitActionRequest,
};

use super::{actions, band, checkout, links};
use crate::fixtures::pr::{NUMBER, World, issue_link, link, named, read, watched};
use crate::os::Recorded;
use crate::platform::Platform;
use crate::run::{Ask, Desktop};
use crate::scenes::{Work, pose_pull_requests, pose_work};
use crate::testing::{
    NOW, Opening, a11y_node, asked, element, find, hand, opens_at_home, press, rect, running,
    text_of, within,
};
use crate::window::{SessionClock, Window};

/// A window with a Session open on a branch, and whoever answers it.
struct Desk {
    rt: Runtime<Window>,
    replies: Replies<Desktop>,
    recorded: Recorded,
    world: World,
    clock: Rc<Cell<u64>>,
    /// Everything asked of the work's Servers.
    work: Vec<WorkAsk>,
    others: Vec<RuntimeRequest>,
}

impl Desk {
    fn open() -> Desk {
        Desk::at(SidebarRowDensity::Detailed)
    }

    fn at(density: SidebarRowDensity) -> Desk {
        Desk::posed(move |window| pose_pull_requests(window, density))
    }

    fn posed(pose: impl FnOnce(&mut Window) -> World + 'static) -> Desk {
        let opened = Opening::new().open();
        let mut rt = opened.rt;
        let replies = running(&mut rt);
        opens_at_home(&mut rt);
        let clock = Rc::new(Cell::new(NOW));
        let at = Rc::clone(&clock);
        let world = Rc::new(Cell::new(None));
        let posed = Rc::clone(&world);
        rt.update(move |window, _| {
            window.session_clock = SessionClock::at(at);
            posed.set(Some(pose(window)));
        });
        let mut desk = Desk {
            rt,
            replies,
            recorded: opened.recorded,
            world: world.take().expect("it was posed"),
            clock,
            work: Vec::new(),
            others: Vec::new(),
        };
        desk.settle();
        desk.work.clear();
        desk.others.clear();
        desk
    }

    /// One whose branch has no pull request, the git actions open on all three steps and its words written.
    fn acting() -> Desk {
        let mut desk = Desk::open();
        desk.world.branch = None;
        desk.command(SemanticCommandId::GitCommitPushPullRequest);
        assert!(desk.shows(actions::DIALOG_KEY));
        desk
    }

    /// Has the open Session link `pull_requests`, and its issue where `issue`, as its own stream says.
    fn links(&mut self, pull_requests: Vec<shaman_protocol::SessionPullRequestLink>, issue: bool) {
        let issues = if issue {
            vec![issue_link(SessionTimestamp(NOW))]
        } else {
            Vec::new()
        };
        self.rt.update(move |window, _| {
            let snapshot = window.model.open().snapshot().expect("it is open").clone();
            crate::fixtures::pr::open(window, snapshot, pull_requests, issues);
        });
        self.settle();
    }

    /// Answers what the window asks, until it asks nothing it is answered.
    fn settle(&mut self) {
        self.rt.frame(0.0);
        for _ in 0..20 {
            let asks = self.gather();
            let mut answered = false;
            for ask in asks {
                if let Some(result) = self.world.answer(&ask) {
                    self.answer(&ask, result);
                    answered = true;
                }
            }
            if !answered {
                break;
            }
        }
        for _ in 0..2 {
            self.rt.frame(0.5);
        }
    }

    fn gather(&mut self) -> Vec<WorkAsk> {
        let mut asks = Vec::new();
        for ask in asked(&mut self.replies) {
            match ask {
                Ask::Runtime(RuntimeRequest::Work(ask)) => asks.push(*ask),
                Ask::Runtime(other) => self.others.push(other),
                _ => {}
            }
        }
        self.work.extend(asks.iter().cloned());
        asks
    }

    fn answer(&mut self, ask: &WorkAsk, result: Result<WorkResponse, WorkFailure>) {
        hand(
            &mut self.rt,
            RuntimeEvent::Work(Box::new(WorkAnswer { id: ask.id, result })),
        );
    }

    /// Time goes on by `by` milliseconds.
    fn wait(&mut self, by: u64) {
        self.clock.set(self.clock.get() + by);
        self.rt.frame(by.min(1_000) as f64 / 1000.0);
        self.settle();
    }

    fn command(&mut self, id: SemanticCommandId) {
        self.rt.update(move |window, tx| {
            window.run_command(id, tx);
        });
        self.settle();
    }

    fn press(&mut self, key: &str) {
        assert!(self.shows(key), "{key:?} is drawn to be pressed");
        let shown = key.to_owned();
        self.rt.update(move |_, tx| tx.scroll_into_view(shown));
        for _ in 0..2 {
            self.rt.frame(0.5);
        }
        press(&mut self.rt, key);
        self.settle();
    }

    fn key(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        self.settle();
    }

    /// The chord that carries a dialog out on this platform.
    fn send(&mut self) {
        let mac = Platform::current() == Platform::Mac;
        self.rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                cmd: mac,
                ctrl: !mac,
                ..Mods::default()
            },
        });
        self.settle();
    }

    fn write(&mut self, words: &str) {
        for character in words.chars() {
            self.rt.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Mods::default(),
            });
            self.rt.frame(0.0);
        }
        self.settle();
    }

    fn shows(&self, key: &str) -> bool {
        find(&self.rt, key).is_some()
    }

    fn text(&self, key: &str) -> String {
        text_of(&self.rt, key)
    }

    /// Everything said within `key`, a line apart.
    fn said(&self, key: &str) -> String {
        within(&self.rt, key)
            .into_iter()
            .filter_map(|element| element.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn label(&self, key: &str) -> String {
        element(&self.rt, key).label.unwrap_or_default()
    }

    /// Whether what is keyed `key` cannot be pressed, as a screen reader is told.
    fn dimmed(&self, key: &str) -> bool {
        let tree = self.rt.accessibility_json();
        let node = a11y_node(&tree, key).unwrap_or_else(|| panic!("no {key:?} to be told of"));
        crate::testing::a11y_states(node).contains(&"disabled")
    }

    fn focused(&self) -> String {
        self.rt
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .map(|element| element.path)
            .unwrap_or_default()
    }

    fn resize(&mut self, width: f32, height: f32) {
        self.rt.set_viewport((width, height), 2.0);
        self.settle();
        self.settle();
    }

    /// The last ask `of` makes something of.
    fn last<T>(&self, of: impl Fn(&WorkRequest) -> Option<T>) -> T {
        self.work
            .iter()
            .rev()
            .find_map(|ask| of(&ask.request))
            .expect("it was asked")
    }

    /// What was asked to be begun, each in turn.
    fn begun(&self) -> Vec<StackedGitActionRequest> {
        self.work
            .iter()
            .filter_map(|ask| match &ask.request {
                WorkRequest::BeginAction(request) => Some((**request).clone()),
                _ => None,
            })
            .collect()
    }

    /// Says `heard` of the action followed, in turn after what was said of it before.
    fn hear(&mut self, from: u64, heard: Vec<Heard>) {
        let followed = self
            .work
            .iter()
            .rev()
            .find(|ask| matches!(ask.request, WorkRequest::FollowAction { .. }))
            .expect("what began is followed")
            .clone();
        for (at, heard) in heard.into_iter().enumerate() {
            self.answer(
                &followed,
                Ok(crate::fixtures::pr::event(from + at as u64, heard)),
            );
        }
        self.settle();
    }
}

fn card(number: u64, what: &str) -> String {
    links::pull_request_key(&named(number), what)
}

fn row_of(desk: &Desk, place: usize) -> String {
    let rows = desk
        .rt
        .elements()
        .into_iter()
        .filter_map(|element| element.key)
        .filter(|key| key.starts_with("session-") && key.len() == "session-".len() + 36)
        .collect::<Vec<_>>();
    rows[place].clone()
}

// ---- The Sidebar ----

#[test]
fn a_monitoring_row_of_two_lines_keeps_its_branch_and_lets_its_workspace_go() {
    let mut desk = Desk::at(SidebarRowDensity::Balanced);
    let (open, quiet) = (row_of(&desk, 0), row_of(&desk, 1));
    assert!(!desk.shows(&format!("{open}-place")));
    assert!(desk.shows(&format!("{quiet}-place")), "where it has room");
    let least = |desk: &Desk, row: &str, chars: f32| {
        let branch = rect(&desk.rt, &format!("{row}-checkout"));
        // Its glyph aside, and at no less than five points a character.
        assert!(branch.w - 15.0 >= chars * 5.0, "{branch:?}");
        let slot = rect(&desk.rt, &format!("{row}-slot"));
        assert!(branch.right() <= slot.x, "{branch:?} {slot:?}");
    };
    least(&desk, &open, 8.0);
    assert!(desk.shows(&format!("{open}-badge-watch")));
    // Narrower still, the badge gives up its marks before the branch its characters.
    desk.rt.update(|window, _| {
        window.panes.sidebar.set_width(255.0);
    });
    desk.settle();
    least(&desk, &open, 8.0);
    assert!(!desk.shows(&format!("{open}-badge-watch")));
    assert_eq!(desk.text(&format!("{open}-badge-number")), "#142");
}

#[test]
fn a_row_of_three_lines_says_its_pull_request_its_checks_and_its_watch_beside_the_branch() {
    let desk = Desk::open();
    let open = row_of(&desk, 0);
    assert_eq!(desk.text(&format!("{open}-badge-number")), "#142");
    assert_eq!(
        desk.label(&format!("{open}-badge-checks")),
        "checks running"
    );
    assert_eq!(
        desk.label(&format!("{open}-badge-watch")),
        "Watching until checks, holding"
    );
    let (branch, badge) = (
        rect(&desk.rt, &format!("{open}-checkout")),
        rect(&desk.rt, &format!("{open}-badge")),
    );
    assert!(branch.right() <= badge.x && (branch.y - badge.y).abs() < 4.0);
    let quiet = row_of(&desk, 1);
    assert_eq!(
        desk.label(&format!("{quiet}-badge-watch")),
        "Watching until merged, quiet"
    );
    let closed = row_of(&desk, 3);
    assert_eq!(desk.text(&format!("{closed}-badge-number")), "#88");
    assert!(
        !desk.shows(&format!("{closed}-badge-checks")),
        "the checks of one closed matter no more"
    );
    assert!(!desk.shows(&format!("{}-badge", row_of(&desk, 4))));
    let tree = desk.rt.accessibility_json();
    let node = a11y_node(&tree, &open).expect("the row");
    assert_eq!(
        node["description"].as_str(),
        Some("Pull request #142, open, checks running, watching until checks, holding")
    );
}

#[test]
fn a_branch_with_no_pull_request_says_how_many_commits_nobody_else_has() {
    let mut desk = Desk::open();
    let open = row_of(&desk, 0);
    desk.world.tree.ahead_count = 3;
    desk.links(Vec::new(), false);
    desk.rt.update(|window, _| {
        let mut items = Vec::new();
        for listed in window
            .model
            .sidebar()
            .listing()
            .sessions_for(&shaman_protocol::Outlook::Local)
        {
            let mut summary = listed.readable().expect("it is readable").clone();
            summary.linked_pull_requests.clear();
            items.push(shaman_protocol::SessionListItem::Readable(Box::new(
                summary,
            )));
        }
        crate::fixtures::listing(window, items);
        let place = window.model.workplace().expect("it is in a Worktree");
        window.model.work_mut().read_tree(&place.at, place.root);
    });
    desk.settle();
    assert_eq!(desk.text(&format!("{open}-badge")), "↑3");
    assert_eq!(desk.label(&format!("{open}-badge")), "3 commits not pushed");
}

#[test]
fn a_row_of_two_lines_says_it_with_no_box_on_the_second() {
    let desk = Desk::at(SidebarRowDensity::Balanced);
    let quiet = row_of(&desk, 1);
    assert_eq!(desk.text(&format!("{quiet}-badge-number")), "#150");
    for part in ["checks", "watch"] {
        assert!(desk.shows(&format!("{quiet}-badge-{part}")), "{part}");
    }
    let badge = element(&desk.rt, &format!("{quiet}-badge"));
    assert_eq!(badge.fill.a, 0.0, "no box");
    let place = rect(&desk.rt, &format!("{quiet}-place"));
    assert!((place.y - badge.rect[1]).abs() < 4.0, "on the second line");
}

#[test]
fn a_row_of_one_line_says_the_least_of_it_and_its_card_the_rest() {
    let mut desk = Desk::at(SidebarRowDensity::Compact);
    let (open, quiet) = (row_of(&desk, 0), row_of(&desk, 1));
    assert!(desk.shows(&format!("{open}-badge-watch")));
    assert!(
        desk.shows(&format!("{quiet}-badge-checks"))
            && !desk.shows(&format!("{quiet}-badge-watch")),
        "a quiet watch is the card's to say"
    );
    let badge = rect(&desk.rt, &format!("{open}-badge"));
    assert!(badge.right() <= rect(&desk.rt, &format!("{open}-slot")).x);

    let (x, y) = desk.rt.find(&quiet).expect("the row");
    desk.rt.pointer_move(x, y);
    desk.settle();
    let said = desk.said("session-card-pull-request");
    for words in [
        "Draft",
        "#150",
        "checks passing",
        "Measure the band in every theme",
        "Watching · quiet (until: merged)",
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
}

#[test]
fn a_settled_row_says_the_number_alone_beside_its_age() {
    for density in [
        SidebarRowDensity::Detailed,
        SidebarRowDensity::Balanced,
        SidebarRowDensity::Compact,
    ] {
        let mut desk = Desk::at(density);
        desk.press("settled-heading");
        // The last row now sits under the pointer, where Unsettle takes the age's place.
        desk.rt.pointer_move(0.0, 0.0);
        desk.settle();
        let settled = row_of(&desk, 5);
        assert_eq!(desk.text(&format!("{settled}-badge-number")), "#97");
        assert!(!desk.shows(&format!("{settled}-badge-checks")));
        assert!(
            rect(&desk.rt, &format!("{settled}-badge")).right()
                <= rect(&desk.rt, &format!("{settled}-slot")).x
        );
    }
}

// ---- The band, and the Aside left as it is ----

#[test]
fn the_aside_holds_nothing_of_it_and_hiding_it_hides_nothing_of_it() {
    let mut desk = Desk::open();
    let held = |desk: &Desk| {
        within(&desk.rt, "aside")
            .into_iter()
            .filter_map(|element| element.key)
            .collect::<Vec<_>>()
    };
    let linking = held(&desk);
    desk.links(Vec::new(), false);
    assert_eq!(held(&desk), linking, "the aside is the same either way");
    desk.links(vec![link(NUMBER, "Steady", SessionTimestamp(NOW))], false);
    desk.press("aside-toggle");
    for key in [band::LINKS_KEY, band::GIT_KEY] {
        assert!(desk.shows(key), "{key}");
    }
    let header = rect(&desk.rt, "band-header");
    let order = [
        band::LINKS_KEY,
        band::GIT_KEY,
        crate::palette::PALETTE_BUTTON_KEY,
        "aside-toggle",
    ];
    let mut before = header.right();
    for key in order {
        let at = rect(&desk.rt, key);
        assert!(before <= at.x, "{key} stands after what is before it");
        before = at.right();
    }
}

#[test]
fn the_band_says_what_the_session_links_only_where_it_links_anything() {
    let mut desk = Desk::open();
    assert_eq!(desk.text("band-links-number"), "#142");
    assert_eq!(desk.text("band-links-until"), "checks");
    assert_eq!(desk.text("band-links-more"), "+3");
    assert_eq!(
        desk.label(band::LINKS_KEY),
        "Pull request #142, open, checks running, watching until checks, holding, and 3 more"
    );
    desk.links(Vec::new(), true);
    assert_eq!(desk.text("band-links-number"), "#128");
    assert!(!desk.shows("band-links-more"));
    assert_eq!(desk.label(band::LINKS_KEY), "Issue #128");
    desk.links(Vec::new(), false);
    assert!(!desk.shows(band::LINKS_KEY));

    // What links something to it is in the menu beside, and in the palette.
    desk.press(band::GIT_MENU_KEY);
    for id in [
        SemanticCommandId::GitCommitPushPullRequest,
        SemanticCommandId::GitCommitPush,
        SemanticCommandId::GitCommit,
        SemanticCommandId::GitPush,
        SemanticCommandId::GitPullRequest,
        SemanticCommandId::LinkAdd,
        SemanticCommandId::PullRequestCheckout,
    ] {
        assert!(desk.shows(&band::entry_key(id)), "{id:?}");
        assert!(
            desk.rt
                .state
                .command_palette_rows()
                .iter()
                .any(|row| matches!(
                    row,
                    shaman_client_model::palette::PaletteRow::Command(command)
                        if command.id == id && !command.is_dimmed()
                )),
            "{id:?} in the palette"
        );
    }
    desk.press(&band::entry_key(SemanticCommandId::LinkAdd));
    assert!(desk.shows(links::REFERENCE_KEY) && !desk.rt.state.pr.menu_open);
    assert!(desk.focused().contains(links::REFERENCE_KEY));
    // Asked for with no list behind it, it is stepped back to no list.
    desk.key(Key::Escape);
    assert!(!desk.rt.state.work_open());
    assert!(desk.focused().contains("composer"), "{}", desk.focused());
}

#[test]
fn the_git_button_says_what_the_branch_most_wants_and_gives_up_its_words_before_the_title_does() {
    let mut desk = Desk::open();
    assert_eq!(desk.text("band-git-words"), "Commit & push");
    for (changed, ahead, open, says) in [
        (true, 0, false, "Commit, push & PR"),
        (false, 2, true, "Push"),
        (false, 0, false, "Create PR"),
        (false, 0, true, "Git actions"),
    ] {
        let now = SessionTimestamp(desk.world.now.0 + 1);
        desk.world.now = now;
        desk.world.tree.unstaged = if changed {
            crate::fixtures::pr::changed(&["src/menu.rs"])
        } else {
            Vec::new()
        };
        desk.world.tree.untracked.clear();
        desk.world.tree.ahead_count = ahead;
        desk.world.branch = open.then(|| crate::fixtures::pr::snapshot("Steady", now));
        desk.command(SemanticCommandId::GitActionsToggle);
        desk.key(Key::Escape);
        assert_eq!(desk.text("band-git-words"), says);
    }
}

/// A window laid out for `platform` at each of `widths`, whose band says what it has room for: the Title is cut before the workspace goes, that before the git button's words, and all of them before the branch is cut past
/// telling, whatever the window's own controls and the Sidebar leave.
fn the_band_gives_way_in_order(platform: Platform, widths: impl IntoIterator<Item = u16>) {
    let mut desk = Desk::open();
    desk.rt.update(move |window, _| window.platform = platform);
    let kit = &crate::theme::tests::neutral_kit();
    let branch = super::parts::least_branch("steady-menu (worktree)", kit.ty.small);
    let (mut said, mut words) = (false, false);
    for width in widths {
        // Drawn, measured, and drawn by what was measured.
        desk.rt.set_viewport((f32::from(width), 640.0), 2.0);
        for _ in 0..3 {
            desk.rt.frame(0.5);
        }
        let at = format!("{platform:?} at {width}");
        // Read once: asking for each in turn reads the whole window again.
        let drawn = desk
            .rt
            .elements()
            .into_iter()
            .filter(|element| !element.exiting)
            .filter_map(|element| Some((element.key.clone()?, element)))
            .filter(|(key, _)| key.starts_with("band-") || key == "aside-toggle")
            .collect::<std::collections::HashMap<_, _>>();
        // Where each begins and ends, from one side to the other.
        let span = |key: &str| {
            let [x, _, width, _] = drawn
                .get(key)
                .unwrap_or_else(|| panic!("{at}: no {key}"))
                .rect;
            (x, x + width)
        };
        let wide = |key: &str| span(key).1 - span(key).0;
        let (header, work, state) = (
            span("band-header"),
            span(band::WORK_KEY),
            span("band-checkout-state"),
        );
        assert!(
            state.1 - state.0 >= branch - 1.0,
            "{at}: {state:?} of {branch}"
        );
        assert!(
            state.1 <= header.1 + 1.0 && header.1 <= work.0,
            "{at}: {state:?} {header:?} {work:?}"
        );
        let controls = platform.controls_at_rest().trailing;
        let end = span("aside-toggle").1;
        assert!(work.1 <= end && end <= f32::from(width) - controls, "{at}");
        // What is reckoned of the work is what is drawn of it.
        let reckoned = {
            let window = &desk.rt.state;
            band::work_width(window, band::Fit::of(window, kit), kit)
        };
        assert!(
            (reckoned - wide(band::WORK_KEY)).abs() < 2.0,
            "{at}: {reckoned} {work:?}"
        );
        let workspace = drawn.contains_key("band-workspace");
        let git = drawn.contains_key("band-git-words");
        assert!(git || !workspace, "{at}: the workspace goes first");
        if git {
            let title = wide("band-title");
            assert!(title >= band::TITLE_LEAST, "{at}: {title}");
        }
        said |= workspace;
        words |= git;
        let button = drawn[band::GIT_ACT_KEY].label.as_deref();
        assert_eq!(button, Some("Commit & push"), "{at}");
    }
    assert!(
        said && words,
        "{platform:?}: there is room for all of it at last"
    );
}

/// Widths from 700 to 1200: one in twenty-five, and every one about where the Sidebar has just room to open, which leaves the
/// band the least.
fn band_widths() -> impl Iterator<Item = u16> {
    (700..=1200).step_by(25).chain(766..=770)
}

#[test]
fn the_band_gives_way_in_order_beside_traffic_lights() {
    the_band_gives_way_in_order(Platform::Mac, band_widths());
}

#[test]
fn the_band_gives_way_in_order_beside_caption_buttons() {
    the_band_gives_way_in_order(Platform::Windows, band_widths());
}

#[test]
fn the_band_gives_way_in_order_beneath_the_systems_frame() {
    the_band_gives_way_in_order(Platform::Linux, band_widths());
}

#[test]
#[ignore = "lays a window out 1,503 times, for some minutes: run where how the band is laid out changes"]
fn the_band_gives_way_in_order_at_every_width() {
    for platform in Platform::ALL {
        the_band_gives_way_in_order(platform, 700..=1200);
    }
}

/// On every platform, whichever the test runs on: each window's own controls leave its band other room, so each is
/// narrowed to a width well within those that have room for the git button's words and not for the workspace.
#[test]
fn a_narrow_band_cuts_the_title_and_lets_go_of_the_workspace_before_the_git_buttons_words() {
    for (platform, narrow) in [
        (Platform::Mac, 720.0),
        // The caption buttons take so much that the Sidebar is open by then.
        (Platform::Windows, 1040.0),
        (Platform::Linux, 660.0),
    ] {
        let mut desk = Desk::open();
        desk.rt.update(move |window, _| window.platform = platform);
        desk.resize(1180.0, 800.0);
        let whole = rect(&desk.rt, "band-title").w;
        let all_said = |desk: &Desk| desk.shows("band-workspace") && desk.shows("band-links-until");
        assert!(all_said(&desk), "{platform:?}");
        desk.resize(narrow, 640.0);
        assert_eq!(desk.text("band-git-words"), "Commit & push", "{platform:?}");
        assert!(
            !desk.shows("band-workspace"),
            "{platform:?}: rather than a letter of it"
        );
        let title = rect(&desk.rt, "band-title").w;
        assert!(
            title < whole && title >= band::TITLE_LEAST,
            "{platform:?}: {title} of {whole}"
        );
        desk.resize(520.0, 640.0);
        assert!(
            !desk.shows("band-git-words") && desk.shows(band::GIT_ACT_KEY),
            "{platform:?}"
        );
        let button = element(&desk.rt, band::GIT_ACT_KEY);
        assert_eq!(
            button.label.as_deref(),
            Some("Commit & push"),
            "{platform:?}"
        );
        assert!(
            rect(&desk.rt, "band-header").right() <= rect(&desk.rt, band::WORK_KEY).x,
            "{platform:?}: nothing stands over anything"
        );
        // Wide again, all of it is said again.
        desk.resize(1180.0, 800.0);
        assert!(all_said(&desk), "{platform:?}");
    }
}

#[test]
fn a_session_with_nothing_to_say_of_its_work_is_not_fitted_into_what_the_last_one_had() {
    let mut desk = Desk::open();
    desk.resize(520.0, 640.0);
    assert!(!desk.shows("band-workspace"));
    // Turned to one that links nothing and works in no Repository, and widened.
    desk.rt.update(|window, _| {
        let mut snapshot =
            crate::fixtures::snapshot(&crate::fixtures::session(), "Tidy the downloads away");
        snapshot.icon = Some(crate::scenes::ICON.to_owned());
        crate::fixtures::open(window, snapshot);
    });
    desk.settle();
    assert!(!desk.shows(band::LINKS_KEY) && !desk.shows(band::GIT_KEY));
    desk.resize(1180.0, 800.0);
    assert_eq!(desk.text("band-title"), "Tidy the downloads away");
    assert!(desk.shows("band-workspace") && desk.shows("band-icon"));
    // Nor does its place take any room of its own.
    let (work, next) = (
        rect(&desk.rt, band::WORK_KEY),
        rect(&desk.rt, crate::palette::PALETTE_BUTTON_KEY),
    );
    assert!(
        work.w == 0.0 && (next.x - work.right() - 4.0).abs() < 1.0,
        "{work:?} {next:?}"
    );
}

// ---- Links and watches ----

#[test]
fn the_links_drop_beneath_the_band_and_say_which_watch_holds() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    let (pill, popover) = (
        rect(&desk.rt, band::LINKS_KEY),
        rect(&desk.rt, links::POPOVER_KEY),
    );
    assert!(popover.y >= pill.bottom() && (popover.right() - pill.right()).abs() < 1.0);
    assert!(
        desk.said(&card(NUMBER, "standing"))
            .contains("Holding · 4m")
    );
    assert!(
        desk.said(&card(150, "standing"))
            .contains("Quiet · checked within the last 2m")
    );
    let (holding, quiet) = (
        element(&desk.rt, &card(NUMBER, "standing")).fill,
        element(&desk.rt, &card(150, "standing")).fill,
    );
    assert!(holding.a > 0.0 && quiet.a == 0.0);
    assert!(
        !desk.shows(&card(97, "watch-bar")),
        "nothing is left to watch of one merged"
    );
    let facts = desk.said(&links::card_key(&named(150)));
    for words in ["checks passing", "approved", "mergeable"] {
        assert!(facts.contains(words), "{words}: {facts}");
    }
    // The age it says goes on, and a minute wakes the window for it.
    desk.wait(60_000);
    assert!(
        desk.said(&card(NUMBER, "standing"))
            .contains("Holding · 5m")
    );
    desk.key(Key::Escape);
    assert!(!desk.shows(links::POPOVER_KEY));
    assert!(desk.focused().contains("composer"));
}

#[test]
fn a_watch_is_turned_stopped_and_begun_from_its_card() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    let until = |desk: &Desk| {
        desk.last(|request| match request {
            WorkRequest::Watch { request, .. } => {
                Some((request.pull_request.number, request.until))
            }
            _ => None,
        })
    };
    desk.press(&card(NUMBER, "until-checks"));
    assert!(
        !desk
            .work
            .iter()
            .any(|ask| matches!(ask.request, WorkRequest::Watch { .. })),
        "it is watched until that already"
    );
    desk.press(&card(NUMBER, "until-merged"));
    assert_eq!(until(&desk), (NUMBER, Some(PullRequestWatchUntil::Merged)));
    assert_eq!(
        desk.said(links::NOTICE_KEY),
        "Watching #142 until it's merged"
    );
    desk.press(&card(NUMBER, "watch"));
    assert!(matches!(
        desk.work.last().expect("it asked").request,
        WorkRequest::Unwatch { .. }
    ));
    let mut links = desk.world.links.clone();
    links[0].watch = None;
    desk.links(links, false);
    assert!(
        desk.said(&card(NUMBER, "watch-bar"))
            .contains("Not watched")
    );
    desk.press(&card(NUMBER, "watch"));
    assert_eq!(until(&desk), (NUMBER, Some(PullRequestWatchUntil::Checks)));
}

#[test]
fn the_checks_open_by_name_and_are_read_again_only_while_they_are_shown() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    assert!(!desk.shows(&card(NUMBER, "checks-list")));
    desk.press(&card(NUMBER, "checks"));
    let said = desk.said(&card(NUMBER, "checks-list"));
    for words in ["tests (windows)", "failed", "tests (linux)", "running"] {
        assert!(said.contains(words), "{words}: {said}");
    }
    let reads = |desk: &Desk| {
        desk.work
            .iter()
            .filter(|ask| matches!(ask.request, WorkRequest::Checks { .. }))
            .count()
    };
    assert_eq!(reads(&desk), 1);
    desk.wait(16_000);
    assert_eq!(reads(&desk), 2, "one of them still runs");
    desk.key(Key::Escape);
    desk.wait(16_000);
    desk.wait(120_000);
    assert_eq!(reads(&desk), 2, "nobody looks at them");
}

#[test]
fn a_link_is_opened_let_go_of_and_an_issue_turned_to_in_the_browser() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    desk.press(&card(NUMBER, "open"));
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/acme/widgets/pull/142"]
    );
    desk.press(&card(NUMBER, "unlink"));
    assert!(matches!(
        &desk.work.last().expect("it asked").request,
        WorkRequest::UnlinkPullRequest { request, .. } if request.pull_request == named(NUMBER)
    ));
    let issue = issue_link(SessionTimestamp(NOW)).issue;
    desk.press(&links::issue_key(&issue, "open"));
    assert!(!desk.rt.state.work_open() && desk.rt.state.issues_open());
    assert_eq!(
        desk.rt
            .state
            .model
            .issues()
            .selected()
            .map(|at| at.issue.key),
        Some("128".to_owned())
    );
}

#[test]
fn a_links_address_that_is_no_web_page_is_not_opened() {
    let mut desk = Desk::open();
    let mut bad = link(NUMBER, "Steady", SessionTimestamp(NOW));
    bad.url = Some("javascript:alert(1)".to_owned());
    desk.links(vec![bad], false);
    desk.press(band::LINKS_KEY);
    desk.press(&card(NUMBER, "open"));
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/acme/widgets/pull/142"],
        "its own page stands in"
    );
}

#[test]
fn something_more_is_linked_by_its_number_or_its_address() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    desk.press(links::ADD_KEY);
    assert!(!desk.shows(links::POPOVER_KEY), "one stands at a time");
    desk.press(links::LINK_KEY);
    assert!(
        desk.said(links::PROBLEM_KEY)
            .contains("Write which one to link first")
    );
    desk.write("#159");
    assert!(!desk.shows(links::PROBLEM_KEY));
    desk.key(Key::Enter);
    assert_eq!(
        desk.last(|request| match request {
            WorkRequest::LinkPullRequest { request, .. } => Some(request.pull_request.number),
            _ => None,
        }),
        159
    );
    assert!(desk.shows(links::POPOVER_KEY), "what was linked is listed");
    assert_eq!(desk.said(links::NOTICE_KEY), "Linked to this session");
    desk.press(links::ADD_KEY);
    desk.write("https://github.com/acme/widgets/issues/9");
    let tree = desk.rt.accessibility_json();
    let chosen = a11y_node(
        &tree,
        links::kind_key(shaman_client_model::pull_request_work::LinkKind::Issue),
    )
    .expect("the choice");
    assert!(
        crate::testing::a11y_states(chosen).contains(&"checked"),
        "an address says itself which kind it is of: {chosen}"
    );
    desk.key(Key::Escape);
    assert!(desk.shows(links::POPOVER_KEY), "stepped back to the list");
}

// ---- The git actions ----

#[test]
fn the_foot_says_all_of_what_is_begun_and_it_is_begun_as_it_says() {
    let mut desk = Desk::acting();
    let plan = desk.said(actions::PLAN_KEY);
    for words in [
        "Commits 4 files to steady-menu: “fix(menu): keep the scope menu clear of the band”",
        "Pushes it to origin (acme/widgets)",
        "Opens a pull request into main: “Keep the scope menu clear of the band”",
    ] {
        assert!(plan.contains(words), "{words}: {plan}");
    }
    assert_eq!(
        desk.text(actions::TEMPLATE_KEY),
        crate::fixtures::pr::TEMPLATE
    );
    desk.press(actions::DRAFT_KEY);
    desk.press(actions::BASE_KEY);
    desk.write("release");
    let plan = desk.said(actions::PLAN_KEY);
    assert!(
        plan.contains("Opens a draft pull request into release: “Keep"),
        "{plan}"
    );
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    let begun = desk.begun();
    assert_eq!(begun.len(), 1);
    assert_eq!(begun[0].action, GitStackedAction::CommitPushPr);
    assert!(begun[0].draft && !begun[0].feature_branch);
    assert_eq!(begun[0].base_branch.as_deref(), Some("release"));
    assert_eq!(begun[0].file_paths, None);
    assert!(
        begun[0]
            .commit_message
            .as_deref()
            .is_some_and(|message| message.starts_with("fix(menu): keep"))
    );
}

#[test]
fn a_press_too_soon_begins_nothing_says_so_and_leaves_the_plan_whole() {
    let mut desk = Desk::acting();
    let foot = rect(&desk.rt, actions::FOOT_KEY);
    let plan = rect(&desk.rt, actions::PLAN_KEY);
    // The reader has it before them, and presses at once.
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 0);
    assert!(
        desk.said(actions::NOTICE_KEY)
            .starts_with("That was too quick to have been read"),
        "{}",
        desk.said(actions::NOTICE_KEY)
    );
    assert_eq!(
        (
            rect(&desk.rt, actions::FOOT_KEY),
            rect(&desk.rt, actions::PLAN_KEY)
        ),
        (foot, plan),
        "what is said takes room the foot keeps"
    );
    // Once more at once is as soon.
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 0);
    desk.wait(CONFIRMS_AFTER_MS);
    desk.send();
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn a_second_press_where_one_was_begun_stops_nothing() {
    for (width, height) in [(1180.0, 800.0), (420.0, 800.0)] {
        let mut desk = Desk::acting();
        desk.resize(width, height);
        desk.wait(CONFIRMS_AFTER_MS);
        let at = |desk: &Desk, key: &str| {
            let rect = rect(&desk.rt, key);
            assert!(rect.x >= 0.0 && rect.right() <= width, "{key}: {rect:?}");
            rect
        };
        let submit = at(&desk, actions::SUBMIT_KEY);
        desk.press(actions::SUBMIT_KEY);
        assert_eq!(desk.begun().len(), 1);
        for key in [actions::STOP_KEY, "git-hide"] {
            let there = at(&desk, key);
            assert!(
                there.right() <= submit.x || there.x >= submit.right(),
                "{key} at {there:?} where {submit:?} was, {width} wide"
            );
        }
        // The same point once more, as a double press has it.
        let (x, y) = (submit.x + submit.w / 2.0, submit.y + submit.h / 2.0);
        desk.rt.pointer_down(x, y);
        desk.rt.pointer_up(x, y);
        desk.settle();
        assert!(
            !desk
                .work
                .iter()
                .any(|ask| matches!(ask.request, WorkRequest::CancelAction { .. }))
        );
        // Nor where it was tried again from.
        desk.hear(
            1,
            vec![Heard::ActionFailed {
                outcome: Box::new(came_to(None, Some(GitActionPhase::Commit))),
            }],
        );
        assert!(
            desk.shows(actions::DIALOG_KEY),
            "it is not put out of sight"
        );
        let (retry, again) = (at(&desk, actions::RETRY_KEY), at(&desk, actions::AGAIN_KEY));
        desk.wait(CONFIRMS_AFTER_MS);
        desk.press(actions::RETRY_KEY);
        assert_eq!(desk.begun().len(), 2);
        let stop = at(&desk, actions::STOP_KEY);
        assert!(
            stop.right() <= retry.x && stop.right() <= again.x,
            "{stop:?}"
        );
    }
}

/// The overlays that may stand over the dialog of git actions: what each is called, how it is stood there, and how it
/// is put away.
type Over = (
    &'static str,
    fn(&mut Window, &mut rune::Tx),
    fn(&mut Window, &mut rune::Tx),
);

const OVERLAYS: &[Over] = &[
    (
        "the command palette",
        |w, _| w.model.command_palette_mut().open(),
        |w, _| w.close_palette_quietly(),
    ),
    (
        "the settings",
        |w, tx| w.open_settings(tx),
        |w, _| w.settings.close(),
    ),
    (
        "a picker",
        |w, _| w.open_workspace_picker(),
        |w, _| {
            w.close_all_pickers();
        },
    ),
    (
        "a dialog on the session",
        |w, _| {
            w.open_rename_dialog_for_open_session(None);
        },
        |w, _| {
            w.dialogs.close_all();
        },
    ),
    (
        "the restart dialog",
        |w, _| w.open_restart_dialog(),
        |w, _| w.restart.dialog = None,
    ),
    (
        "the reconnect overlay",
        |w, _| w.restart.restarting = true,
        |w, _| w.restart.restarting = false,
    ),
    (
        "the update sheet",
        |w, _| w.update.surface = crate::update::Surface::Sheet,
        |w, _| w.update.surface = crate::update::Surface::Closed,
    ),
    (
        "the dialog filing an issue",
        |w, _| {
            w.open_issues_quietly();
            w.model.issues_mut().open_create(None);
        },
        |w, _| w.close_issues_quietly(),
    ),
    (
        "the onboarding",
        |w, _| {
            let settings = w.model.settings().clone();
            w.onboarding
                .open_fresh(crate::onboarding::OnboardingOpening::Requested, &settings);
        },
        |w, _| w.onboarding.close(),
    ),
    (
        "the scope menu",
        |w, _| w.sidebar.choosing_scope = true,
        |w, _| w.sidebar.choosing_scope = false,
    ),
    (
        "a remote's menu",
        |w, _| {
            w.sidebar.unreachable_menu = Some(crate::sessions::UnreachableRowMenu {
                origin: shaman_protocol::Outlook::Local,
                at: (10.0, 10.0),
            });
        },
        |w, _| w.sidebar.unreachable_menu = None,
    ),
    (
        "the menu of git actions",
        |w, _| w.pr.menu_open = true,
        |w, _| w.pr.menu_open = false,
    ),
    (
        "another window, which has the keys",
        |w, tx| w.focus_changed(false, tx),
        |w, tx| w.focus_changed(true, tx),
    ),
    (
        "a state of the whole window",
        |w, _| {
            w.server = crate::whole_window::ServerStanding::WholeWindow(
                crate::whole_window::WholeWindow::Stopped,
            );
        },
        |w, _| w.server = crate::whole_window::ServerStanding::Attached,
    ),
];

/// Stands `over` the dialog of git actions as it opens, and holds that nothing is begun beneath it.
fn held_back_by(desk: &mut Desk, (name, put, take): Over) {
    desk.rt.update(move |window, tx| {
        put(window, tx);
        window
            .model
            .open_git_actions(Some(GitStackedAction::CommitPushPr));
    });
    desk.settle();
    desk.wait(CONFIRMS_AFTER_MS);
    assert!(!desk.rt.state.git_actions_uncovered(), "under {name}");
    desk.rt
        .update(|window, tx| window.run_work(super::WorkAct::Submit, tx));
    desk.settle();
    assert_eq!(desk.begun().len(), 0, "under {name}");
    desk.rt.update(take);
    desk.settle();
    assert!(desk.rt.state.git_actions_uncovered(), "{name} was put away");
    // It is read from then on, whatever of it was drawn beneath.
    desk.rt
        .update(|window, tx| window.run_work(super::WorkAct::Submit, tx));
    desk.settle();
    assert_eq!(desk.begun().len(), 0, "as {name} is put away");
    assert!(desk.rt.state.pr.seen.is_some(), "seen again after {name}");
}

#[test]
fn nothing_is_begun_that_was_only_ever_shown_beneath_a_dialog() {
    begins_only_uncovered(&OVERLAYS[..OVERLAYS.len() / 2]);
}

#[test]
fn nothing_is_begun_that_was_only_ever_shown_beneath_a_menu_or_out_of_sight() {
    begins_only_uncovered(&OVERLAYS[OVERLAYS.len() / 2..]);
}

fn begins_only_uncovered(overlays: &[Over]) {
    let mut desk = Desk::open();
    desk.world.branch = None;
    for over in overlays {
        held_back_by(&mut desk, *over);
        desk.rt.update(|window, _| window.close_work_quietly());
        desk.settle();
        assert!(desk.rt.state.pr.seen.is_none());
    }
    desk.command(SemanticCommandId::GitCommitPushPullRequest);
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn a_plan_is_shown_to_nobody_off_the_screen_and_is_again_once_the_window_is_back() {
    let mut desk = Desk::open();
    desk.world.branch = None;
    // Another window covers it as the dialog opens, and is there still as it is pressed.
    desk.rt.set_live_visible(false);
    desk.command(SemanticCommandId::GitCommitPushPullRequest);
    for _ in 0..2 {
        desk.wait(CONFIRMS_AFTER_MS);
        assert!(!desk.rt.state.git_actions_uncovered());
        desk.press(actions::SUBMIT_KEY);
        assert_eq!(desk.begun().len(), 0, "nobody was shown it");
    }
    // It is read from when the window is back, whatever of it was drawn beneath the other.
    desk.rt.set_live_visible(true);
    desk.settle();
    assert!(desk.rt.state.git_actions_uncovered());
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 0, "as it comes back");
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn nothing_is_begun_beneath_a_picture() {
    let mut desk = Desk::acting();
    // One the transcript does not hold is let go of as a frame is drawn, so it is asked between two.
    desk.rt.update(|window, _| {
        assert!(window.git_actions_uncovered());
        let session = window
            .model
            .open()
            .reference()
            .expect("one is open")
            .clone();
        window.pictures.viewer = Some(crate::pictures::viewer::PictureViewer {
            session,
            current: shaman_client_model::pictures::PictureSource::PromptAttachment {
                message_id: Default::default(),
                index: 0,
            },
        });
        assert!(!window.git_actions_uncovered());
    });
}

#[test]
fn nothing_is_begun_beneath_the_diff_sheet() {
    let mut desk = Desk::posed(|window| {
        crate::scenes::worked_edit(window);
        let worked = window.model.open().snapshot().expect("it is open").clone();
        let world = pose_pull_requests(window, SidebarRowDensity::Detailed);
        let mut snapshot = window.model.open().snapshot().expect("it is open").clone();
        snapshot.turns = worked.turns;
        snapshot.activities = worked.activities;
        crate::fixtures::pr::open(window, snapshot, world.links.clone(), Vec::new());
        world
    });
    desk.world.branch = None;
    held_back_by(
        &mut desk,
        (
            "the diff sheet",
            |w, _| {
                let edit = w
                    .model
                    .open()
                    .snapshot()
                    .expect("it is open")
                    .activities
                    .iter()
                    .map(|activity| activity.id())
                    .collect::<Vec<_>>();
                for activity in edit {
                    if w.model.diff_sheet().is_none() {
                        w.open_diff_sheet(activity);
                    }
                }
                assert!(w.model.diff_sheet().is_some());
            },
            |w, _| w.close_diff_sheet(),
        ),
    );
}

#[test]
fn every_file_to_be_committed_is_read_however_many_there_are_and_may_be_left_out() {
    let mut desk = Desk::open();
    desk.world.branch = None;
    let paths = (0..1_200)
        .map(|at| format!("src/generated/part_{at:04}.rs"))
        .collect::<Vec<_>>();
    desk.world.tree.unstaged =
        crate::fixtures::pr::changed(&paths.iter().map(String::as_str).collect::<Vec<_>>());
    // Two drawn alike, each a file of its own.
    desk.world.tree.untracked = vec!["zz\u{1b}[31m.rs".to_owned(), "zz\u{7}.rs".to_owned()];
    desk.command(SemanticCommandId::GitCommitPushPullRequest);
    assert!(desk.said(actions::PLAN_KEY).contains("Commits 1202 files"));
    let drawn = |desk: &Desk| {
        within(&desk.rt, actions::FILES_KEY)
            .into_iter()
            .filter(|element| {
                element
                    .key
                    .as_ref()
                    .is_some_and(|key| key.starts_with("git-file-"))
            })
            .count()
    };
    assert!((1..100).contains(&drawn(&desk)), "only those in view");
    let to_the_end = |desk: &mut Desk| {
        for _ in 0..40 {
            let list = rect(&desk.rt, actions::FILES_KEY);
            desk.rt
                .wheel(list.x + 40.0, list.y + list.h / 2.0, -4_000.0);
            desk.rt.frame(0.2);
        }
        desk.settle();
    };
    to_the_end(&mut desk);
    assert!(desk.said(actions::FILES_KEY).contains("part_1199.rs"));
    desk.press(actions::CHOSEN_FILES_KEY);
    to_the_end(&mut desk);
    desk.press(&actions::file_key("src/generated/part_1199.rs"));
    assert!(desk.said(actions::PLAN_KEY).contains("Commits 1201 files"));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    let chosen = desk.begun()[0]
        .file_paths
        .clone()
        .expect("only those chosen");
    assert_eq!(chosen.len(), 1_201);
    assert!(!chosen.iter().any(|path| path.contains("part_1199")));
}

#[test]
fn no_file_is_taken_for_the_line_of_another() {
    let mut desk = Desk::open();
    desk.world.branch = None;
    desk.world.tree.unstaged = crate::fixtures::pr::changed(&["a", "a-line", "s-all"]);
    desk.world.tree.untracked.clear();
    desk.command(SemanticCommandId::GitCommitPushPullRequest);
    desk.press(actions::CHOSEN_FILES_KEY);
    let mut keys = within(&desk.rt, actions::DIALOG_KEY)
        .into_iter()
        .filter_map(|element| element.key)
        .filter(|key| key.starts_with("git-"))
        .collect::<Vec<_>>();
    let all = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), all, "each key is one thing's alone");
    desk.press(&actions::file_key("a-line"));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(
        desk.begun()[0].file_paths.as_deref(),
        Some(["a".to_owned(), "s-all".to_owned()].as_slice())
    );
}

#[test]
fn a_base_is_taken_from_the_branches_known_to_be_there() {
    let mut desk = Desk::acting();
    assert!(desk.shows(&actions::base_key("main")));
    desk.press(&actions::base_key("release/0.9"));
    assert_eq!(desk.rt.state.pr.fields.base.text, "release/0.9");
    assert!(
        desk.said(actions::PLAN_KEY)
            .contains("Opens a pull request into release/0.9")
    );
    assert!(
        !desk.shows(&actions::base_key("release/0.9")),
        "it is taken"
    );
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun()[0].base_branch.as_deref(), Some("release/0.9"));
}

#[test]
fn the_git_actions_own_command_shuts_what_it_opened() {
    let mut desk = Desk::open();
    desk.command(SemanticCommandId::GitActionsToggle);
    assert!(desk.shows(actions::DIALOG_KEY));
    desk.command(SemanticCommandId::GitActionsToggle);
    assert!(!desk.shows(actions::DIALOG_KEY));
}

#[test]
fn what_moved_since_it_was_shown_is_shown_again_before_it_is_begun() {
    let mut desk = Desk::acting();
    desk.wait(CONFIRMS_AFTER_MS);
    desk.world.tree.untracked.push("secrets.env".to_owned());
    desk.rt.update(|window, _| {
        let place = window.model.workplace().expect("it is in a Worktree");
        window.model.work_mut().read_tree(&place.at, place.root);
    });
    desk.settle();
    assert!(desk.said(actions::PLAN_KEY).contains("Commits 5 files"));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 0);
    assert!(
        desk.said(actions::NOTICE_KEY)
            .starts_with("What's here has changed since it was shown"),
        "{}",
        desk.said(actions::NOTICE_KEY)
    );
    // Looked over, it is begun: the plan was told of again after that refusal, with nothing drawn anew.
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn a_window_too_small_for_the_plan_says_so_and_begins_nothing_until_it_is_larger() {
    let mut desk = Desk::acting();
    desk.resize(900.0, 260.0);
    assert!(desk.shows(actions::TOO_SMALL_KEY));
    assert!(!desk.shows(actions::SUBMIT_KEY) && !desk.shows(actions::PLAN_KEY));
    let said = rect(&desk.rt, actions::TOO_SMALL_KEY);
    assert!(said.y >= 0.0 && said.bottom() <= 260.0, "{said:?}");
    // What was shown whole before does not stand for what cannot be read now.
    desk.wait(CONFIRMS_AFTER_MS);
    desk.send();
    assert_eq!(desk.begun().len(), 0);
    desk.resize(900.0, 700.0);
    assert!(!desk.shows(actions::TOO_SMALL_KEY) && desk.shows(actions::PLAN_KEY));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn one_opened_in_a_window_too_small_for_it_is_never_begun_by_its_chord() {
    let mut desk = Desk::open();
    desk.world.branch = None;
    desk.resize(900.0, 260.0);
    desk.command(SemanticCommandId::GitCommitPushPullRequest);
    for _ in 0..3 {
        desk.wait(CONFIRMS_AFTER_MS);
        desk.send();
    }
    assert_eq!(desk.begun().len(), 0);
    assert!(desk.shows(actions::TOO_SMALL_KEY));
}

#[test]
fn another_session_working_there_refuses_a_commit_by_name_and_no_push() {
    let mut desk =
        Desk::posed(|window| pose_work(window, SidebarRowDensity::Detailed, Work::Beside));
    desk.command(SemanticCommandId::GitCommitPush);
    assert!(
        desk.said(actions::REFUSAL_KEY)
            .contains("“Port the keymap to chords” is working in this worktree")
    );
    assert!(desk.dimmed(actions::SUBMIT_KEY) && !desk.shows(actions::PLAN_KEY));
    desk.press(&actions::action_key(GitStackedAction::Push));
    assert!(!desk.shows(actions::REFUSAL_KEY));
    assert!(!desk.dimmed(actions::SUBMIT_KEY));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun()[0].action, GitStackedAction::Push);
}

#[test]
fn only_the_files_chosen_are_committed_and_a_branch_made_for_them() {
    let mut desk = Desk::acting();
    assert_eq!(desk.text(actions::ALL_FILES_KEY), "All changes (4)");
    desk.press(actions::CHOSEN_FILES_KEY);
    assert_eq!(desk.text(actions::CHOSEN_FILES_KEY), "Selected (4/4)");
    desk.press(&actions::file_key("src/window.rs"));
    desk.press(&actions::file_key("tests/menu.rs"));
    assert_eq!(desk.text(actions::CHOSEN_FILES_KEY), "Selected (2/4)");
    desk.press(actions::BRANCH_KEY);
    let plan = desk.said(actions::PLAN_KEY);
    assert!(
        plan.contains("Commits 2 files to a new branch, named as it runs"),
        "{plan}"
    );
    assert!(desk.said(actions::PHASES_KEY).starts_with("Branch"));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    let begun = &desk.begun()[0];
    assert!(begun.feature_branch);
    assert_eq!(
        begun.file_paths.as_deref(),
        Some(&["src/band.rs".to_owned(), "src/menu.rs".to_owned()][..])
    );
}

#[test]
fn words_no_agent_wrote_say_so_quietly_and_those_a_reader_wrote_are_kept() {
    let mut desk = Desk::open();
    desk.world.branch = None;
    desk.world.fallback = Some("the agent took too long".to_owned());
    desk.command(SemanticCommandId::GitCommit);
    assert_eq!(
        desk.said("git-message-note"),
        "This says only what Git does of the change: the agent took too long"
    );
    assert!(!desk.dimmed(actions::SUBMIT_KEY), "it stops nothing");
    desk.press(actions::MESSAGE_KEY);
    desk.write("WIP ");
    assert!(desk.said(actions::DIALOG_KEY).contains("(yours)"));
    desk.press(actions::again_key(false));
    assert!(
        desk.said(actions::NOTICE_KEY)
            .starts_with("Kept the message you wrote"),
        "{}",
        desk.said(actions::NOTICE_KEY)
    );
    // What was written stands through the dialog's closing.
    desk.key(Key::Escape);
    assert!(!desk.shows(actions::DIALOG_KEY));
    desk.command(SemanticCommandId::GitCommit);
    assert!(desk.rt.state.pr.fields.message.text.contains("WIP "));
}

fn wrote(text: &str) -> Heard {
    Heard::HookOutput {
        stream: GitHookStream::Stdout,
        text: text.to_owned(),
    }
}

fn committed(index_problem: Option<&str>) -> Option<GitCommitOutcome> {
    Some(GitCommitOutcome {
        sha: "9a4f1c2d".to_owned(),
        subject: "fix(menu): keep it clear".to_owned(),
        copy: None,
        index_problem: index_problem.map(str::to_owned),
    })
}

fn came_to(commit: Option<GitCommitOutcome>, failed: Option<GitActionPhase>) -> GitActionOutcome {
    GitActionOutcome {
        branch: None,
        commit,
        push: None,
        pr: None,
        failed_phase: failed,
        error: failed.map(|_| {
            GitActionError::new(
                GitActionErrorKind::HookFailed,
                "the pre-push hook failed with code 1",
            )
        }),
    }
}

/// One begun, its commit made and its push under way.
fn pushing() -> Desk {
    let mut desk = Desk::acting();
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    desk.hear(
        1,
        vec![
            Heard::PhaseStarted {
                phase: GitActionPhase::Commit,
            },
            wrote("\u{1b}[31mlinting\u{1b}[0m the menu"),
            Heard::PhaseStarted {
                phase: GitActionPhase::Push,
            },
        ],
    );
    desk
}

fn phase(desk: &Desk, phase: GitActionPhase) -> String {
    desk.label(&format!("git-phase-{phase:?}"))
}

#[test]
fn an_action_says_its_phases_and_its_hooks_words_and_goes_on_hidden() {
    let mut desk = pushing();
    assert_eq!(phase(&desk, GitActionPhase::Commit), "Commit, done");
    assert_eq!(phase(&desk, GitActionPhase::Push), "Push, running");
    assert_eq!(phase(&desk, GitActionPhase::Pr), "Create PR, waiting");
    let output = desk.said(actions::OUTPUT_KEY);
    assert!(
        output.contains("linting the menu") && !output.contains('\u{1b}'),
        "{output:?}"
    );
    // Closing it leaves it running, as the band goes on saying.
    desk.key(Key::Escape);
    assert!(!desk.shows(actions::DIALOG_KEY));
    assert!(
        !desk
            .work
            .iter()
            .any(|ask| matches!(ask.request, WorkRequest::CancelAction { .. }))
    );
    assert_eq!(desk.text("band-git-words"), "Push…");
    desk.press(band::GIT_ACT_KEY);
    assert!(desk.shows(actions::OUTPUT_KEY));
    desk.press(actions::STOP_KEY);
    assert!(matches!(
        desk.work.last().expect("it asked").request,
        WorkRequest::CancelAction { .. }
    ));
    assert!(desk.dimmed(actions::STOP_KEY));
}

#[test]
fn one_that_stopped_is_tried_again_from_there_with_what_it_did_left_alone() {
    let mut desk = pushing();
    // The commit is made, so nothing is changed any more.
    desk.world.tree.unstaged.clear();
    desk.world.tree.untracked.clear();
    desk.world.tree.ahead_count = 1;
    desk.hear(
        4,
        vec![Heard::ActionFailed {
            outcome: Box::new(came_to(
                committed(Some(
                    "what you had staged could not be put back — run `git reset`",
                )),
                Some(GitActionPhase::Push),
            )),
        }],
    );
    assert_eq!(
        desk.said(actions::ERROR_KEY),
        "The pre-push hook failed with code 1"
    );
    let outcome = desk.said(actions::OUTCOME_KEY);
    assert!(
        outcome.contains("Committed 9a4f1c2") && outcome.contains("run `git reset`"),
        "{outcome}"
    );
    assert!(
        !desk.shows(actions::MESSAGE_KEY) && desk.shows(actions::TITLE_KEY),
        "only words still to be used are there to put right"
    );
    assert_eq!(desk.text(actions::RETRY_KEY), "Retry from Push");
    let plan = desk.said(actions::PLAN_KEY);
    assert!(
        plan.contains("Pushes steady-menu to origin (acme/widgets), where it isn't there already")
            && plan.contains("Opens a pull request into main"),
        "{plan}"
    );
    // Its base may be put right before that too, which is shown again.
    desk.press(actions::BASE_KEY);
    desk.write("release");
    assert!(
        desk.said(actions::PLAN_KEY)
            .contains("Opens a pull request into release")
    );
    desk.press(actions::RETRY_KEY);
    assert_eq!(desk.begun().len(), 1, "too soon after it was shown");
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::RETRY_KEY);
    let begun = desk.begun();
    assert_eq!(begun.len(), 2);
    assert_eq!(begun[1].action, GitStackedAction::CreatePr);
    assert_eq!(begun[1].commit_message, None, "nothing is committed twice");
    assert_eq!(begun[1].base_branch.as_deref(), Some("release"));
}

#[test]
fn one_that_stopped_before_its_commit_lists_the_files_it_would_still_commit() {
    let mut desk = Desk::acting();
    desk.press(actions::CHOSEN_FILES_KEY);
    desk.press(&actions::file_key("tests/menu.rs"));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    desk.hear(
        1,
        vec![
            Heard::PhaseStarted {
                phase: GitActionPhase::Commit,
            },
            Heard::ActionFailed {
                outcome: Box::new(came_to(None, Some(GitActionPhase::Commit))),
            },
        ],
    );
    assert_eq!(desk.text(actions::RETRY_KEY), "Retry from Commit");
    assert!(desk.shows(actions::MESSAGE_KEY));
    let files = desk.said(actions::FILES_KEY);
    assert!(
        files.contains("src/band.rs") && !files.contains("tests/menu.rs"),
        "{files}"
    );
    assert!(desk.said(actions::PLAN_KEY).contains("Commits 3 files"));
}

#[test]
fn words_longer_than_anybody_reads_leave_the_foot_its_room_and_say_where_the_rest_is() {
    let mut desk = Desk::acting();
    let title = "wobble ".repeat(400);
    desk.rt.update(move |window, _| {
        crate::pickers::sync_edit(&mut window.pr.fields.title, &title);
        window
            .work_field_edited(shaman_client_model::pull_request_work::WorkField::PullRequestTitle);
    });
    desk.settle();
    let plan = desk.said(actions::PLAN_KEY);
    assert!(plan.contains("… (the rest of it is above)"), "{plan}");
    assert!(!desk.shows(actions::TOO_SMALL_KEY));
    desk.wait(CONFIRMS_AFTER_MS);
    desk.press(actions::SUBMIT_KEY);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn what_became_of_one_nobody_heard_the_end_of_is_asked_again_with_no_plan_to_show() {
    let mut desk = pushing();
    let followed = desk
        .work
        .iter()
        .rev()
        .find(|ask| matches!(ask.request, WorkRequest::FollowAction { .. }))
        .unwrap()
        .clone();
    desk.answer(
        &followed,
        Err(WorkFailure {
            unanswered: true,
            ..WorkFailure::said("the connection was lost")
        }),
    );
    desk.settle();
    assert!(!desk.shows(actions::PLAN_KEY));
    assert_eq!(desk.text(actions::RETRY_KEY), "Ask again what became of it");
    assert!(!desk.dimmed(actions::RETRY_KEY));
    let followed = |desk: &Desk| {
        desk.work
            .iter()
            .filter(|ask| matches!(ask.request, WorkRequest::FollowAction { .. }))
            .count()
    };
    let before = followed(&desk);
    desk.press(actions::RETRY_KEY);
    assert_eq!(followed(&desk), before + 1);
    assert_eq!(desk.begun().len(), 1);
}

#[test]
fn the_pull_request_it_opened_is_a_press_away() {
    let mut desk = pushing();
    desk.hear(
        4,
        vec![Heard::ActionFinished {
            outcome: Box::new(GitActionOutcome {
                pr: Some(shaman_protocol::GitPullRequestOutcome {
                    pull_request: named(170),
                    url: named(170).page(),
                    title: "Keep it clear".to_owned(),
                    base_branch: "main".to_owned(),
                    is_draft: false,
                    already_open: false,
                    linked: true,
                    copy: None,
                }),
                ..came_to(committed(None), None)
            }),
        }],
    );
    assert!(desk.said(actions::OUTCOME_KEY).contains("Opened #170"));
    desk.press(actions::OPEN_KEY);
    assert_eq!(*desk.recorded.opened.borrow(), [named(170).page()]);
    desk.press(actions::DONE_KEY);
    assert!(!desk.rt.state.work_open());
    assert!(desk.focused().contains("composer"));
}

// ---- Checking one out ----

#[test]
fn a_pull_request_is_found_said_to_be_a_forks_and_checked_out_onto_a_clean_landing() {
    let mut desk = Desk::open();
    desk.command(SemanticCommandId::PullRequestCheckout);
    assert!(desk.focused().contains(checkout::REFERENCE_KEY));
    assert_eq!(desk.text(checkout::SUBMIT_KEY), "Find");
    desk.write("#159");
    desk.key(Key::Enter);
    let found = desk.said(checkout::FOUND_KEY);
    for words in [
        "Open",
        "acme/widgets#159",
        "proxy-bypass → main",
        "by @mira-chen",
        "checks passing",
    ] {
        assert!(found.contains(words), "{words}: {found}");
    }
    assert_eq!(
        desk.said(checkout::FORK_KEY),
        "Fork\nFrom mira-chen/widgets · maintainers may push to its branch"
    );
    let into = checkout::destination_key;
    use shaman_client_model::pull_request_work::CheckoutDestination as Into;
    assert!(desk.shows(into(Into::NewWorktree)) && !desk.shows(into(Into::ReuseWorktree)));
    assert!(
        desk.said(into(Into::Local))
            .contains("It has uncommitted changes")
    );
    desk.press(checkout::SUBMIT_KEY);
    assert_eq!(
        desk.last(|request| match request {
            WorkRequest::CheckOut(request) => Some(request.mode),
            _ => None,
        }),
        PullRequestCheckoutMode::Worktree
    );
    // The Landing, standing where it was checked out, with the pull request on it and nothing explained.
    assert!(!desk.rt.state.work_open());
    assert_eq!(desk.text("band-title"), crate::band::NEW_SESSION);
    assert_eq!(desk.text("landing-pull-request-words"), "#159 · checkout");
    let column = rect(&desk.rt, "landing-column");
    let pill = rect(&desk.rt, crate::landing::PULL_REQUEST_KEY);
    let composer = rect(&desk.rt, "composer-box");
    assert!(
        pill.y >= column.y && composer.y - pill.bottom() < 24.0,
        "nothing stands between them"
    );
    assert!(!desk.shows(crate::landing::PULL_REQUEST_NOTE_KEY));
    assert!(desk.focused().contains("composer"));
    let tree = desk.rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, "composer").expect("the composer")["placeholder"].as_str(),
        Some("Work on PR #159: Fix the outbound proxy bypass for self-hosted hosts")
    );
    assert!(desk.others.iter().any(
        |ask| matches!(ask, RuntimeRequest::ResolveWorkspace { request, .. }
            if request.path.ends_with("pr-159-proxy-bypass"))
    ));
    desk.press(crate::landing::DETACH_PULL_REQUEST_KEY);
    assert!(!desk.shows(crate::landing::PULL_REQUEST_KEY));
}

#[test]
fn a_fork_nobody_may_push_to_says_so_and_a_worktree_there_is_is_used_again() {
    let mut desk = Desk::open();
    desk.world.found.as_mut().unwrap().maintainer_can_modify = false;
    desk.world.has_worktree = true;
    desk.rt.update(|window, tx| {
        window.execute_slash_command(
            SemanticCommandId::PullRequestCheckout,
            Some("gh pr checkout 159".to_owned()),
            tx,
        );
    });
    desk.settle();
    assert!(
        desk.said(checkout::FORK_KEY).contains("read-only"),
        "found at once"
    );
    use shaman_client_model::pull_request_work::CheckoutDestination as Into;
    assert!(
        desk.said(checkout::destination_key(Into::ReuseWorktree))
            .contains("Reuse its worktree")
    );
    desk.press(checkout::SUBMIT_KEY);
    assert!(
        desk.said(crate::landing::PULL_REQUEST_NOTE_KEY)
            .contains("Read-only")
    );
}

#[test]
fn one_that_is_not_found_says_why_and_may_be_written_again() {
    let mut desk = Desk::open();
    desk.world.found = Err(WorkFailure {
        forge: Some(shaman_protocol::ForgeErrorKind::NotConfigured),
        ..WorkFailure::said("not signed in")
    });
    desk.command(SemanticCommandId::PullRequestCheckout);
    desk.write("7");
    desk.key(Key::Enter);
    assert!(desk.shows(checkout::PROBLEM_KEY) && !desk.shows(checkout::FOUND_KEY));
    desk.press(&format!("{}-act", checkout::PROBLEM_KEY));
    assert!(!desk.rt.state.work_open() && desk.rt.state.settings.is_open());
}

#[test]
fn the_worktree_selector_checks_one_out_beneath_the_new_worktree() {
    let mut desk = Desk::open();
    desk.rt.update(|window, _| {
        window.leave_session();
        crate::fixtures::landing_in_repository(window);
        window.open_worktree_picker();
        let workspace = crate::fixtures::workspace();
        window
            .model
            .worktree_picker_mut()
            .load(crate::fixtures::in_a_repository(
                &workspace, &workspace, "main",
            ));
    });
    desk.settle();
    let (new, row) = (
        rect(&desk.rt, "worktree-picker-new"),
        rect(&desk.rt, "worktree-picker-pull-request"),
    );
    assert!(new.bottom() <= row.y && row.y - new.bottom() < 8.0);
    assert_eq!(
        desk.text("worktree-picker-pull-request-label"),
        "Checkout pull request…"
    );
    desk.press("worktree-picker-pull-request");
    assert!(desk.shows(checkout::DIALOG_KEY) && !desk.shows("worktree-picker-dialog"));
    assert!(desk.focused().contains(checkout::REFERENCE_KEY));
}

// ---- Coming and going ----

#[test]
fn watching_by_its_command_says_what_it_takes_and_keeps_a_draft_it_refused() {
    let mut desk = Desk::open();
    desk.rt.update(|window, tx| {
        window.execute_slash_command(
            SemanticCommandId::PullRequestWatch,
            Some("merged".to_owned()),
            tx,
        );
    });
    desk.settle();
    assert_eq!(
        desk.last(|request| match request {
            WorkRequest::Watch { request, .. } => request.until,
            _ => None,
        }),
        PullRequestWatchUntil::Merged
    );
    // Two are watched, so which is to be left is asked.
    desk.command(SemanticCommandId::PullRequestUnwatch);
    assert!(desk.shows(links::POPOVER_KEY));
}

#[test]
fn turning_to_another_session_shuts_what_was_of_the_one_left() {
    let mut desk = Desk::open();
    desk.press(band::LINKS_KEY);
    let other = row_of(&desk, 1);
    let reference = desk
        .rt
        .state
        .model
        .sidebar()
        .listing()
        .sessions_for(&shaman_protocol::Outlook::Local)
        .iter()
        .map(|listed| listed.reference().clone())
        .find(|reference| crate::sessions::key_of(reference) == other)
        .expect("it is listed");
    desk.rt
        .update(move |window, _| window.open_session(reference));
    desk.settle();
    assert!(!desk.shows(links::POPOVER_KEY) && !desk.rt.state.work_open());
}

#[test]
fn a_chord_does_nothing_beneath_a_dialog_and_the_keys_never_rest_behind_it() {
    let mut desk = Desk::acting();
    assert!(desk.rt.state.overlay_open() && desk.rt.state.window_covered());
    let mac = Platform::current() == Platform::Mac;
    let sidebar = desk.rt.state.panes.sidebar.is_open();
    desk.rt.key(KeyEvent {
        key: Key::Text("b".to_owned()),
        mods: Mods {
            cmd: mac,
            ctrl: !mac,
            ..Mods::default()
        },
    });
    desk.settle();
    assert_eq!(desk.rt.state.panes.sidebar.is_open(), sidebar);
    assert!(desk.focused().contains("git-actions"), "{}", desk.focused());
}

#[test]
fn what_a_title_hides_is_not_drawn() {
    let mut desk = Desk::open();
    let now = SessionTimestamp(NOW);
    let sly = read(link(NUMBER, "x", now), |read| {
        read.title = "Fine\u{202e}gnp.exe\n\u{7}title".to_owned();
        read.checks_state = PullRequestChecksState::None;
        read.review_decision = PullRequestReviewDecision::None;
        read.state = PullRequestState::Open;
    });
    desk.links(
        vec![watched(sly, PullRequestWatchUntil::Checks, false, now)],
        false,
    );
    desk.press(band::LINKS_KEY);
    let title = desk.text(&card(NUMBER, "title"));
    assert!(
        !title.contains(['\u{202e}', '\n', '\u{7}']),
        "{title:?} is drawn as it was written"
    );
}

#[test]
fn a_run_watch_can_be_inspected_and_stopped_from_the_watches_dialog() {
    let mut desk = Desk::open();
    let url = "https://github.com/acme/widgets/actions/runs/42";
    desk.rt.update(move |window, tx| {
        window.execute_slash_command(
            SemanticCommandId::PullRequestWatch,
            Some(url.to_owned()),
            tx,
        );
    });
    desk.settle();
    assert!(desk.work.iter().any(|ask| matches!(
        &ask.request,
        WorkRequest::WatchWorkflowRun { request, .. } if request.url == url
    )));
    desk.command(SemanticCommandId::WatchesOpen);
    assert!(desk.said("watches-body").contains("Waiting for checks"));
    assert!(desk.said("watches-body").contains("Release · main"));
    desk.press("watch-1-open");
    assert_eq!(*desk.recorded.opened.borrow(), [url]);
    desk.press("watch-1-stop");
    let stopped = desk.last(|request| match request {
        WorkRequest::StopServerWatch { request, .. } => Some(request.id.clone()),
        _ => None,
    });
    assert_eq!(stopped, "run-42");
    desk.key(Key::Escape);
    assert!(!desk.rt.state.work_open());
}
