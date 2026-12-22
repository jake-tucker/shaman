//! The Landing and the Provisional Session its first Prompt shows, fed by fixtures with no Server and no tokio: where
//! the composer stands, what the readings, the band, the Sidebar and the Aside say, what the window asks of its run,
//! and where the keys are, from the Landing to the Provisional Session and on to the Session.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::working::WorkingState;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AfterWorktreeCreation, CheckoutKind, CreateSessionRequest, ExecutionDirectory,
    ExecutionDirectoryStatus, InitialPrompt, LandingPage, Origin, PrepareCheckoutRequest,
    PrepareCheckoutResult, SessionReference, SessionTimestamp, Workspace,
};

use super::*;
use crate::fixtures;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, opens_in, press, rect, running, server,
    settings_as, text_of,
};
use crate::transcript::LATEST;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

/// The element the keys are in.
fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// Frames until what moved has settled.
fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

/// The Repository the tests' Landings stand in.
fn repository_root() -> PathBuf {
    fixtures::workspace()
}

/// A window whose run has attached and whose Landing its Server has resolved as `resolved`, the keys in its composer;
/// what it asked so far read.
fn landed_in(resolved: ResolvedWorkspace) -> (Runtime<Window>, Replies) {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    opens_in(&mut rt, resolved);
    asked(&mut replies);
    settled(&mut rt);
    (rt, replies)
}

/// A window opened from the operating system has no directory of its own to begin in, so as its first run begins it
/// asks its Server for the Workspace most recently worked in there, naming its user's home to stand in where there is
/// none — and asks for that home's Workspace no other way.
#[test]
fn the_window_asks_its_server_where_to_open_as_its_first_run_begins() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    let asks = asked(&mut replies);
    let fallbacks = asks
        .iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { request, .. }) => {
                Some(request.fallback.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(fallbacks, [crate::testing::absolute_root()]);
    assert!(
        !asks
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ResolveWorkspace { .. }))),
        "its home is resolved only as what it falls back on"
    );
}

/// Until its Server says where it opens, the Landing stands nowhere a reader could be told of: it names no Workspace,
/// least of all the home it would fall back on, and says only that it waits. The answer stands it in the Workspace,
/// named by its presented root.
#[test]
fn the_landing_names_no_workspace_until_its_server_says_where_it_opens() {
    let Opened { mut rt, .. } = opened();
    running(&mut rt);
    settled(&mut rt);
    assert!(find(&rt, "reading-workspace").is_none());
    assert!(find(&rt, "reading-resolving").is_some());

    let root = repository_root();
    opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "reading-workspace-text"),
        repository_root().to_string_lossy()
    );
    assert!(find(&rt, "reading-resolving").is_none());
}

/// A Prompt sent before the window knows where it opens begins no Session: it would begin in the home the window
/// only falls back on. The draft stands, the composer line says what it waits on, and once the Server has answered
/// the same draft begins its Session where the window opened.
#[test]
fn a_prompt_sent_before_the_window_knows_where_it_opens_waits_for_the_answer() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    asked(&mut replies);
    settled(&mut rt);
    sends(&mut rt, "Chart the atlas");
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. }))),
        "no Session begins before the window knows where it opens"
    );
    assert_eq!(rt.state.composer.text, "Chart the atlas");
    assert_eq!(
        text_of(&rt, "composer-line"),
        "The workspace is still resolving; this waits until its server answers"
    );

    let root = repository_root();
    opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
    asked(&mut replies);
    pressed(&mut rt, Key::Enter, Mods::default());
    settled(&mut rt);
    assert_eq!(creation(asked(&mut replies)).execution_directory.path, root);
}

/// Under the "current workspace" scope the Sidebar opens narrowed to the Workspace the window opens in, never to the
/// home it would have fallen back on — whether its Server's Settings or its answer reaches the window first.
#[test]
fn the_sidebar_opens_narrowed_to_the_workspace_the_window_opens_in() {
    use shaman_client_model::listing::ListingScope;
    use shaman_protocol::SidebarScope;

    let root = repository_root();
    let resolved = fixtures::in_a_repository(&root, &root, "main");
    let current_workspace =
        || settings_as(|settings| settings.sidebar.initial_scope = SidebarScope::CurrentWorkspace);
    for settings_first in [true, false] {
        let Opened { mut rt, .. } = opened();
        let (replier, _replies) = shaman_client_runtime::replies();
        land(&mut rt, crate::start::StartEvent::Running(replier));
        land(&mut rt, crate::testing::answered());
        if settings_first {
            land(&mut rt, current_workspace());
        }
        land(&mut rt, server(ManagedEvent::LandingMemory(Box::default())));
        opens_in(&mut rt, resolved.clone());
        if !settings_first {
            land(&mut rt, current_workspace());
        }
        assert_eq!(
            rt.state.model.sidebar().scope(),
            &ListingScope::Workspace {
                origin: shaman_protocol::Origin::Local,
                workspace: resolved.workspace.clone(),
            },
            "Settings first: {settings_first}"
        );
    }
}

/// A window opening with `remotes` paired, its Server telling it that the Workspace at `directory` was the last chosen
/// on the Remote called studio, which was the machine last chosen; what it asked once told.
fn opening_on_studio(
    remotes: Vec<shaman_protocol::Remote>,
    directory: &Path,
) -> (Runtime<Window>, Replies, Vec<crate::run::Ask>) {
    use shaman_protocol::{LandingChoice, LandingMachine, LandingMemory, LandingWorkspace};
    let Opened { mut rt, .. } = opened();
    let (replier, mut replies) = shaman_client_runtime::replies();
    let machine = LandingMachine::Remote {
        fingerprint: "aa".to_owned(),
    };
    let mut memory = LandingMemory::default();
    memory.remember(LandingChoice::Machine(machine.clone()));
    memory.remember(LandingChoice::Workspace(LandingWorkspace {
        machine,
        workspace_id: Workspace::directory(directory.to_path_buf()).id,
        path: directory.to_path_buf(),
    }));
    memory.follow_remotes(&[studio_that_is(shaman_protocol::RemoteStatus::Available)]);
    land(&mut rt, crate::start::StartEvent::Running(replier));
    land(&mut rt, crate::testing::answered());
    land(
        &mut rt,
        crate::testing::settings(shaman_protocol::AppearanceMode::System),
    );
    land(&mut rt, server(ManagedEvent::Remotes(remotes)));
    asked(&mut replies);
    land(
        &mut rt,
        server(ManagedEvent::LandingMemory(Box::new(memory))),
    );
    settled(&mut rt);
    let asks = asked(&mut replies);
    (rt, replies, asks)
}

fn studio_that_is(status: shaman_protocol::RemoteStatus) -> shaman_protocol::Remote {
    fixtures::remote("studio", "aa", status)
}

/// The number of the ask in `asks` for the Workspace at `directory` on `origin`, for the Landing to stand in.
fn asked_to_stand_in(asks: &[crate::run::Ask], origin: &Origin, directory: &Path) -> Option<u64> {
    asks.iter().find_map(|ask| match ask {
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin: asked_of,
            surface: WorkspaceResolutionSurface::Landing,
            request_id,
            request,
        }) if asked_of == origin && request.path == directory => Some(*request_id),
        _ => None,
    })
}

#[test]
fn the_window_opens_on_the_remote_last_chosen_in_the_workspace_last_chosen_there() {
    let root = repository_root();
    let studio = Origin::Remote("studio".to_owned());
    let (mut rt, mut replies, asks) = opening_on_studio(
        vec![studio_that_is(shaman_protocol::RemoteStatus::Available)],
        &root,
    );
    assert_eq!(said(&rt, "reading-machine-text"), "On studio");
    assert!(shown(&rt, "reading-resolving"));
    let request_id = asked_to_stand_in(&asks, &studio, &root).expect("studio is asked");
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: studio.clone(),
            surface: WorkspaceResolutionSurface::Landing,
            request_id,
            result: Ok(fixtures::in_a_repository(&root, &root, "main")),
        },
    );
    settled(&mut rt);
    assert!(!shown(&rt, "reading-resolving"));
    assert_eq!(*rt.state.model.landing_origin(), studio);
    assert_eq!(rt.state.model.landing().workspace().path, root);
    assert_eq!(crate::testing::remembered(&mut replies), [], "nobody chose");
}

/// Out of reach, the machine is still the one opened on, which the window says, and no Session begins meanwhile.
#[test]
fn the_window_opens_on_the_remote_last_chosen_though_it_is_out_of_reach() {
    let (mut rt, mut replies, _) = opening_on_studio(
        vec![studio_that_is(shaman_protocol::RemoteStatus::Unavailable)],
        &repository_root(),
    );
    let studio = Origin::Remote("studio".to_owned());
    rt.update({
        let studio = studio.clone();
        move |window, _| fixtures::mark_unreachable(window, studio)
    });
    hand(&mut rt, RuntimeEvent::GraceElapsed(studio.clone()));
    settled(&mut rt);
    assert_eq!(*rt.state.model.landing_origin(), studio);
    assert_eq!(said(&rt, "reading-machine-text"), "On studio");
    assert!(shown(&rt, "band-unreachable"));
    sends(&mut rt, "Chart the atlas");
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. })))
    );
    assert_eq!(rt.state.composer.text, "Chart the atlas");
}

/// A machine that may not be begun on leaves the window opening here, saying why. One whose pairing ended is let go of,
/// so the next launch says nothing; one too old is not.
#[test]
fn the_window_opens_here_saying_why_where_the_remote_last_chosen_is_gone_or_too_old() {
    use shaman_client_model::entrance::ClientTransition;
    use shaman_protocol::{LandingChoice, LandingMachine};
    let root = repository_root();
    for (remotes, why, remembers) in [
        (
            vec![],
            "studio was removed from this machine.",
            vec![LandingChoice::Machine(LandingMachine::ThisMachine)],
        ),
        (
            vec![studio_that_is(shaman_protocol::RemoteStatus::Behind)],
            "studio runs an older Shaman. Update it there to reach it.",
            vec![],
        ),
    ] {
        let (mut rt, mut replies, asks) = opening_on_studio(remotes, &root);
        assert_eq!(*rt.state.model.landing_origin(), Origin::Local);
        let told: Vec<_> = asks
            .iter()
            .filter_map(|ask| match ask {
                Ask::Model(ClientTransition::RememberLandingChoice(choice)) => Some(choice.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(told, remembers);
        assert!(asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { .. })
        )));
        opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
        settled(&mut rt);
        assert_eq!(said(&rt, "composer-line"), why);
        assert_eq!(crate::testing::remembered(&mut replies), []);
    }
}

/// Only its opening asks where the window opens. Once told, a window whose Landing goes to a Remote and back finds
/// where it stands on its own Server, as any move does; should its run end before that is answered, the next run asks
/// that again and never for the Workspace most recently worked in.
#[test]
fn a_run_begun_once_the_window_knows_where_it_opened_asks_where_the_landing_stands() {
    let root = repository_root();
    let (mut rt, mut replies) = landed_in(fixtures::in_a_repository(&root, &root, "main"));
    let studio = Origin::Remote("studio".to_owned());
    rt.update(move |window, _| {
        window.landed_in(LandedBy::Choice);
        fixtures::remotes(
            window,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
        window.move_landing(studio);
    });
    rt.update(|window, _| window.move_landing(Origin::Local));
    settled(&mut rt);
    let stands_in = |asks: Vec<crate::run::Ask>| {
        assert!(
            !asks.iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { .. })
            )),
            "the window opened long ago: {asks:?}"
        );
        asks.iter().find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                origin: Origin::Local,
                surface: WorkspaceResolutionSurface::Landing,
                request,
                ..
            }) => Some(request.path.clone()),
            _ => None,
        })
    };
    assert_eq!(stands_in(asked(&mut replies)).as_ref(), Some(&root));
    assert!(rt.state.model.landing_is_being_found(), "unanswered");

    rt.update(|window, _| window.end_run());
    let mut replies = running(&mut rt);
    assert_eq!(stands_in(asked(&mut replies)), Some(root));
}

/// A reader who opens a Session before the window has been told where it opens has chosen nowhere for the Landing to
/// stand, so the window goes on waiting: the answer stands the Landing where the window opens, out of view, and the
/// Session stays open.
#[test]
fn opening_a_session_before_the_window_knows_where_it_opens_leaves_the_landing_to_open_there() {
    let Opened { mut rt, .. } = opened();
    running(&mut rt);
    let reference = SessionReference::new(Origin::Local, fixtures::session().id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    settled(&mut rt);

    let root = repository_root();
    opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
    assert_eq!(rt.state.model.open().route(), Some(&reference));
    assert_eq!(rt.state.model.landing().workspace().path, root);
}

/// A window standing on the Landing of the tests' Repository, on `main`.
fn on_the_landing() -> (Runtime<Window>, Replies) {
    let root = repository_root();
    let (mut rt, replies) = landed_in(fixtures::in_a_repository(&root, &root, "main"));
    // A new Worktree is made for the Agent the Session begins with.
    rt.update(|window, _| fixtures::gives_a_new_session(window, intent().provider));
    (rt, replies)
}

fn typed(rt: &mut Runtime<Window>, said: &str) {
    rt.key(KeyEvent {
        key: Key::Text(said.to_owned()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn pressed(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

/// The reader writes `said` and sends it with Return.
fn sends(rt: &mut Runtime<Window>, said: &str) {
    typed(rt, said);
    pressed(rt, Key::Enter, Mods::default());
    settled(rt);
}

/// The Session the window asked its run to create.
fn creation(asks: Vec<crate::run::Ask>) -> CreateSessionRequest {
    asks.into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::CreateSession { request, .. }) => Some(request),
            _ => None,
        })
        .expect("the window asks for a Session")
}

/// What the Server makes of `request`: the Session it creates, at work on its first Prompt.
fn created(request: &CreateSessionRequest) -> SessionSnapshot {
    let mut session = fixtures::session();
    session.execution_directory = request.execution_directory.clone();
    session.workspace = Workspace::directory(repository_root());
    session.status = shaman_protocol::SessionStatus::Active;
    session.working_since = Some(SessionTimestamp(1_000));
    let mut snapshot = fixtures::snapshot(&session, &request.prompt.text);
    snapshot.prompts.push(shaman_protocol::Prompt {
        id: request.prompt.id,
        text: request.prompt.text.clone(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: shaman_protocol::PromptDelivery::Steer,
        admission_order: shaman_protocol::PromptOrder(1),
        status: shaman_protocol::PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    snapshot
}

/// The text of the element keyed `key`, or the text it says where it is a row of texts.
fn said(rt: &Runtime<Window>, key: &str) -> String {
    crate::testing::said_by(rt, key).unwrap_or_else(|| panic!("nothing keyed {key} is drawn"))
}

fn shown(rt: &Runtime<Window>, key: &str) -> bool {
    find(rt, key).is_some_and(|element| !element.exiting)
}

// ---- The Landing ----

#[test]
fn the_landing_stands_the_composer_in_the_middle_of_the_main_view_680_points_wide() {
    let (rt, _) = on_the_landing();
    let main = rect(&rt, "main-pane");
    let composer = rect(&rt, "composer-foot");
    assert_eq!(composer.w, WIDTH, "680 points wide");
    let centre = |at: f32, w: f32| at + w / 2.0;
    assert!(
        (centre(composer.x, composer.w) - centre(main.x, main.w)).abs() < 1.0,
        "across the middle of the main view: {composer:?} in {main:?}"
    );
    let column = rect(&rt, "landing-column");
    assert!(
        (centre(column.y, column.h) - centre(main.y, main.h)).abs() < 1.0,
        "and down it: {column:?} in {main:?}"
    );
    assert_eq!(element(&rt, "composer").role, "textbox");
    assert_eq!(text_of(&rt, "composer-button"), crate::composer::SEND);
    let readings = rect(&rt, "landing-readings");
    assert!(
        readings.y >= rect(&rt, "composer-box").bottom(),
        "the readings beneath it"
    );
}

#[test]
fn the_landing_has_no_banner_and_reads_no_landing_page() {
    let (mut rt, _) = on_the_landing();
    let before = rect(&rt, "landing-column");
    for page in [LandingPage::Minimal, LandingPage::Fancy] {
        land(
            &mut rt,
            settings_as(|settings| settings.appearance.landing_page = page),
        );
        settled(&mut rt);
        assert_eq!(rect(&rt, "landing-column"), before, "{page:?}");
        let drawn: Vec<_> = crate::testing::within(&rt, "landing")
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        for banner in ["wordmark", "banner", "landing-banner"] {
            assert!(
                !drawn.iter().any(|key| key == banner),
                "{page:?}: {drawn:?}"
            );
        }
    }
}

#[test]
fn the_readings_are_the_workspace_then_the_worktrees_checkout_state_in_one_line() {
    let (rt, _) = on_the_landing();
    // The Workspace by its presented root, as the TUI's Landing names it.
    assert_eq!(
        said(&rt, "reading-workspace-text"),
        repository_root().to_string_lossy()
    );
    assert_eq!(said(&rt, "reading-checkout-text"), "main");
    for key in [
        "reading-subdirectory",
        "reading-worktree-intent",
        "reading-machine",
    ] {
        assert!(find(&rt, key).is_none(), "{key}");
    }
    let workspace = rect(&rt, "reading-workspace");
    let checkout = rect(&rt, "reading-checkout");
    assert!(workspace.right() <= checkout.x, "the Workspace first");
    assert!(
        (workspace.y - checkout.y).abs() < 1.0,
        "in one line: {workspace:?} {checkout:?}"
    );
}

#[test]
fn the_checkout_state_follows_what_its_server_reads_live() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| {
        let association = window
            .model
            .landing()
            .resolved_checkout(&Origin::Local)
            .and_then(|checkout| checkout.association.clone())
            .unwrap();
        fixtures::reads_branch(window, &Origin::Local, &association, "moved");
    });
    rt.frame(0.0);
    assert_eq!(said(&rt, "reading-checkout-text"), "moved");
}

#[test]
fn a_subdirectory_is_read_while_the_landing_stands_in_one() {
    let root = repository_root();
    let (rt, _) = landed_in(fixtures::in_a_repository(
        &root,
        &root.join("crates"),
        "main",
    ));
    assert_eq!(said(&rt, "reading-subdirectory-text"), "crates");
    assert!(rect(&rt, "reading-checkout").right() <= rect(&rt, "reading-subdirectory").x);
}

fn intent() -> PrepareCheckoutRequest {
    fixtures::worktree_intent()
}

#[test]
fn a_pending_worktree_intent_reads_after_the_checkout_state() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| window.model.landing_mut().set_new_worktree(Some(intent())));
    rt.frame(0.0);
    assert_eq!(
        said(&rt, "reading-worktree-intent-text"),
        NEW_WORKTREE_ON_SUBMIT
    );
    assert!(rect(&rt, "reading-checkout").right() <= rect(&rt, "reading-worktree-intent").x);
}

#[test]
fn a_directory_outside_source_control_reads_its_workspace_alone() {
    let directory = fixtures::workspace().join("notes");
    let (rt, _) = landed_in(ResolvedWorkspace::directory(directory));
    assert_eq!(
        said(&rt, "reading-workspace-text"),
        fixtures::workspace().join("notes").to_string_lossy()
    );
    let readings: Vec<_> = crate::testing::within(&rt, "landing-readings")
        .into_iter()
        .filter_map(|element| element.key)
        .filter(|key| key.starts_with("reading-") && !key.ends_with("-text"))
        .collect();
    assert_eq!(readings, ["reading-workspace"]);
}

#[test]
fn an_unavailable_directory_and_a_landing_with_nowhere_to_begin_say_so() {
    let mut resolved = ResolvedWorkspace::directory(fixtures::workspace());
    resolved.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "gone".to_owned(),
    };
    let (rt, _) = landed_in(resolved);
    assert_eq!(said(&rt, "reading-unavailable-text"), UNAVAILABLE);

    let mut resolved = ResolvedWorkspace::directory(fixtures::workspace());
    resolved.execution_directory = None;
    let (rt, _) = landed_in(resolved);
    assert_eq!(
        said(&rt, "reading-choose-working-copy-text"),
        CHOOSE_WORKING_COPY
    );
}

#[test]
fn toward_a_remote_the_band_says_on_studio_and_the_workspace_reading_is_preceded_by_the_machine() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| fixtures::landing_moved(window, Origin::Remote("studio".to_owned())));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
    assert_eq!(text_of(&rt, "band-origin"), "on studio");
    assert_eq!(said(&rt, "reading-machine-text"), "On studio");
    assert!(rect(&rt, "reading-machine").right() <= rect(&rt, "reading-workspace").x);

    // With no Remote to choose, this machine's Landing says no machine.
    let (rt, _) = on_the_landing();
    assert!(find(&rt, "band-origin").is_none());
    assert!(find(&rt, "reading-machine").is_none());
}

#[test]
fn the_aside_stands_on_the_landing_with_its_sections_empty() {
    let (rt, _) = on_the_landing();
    for (key, name) in crate::aside::SECTIONS {
        assert_eq!(text_of(&rt, &format!("{key}-header")), name);
        assert_eq!(text_of(&rt, &format!("{key}-count")), "0");
        assert_eq!(
            element(&rt, &format!("{key}-head")).label.as_deref(),
            Some(format!("{name} 0").as_str())
        );
        assert_eq!(text_of(&rt, &format!("{key}-none")), crate::aside::NONE_YET);
    }
    assert!(find(&rt, crate::aside::OWN_ENTRY).is_none());
}

// ---- The Provisional Session ----

#[test]
fn a_long_first_prompt_keeps_the_working_indicator_and_offers_latest() {
    for worktree in [false, true] {
        let (mut rt, _replies) = on_the_landing();
        if worktree {
            rt.update(|w, _| w.model.landing_mut().set_new_worktree(Some(intent())));
        }
        sends(&mut rt, &"Read this very long first prompt. ".repeat(160));
        let view = rect(&rt, "provisional");
        let line = rect(&rt, "working-indicator");
        assert!((line.bottom() - view.bottom()).abs() < 1.0);
        rt.wheel(view.x + 100.0, view.y + 60.0, 180.0);
        settled(&mut rt);
        assert_eq!(rt.scroll_at_bottom("provisional"), Some(false));
        assert_eq!(rect(&rt, "working-indicator").y, line.y);
        press(&mut rt, LATEST);
        settled(&mut rt);
        assert_eq!(rt.scroll_at_bottom("provisional"), Some(true));
        assert!(find(&rt, LATEST).is_none());
        assert_eq!(focused(&rt).as_deref(), Some("composer"));
    }
}

#[test]
fn the_first_prompt_shows_at_once_as_a_provisional_session_with_the_composer_at_the_foot() {
    let (mut rt, mut replies) = on_the_landing();
    let landing = rect(&rt, "composer-box");
    let aside = rect(&rt, "aside-subagents");
    let listed = rect(&rt, "sessions");
    sends(&mut rt, "Draw the landing");

    let request = creation(asked(&mut replies));
    assert_eq!(request.prompt.text, "Draw the landing");
    assert_eq!(
        request.execution_directory.path,
        repository_root(),
        "where the Landing stands"
    );

    // The Prompt is a bubble at the right of the column, the indicator after it with no elapsed time.
    let claim = rt.state.model.provisional().expect("a claim").clone();
    let bubble = prompt_key(&claim);
    assert_eq!(
        said(&rt, &crate::transcript::text_key(&bubble)),
        "Draw the landing"
    );
    let column = rect(&rt, "rows");
    let drawn = rect(&rt, &bubble);
    assert!(
        (drawn.right() - column.right()).abs() < 1.0,
        "at the column's right"
    );
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
    assert!(
        find(&rt, "working-indicator-detail").is_none(),
        "no elapsed time"
    );
    assert!(rect(&rt, "working-indicator").y >= drawn.bottom());

    // The composer at the foot of the column, its button Stop.
    let main = rect(&rt, "main-pane");
    let foot = rect(&rt, "composer-box");
    assert!(
        foot.y > landing.y + 100.0 && main.bottom() - foot.bottom() < 40.0,
        "the composer went from {landing:?} to the foot: {foot:?} in {main:?}"
    );
    assert!(text_of(&rt, "composer-button").starts_with(crate::composer::STOP));
    assert!(!shown(&rt, "landing"));

    // The band holds the initialising placeholder and the place it claims; the Sidebar lists and marks nothing; the
    // Aside its entry with the same placeholder.
    assert_eq!(
        text_of(&rt, "band-title"),
        shaman_client_model::header::INITIALISING_TITLE
    );
    assert!(find(&rt, "band-title-loader").is_some());
    assert_eq!(text_of(&rt, "band-workspace"), "work");
    assert!(
        find(&rt, "band-checkout").is_none(),
        "no Checkout State yet"
    );
    assert_eq!(rt.state.model.sidebar().sessions().len(), 0);
    assert_eq!(
        rect(&rt, "sessions"),
        listed,
        "nothing beside the main view moves"
    );
    assert_eq!(
        text_of(&rt, &format!("{}-title", crate::aside::OWN_ENTRY)),
        shaman_client_model::header::INITIALISING_TITLE
    );
    assert_eq!(rect(&rt, "aside-subagents").y, aside.y);
    assert!(find(&rt, "aside-subagents-none").is_none());
}

/// A window on the Landing under `worktree.afterCreation` as `after_creation` says, which sends its first Prompt
/// intending a new Worktree, which the Server makes, then answers with the Session begun in it: answers the window and
/// where the Worktree was made, checking each step's reading as it goes.
fn begun_in_a_new_worktree(after_creation: AfterWorktreeCreation) -> (Runtime<Window>, PathBuf) {
    let (mut rt, mut replies) = on_the_landing();
    land(
        &mut rt,
        settings_as(|settings| settings.worktree.after_creation = after_creation),
    );
    asked(&mut replies);
    let intent = intent();
    rt.update({
        let intent = intent.clone();
        move |window, _| window.model.landing_mut().set_new_worktree(Some(intent))
    });
    sends(&mut rt, "Draw the landing");
    let (attempt, prompt_id) = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::PrepareCheckout {
                attempt, prompt_id, ..
            }) => Some((attempt, prompt_id)),
            _ => None,
        })
        .expect("the window asks for the Worktree");
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::CreatingWorktree.label()
    );
    assert_eq!(text_of(&rt, "band-checkout-state"), NEW_WORKTREE);

    // The Server makes it: the Landing moves into it, and the Session is asked for there.
    let made = repository_root().join("worktrees").join("draw-the-landing");
    let mut location = fixtures::in_a_repository(&repository_root(), &made, "draw-the-landing");
    location.checkout = Some(fixtures::worktree(made.clone(), CheckoutKind::Linked));
    hand(
        &mut rt,
        RuntimeEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            result: Box::new(PrepareCheckoutResult {
                preparation: prepared_checkout(&intent, &made),
                location: Some(location),
                error: None,
            }),
        },
    );
    let request = creation(asked(&mut replies));
    assert_eq!(request.execution_directory.path, made);
    assert_eq!(
        rt.state.model.landing().execution_directory(),
        Some(made.as_path()),
        "the Landing stands in it while the claim does"
    );
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
    assert!(
        find(&rt, "band-checkout").is_none(),
        "made, and not read yet"
    );

    // The Server answers with the Session.
    hand(
        &mut rt,
        RuntimeEvent::SessionCreated(Box::new(created(&request))),
    );
    assert!(rt.state.model.open().snapshot().is_some());
    (rt, made)
}

#[test]
fn a_new_worktree_is_said_as_it_is_made_and_the_landing_returns_once_the_session_begins_in_it() {
    let (mut rt, _) = begun_in_a_new_worktree(AfterWorktreeCreation::Return);
    assert_eq!(
        rt.state.model.landing().execution_directory(),
        Some(repository_root().as_path())
    );
    assert!(
        rt.state.model.landing().new_worktree().is_none(),
        "the spent Worktree intent is cleared"
    );
    press(&mut rt, "new-session");
    settled(&mut rt);
    assert!(shown(&rt, "landing"));
    assert!(
        find(&rt, "reading-worktree-intent").is_none(),
        "reopening the Landing shows no stale Worktree intent"
    );
}

#[test]
fn under_stay_the_landing_stays_in_the_worktree_made() {
    let (mut rt, made) = begun_in_a_new_worktree(AfterWorktreeCreation::Stay);
    assert_eq!(
        rt.state.model.landing().execution_directory(),
        Some(made.as_path())
    );
    assert!(
        rt.state.model.landing().new_worktree().is_none(),
        "the spent Worktree intent is cleared"
    );
    press(&mut rt, "new-session");
    settled(&mut rt);
    assert!(shown(&rt, "landing"));
    assert!(
        find(&rt, "reading-worktree-intent").is_none(),
        "reopening the Landing shows no stale Worktree intent"
    );
}

/// A preparation of `intent`'s, made and ready at `made`, as its Server records it.
fn prepared_checkout(
    intent: &PrepareCheckoutRequest,
    made: &Path,
) -> shaman_protocol::PreparedCheckout {
    let resolved = fixtures::in_a_repository(&repository_root(), &repository_root(), "main");
    shaman_protocol::PreparedCheckout {
        id: intent.id,
        persisted_at: SessionTimestamp(1_000),
        source: intent.source.clone(),
        repository: *resolved.workspace.repository.expect("a Repository"),
        destination: ExecutionDirectory {
            path: made.to_owned(),
        },
        plan: shaman_protocol::CheckoutPreparationPlan::Git {
            branch: "draw-the-landing".to_owned(),
            source_commit: "0123456789abcdef".to_owned(),
            source_branch: None,
        },
        checkout_created: true,
        ready: true,
        intended_session: shaman_protocol::SessionId::new(),
        admitted_session: None,
        begins_no_session: Default::default(),
    }
}

#[test]
fn stop_returns_the_prompt_to_the_landing() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| window.model.landing_mut().set_new_worktree(Some(intent())));
    sends(&mut rt, "Draw the landing");
    assert!(text_of(&rt, "composer-button").starts_with(crate::composer::STOP));
    press(&mut rt, "composer-button");
    settled(&mut rt);
    assert!(rt.state.model.provisional().is_none());
    assert!(shown(&rt, "landing"), "back on the Landing");
    assert_eq!(
        rt.state.composer.text, "Draw the landing",
        "with its Prompt"
    );
    assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
}

#[test]
fn a_start_the_server_refuses_leaves_a_row_with_try_again_on_it_and_for_the_composers_button() {
    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "Draw the landing");
    let request = creation(asked(&mut replies));
    let attempt = rt
        .state
        .model
        .current_creation_attempt()
        .expect("pending creation attempt");
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "provisional-error"),
        "Error: Could not create session: no room"
    );
    assert!(
        find(&rt, "working-indicator").is_none(),
        "in the indicator's place"
    );
    assert_eq!(text_of(&rt, "provisional-retry"), TRY_AGAIN);
    assert_eq!(text_of(&rt, "composer-button"), TRY_AGAIN);
    assert_eq!(element(&rt, "provisional-retry").role, "button");

    // Trying again sends the same Prompt.
    press(&mut rt, "provisional-retry");
    let again = creation(asked(&mut replies));
    assert_eq!(again.prompt, request.prompt);
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
    let attempt = rt
        .state
        .model
        .current_creation_attempt()
        .expect("pending creation attempt");
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
    press(&mut rt, "composer-button");
    assert_eq!(creation(asked(&mut replies)).prompt, request.prompt);
    let retry_attempt = rt
        .state
        .model
        .current_creation_attempt()
        .expect("pending retry attempt");
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
            attempt: retry_attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );

    // Something typed is what the button sends in its place.
    press(&mut rt, "composer");
    typed(&mut rt, "Another");
    assert_eq!(text_of(&rt, "composer-button"), crate::composer::SEND);
}

#[test]
fn a_worktree_that_cannot_be_prepared_leaves_the_same_row() {
    let (mut rt, mut replies) = on_the_landing();
    rt.update(|window, _| window.model.landing_mut().set_new_worktree(Some(intent())));
    sends(&mut rt, "Draw the landing");
    let (attempt, prompt_id) = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::PrepareCheckout {
                attempt, prompt_id, ..
            }) => Some((attempt, prompt_id)),
            _ => None,
        })
        .expect("the window asks for the Worktree");
    hand(
        &mut rt,
        RuntimeEvent::CheckoutPreparationFailed {
            attempt,
            prompt_id,
            failure: shaman_client_model::submission::PreparationFailure::other("the disk is full"),
        },
    );
    settled(&mut rt);
    assert!(
        text_of(&rt, "provisional-error").starts_with("Error: Could not create session: "),
        "{}",
        text_of(&rt, "provisional-error")
    );
    assert_eq!(text_of(&rt, "composer-button"), TRY_AGAIN);
}

#[test]
fn when_the_server_answers_the_session_takes_the_views_place_and_nothing_beside_it_moves() {
    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "Draw the landing");
    let request = creation(asked(&mut replies));
    let aside = rect(&rt, crate::aside::OWN_ENTRY);
    let snapshot = created(&request);
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    let association = fixtures::worktree(repository_root(), CheckoutKind::Main);
    let mut snapshot = snapshot;
    snapshot.session.checkout = Some(association.clone());
    rt.update(move |window, _| {
        fixtures::reads_branch(window, &Origin::Local, &association, "main");
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionCreated(Box::new(snapshot.clone())),
    );
    settled(&mut rt);
    assert_eq!(rt.state.model.open().reference(), Some(&reference));

    // The indicator gains its elapsed time on the Session's clock, the band the Checkout State.
    let since = snapshot.session.working_since.expect("working_since").0;
    let now = Rc::new(Cell::new(since + 12_400));
    rt.update(|window, _| {
        window.session_clock = crate::window::SessionClock::at(now.clone());
    });
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
    assert_eq!(text_of(&rt, "working-indicator-detail"), "12s");
    now.set(since + 13_000);
    rt.frame(0.1);
    assert_eq!(text_of(&rt, "working-indicator-detail"), "13s");
    now.set(since + 61_000);
    rt.frame(1.0);
    assert_eq!(text_of(&rt, "working-indicator-detail"), "1m 01s");
    assert_eq!(text_of(&rt, "band-checkout-state"), "main");
    assert_eq!(text_of(&rt, "band-title"), "Draw the landing");

    // The Sidebar gains the Session's row, filled, and marks it, as its listing does.
    let asking = std::rc::Rc::new(std::cell::RefCell::new(None));
    rt.update({
        let asking = asking.clone();
        move |window, _| {
            let sidebar = window.model.sidebar_mut();
            sidebar.ask_for_sessions();
            *asking.borrow_mut() = sidebar.take_listing_requests().pop();
        }
    });
    let request = asking.take().expect("a listing");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, "Draw the landing")],
        },
    );
    let row = crate::sessions::key_of(&reference);
    assert!(
        element(&rt, &row)
            .label
            .as_deref()
            .is_some_and(|label| label.starts_with("Draw the landing"))
    );

    // The Aside's entry is the Session's, where the claim's stood.
    assert_eq!(rect(&rt, crate::aside::OWN_ENTRY), aside);
    assert_eq!(
        text_of(&rt, &format!("{}-title", crate::aside::OWN_ENTRY)),
        "Draw the landing"
    );
}

// ---- The keys ----

#[test]
fn the_keys_stay_in_the_composer_from_the_landing_to_the_provisional_session_and_on_to_the_session()
{
    let (mut rt, mut replies) = on_the_landing();
    press(&mut rt, "composer");
    assert_eq!(focused(&rt).as_deref(), Some("composer"), "the Landing");
    sends(&mut rt, "Draw the landing");
    assert_eq!(
        focused(&rt).as_deref(),
        Some("composer"),
        "the Provisional Session"
    );
    typed(&mut rt, "meanwhile");
    assert_eq!(rt.state.composer.text, "meanwhile");
    let request = creation(asked(&mut replies));
    hand(
        &mut rt,
        RuntimeEvent::SessionCreated(Box::new(created(&request))),
    );
    settled(&mut rt);
    assert!(rt.state.model.open().snapshot().is_some());
    assert_eq!(focused(&rt).as_deref(), Some("composer"), "the Session");
    typed(&mut rt, " and after");
    assert!(rt.state.composer.text.ends_with(" and after"));
}

#[test]
fn new_session_by_its_chord_and_by_the_sidebars_affordance_opens_the_landing() {
    for platform in crate::platform::Platform::ALL {
        let (mut rt, mut replies) = on_the_landing();
        rt.update(move |window, _| window.platform = platform);
        sends(&mut rt, "Draw the landing");
        let request = creation(asked(&mut replies));
        hand(
            &mut rt,
            RuntimeEvent::SessionCreated(Box::new(created(&request))),
        );
        settled(&mut rt);
        assert!(!shown(&rt, "landing"));
        let mods = match platform {
            crate::platform::Platform::Mac => Mods {
                cmd: true,
                ..Mods::default()
            },
            _ => Mods {
                ctrl: true,
                ..Mods::default()
            },
        };
        pressed(&mut rt, Key::Command('n'), mods);
        settled(&mut rt);
        assert!(shown(&rt, "landing"), "{platform:?}: the chord");
        assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
        assert_eq!(focused(&rt).as_deref(), Some("composer"), "{platform:?}");
        assert!(
            asked(&mut replies)
                .iter()
                .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::LeaveSession))),
            "the Session is left"
        );
    }

    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "Draw the landing");
    let request = creation(asked(&mut replies));
    hand(
        &mut rt,
        RuntimeEvent::SessionCreated(Box::new(created(&request))),
    );
    settled(&mut rt);
    assert_eq!(element(&rt, "new-session").role, "button");
    press(&mut rt, "new-session");
    settled(&mut rt);
    assert!(shown(&rt, "landing"), "the Sidebar's affordance");
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
}

#[test]
fn the_prompt_the_claim_was_made_with_is_the_draft_written() {
    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "  Draw   the landing ");
    let request = creation(asked(&mut replies));
    let claim: InitialPrompt = rt.state.model.provisional().unwrap().prompt().clone();
    assert_eq!(request.prompt, claim);
    assert_eq!(
        rt.state.composer.text, "",
        "the composer is emptied as it sends"
    );
}

#[test]
fn the_rows_try_again_asks_for_the_refused_prompt_and_leaves_what_is_typed_in_the_composer() {
    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "Draw the landing");
    let request = creation(asked(&mut replies));
    let attempt = rt
        .state
        .model
        .current_creation_attempt()
        .expect("pending creation attempt");
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
    press(&mut rt, "composer");
    typed(&mut rt, "Something else");
    assert_eq!(text_of(&rt, "composer-button"), crate::composer::SEND);
    press(&mut rt, "provisional-retry");
    let again = creation(asked(&mut replies));
    assert_eq!(again.prompt, request.prompt, "the refused Prompt");
    assert_eq!(rt.state.composer.text, "Something else", "the draft stays");
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
}

#[test]
fn stop_while_the_session_is_asked_for_says_the_interrupt_is_held_and_offers_nothing_more() {
    let (mut rt, mut replies) = on_the_landing();
    sends(&mut rt, "Draw the landing");
    creation(asked(&mut replies));
    press(&mut rt, "composer-button");
    settled(&mut rt);
    assert!(rt.state.model.provisional().is_some(), "the claim stands");
    let said = shaman_client_model::keys::interrupt_guidance(
        shaman_client_model::keys::InterruptStage::Requested,
        false,
        "",
    );
    assert_eq!(
        text_of(&rt, "working-indicator-detail"),
        said,
        "on the indicator"
    );
    assert_eq!(text_of(&rt, "composer-line"), said, "on the composer line");
    assert!(text_of(&rt, "composer-button").starts_with(crate::composer::STOP));
    assert_eq!(text_of(&rt, "composer-button-keys"), said);
    let before = rt.state.model.provisional().cloned();
    press(&mut rt, "composer-button");
    assert!(
        asked(&mut replies).is_empty(),
        "a second press asks nothing more"
    );
    assert_eq!(
        rt.state.model.provisional().map(|claim| claim.prompt().id),
        before.map(|claim| claim.prompt().id)
    );
}

#[test]
fn initial_landing_resolution_is_asked_again_when_the_first_run_ends_unanswered() {
    let resolution_id = |asks: Vec<crate::run::Ask>| {
        asks.into_iter().find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
    };
    let Opened { mut rt, .. } = opened();
    let mut first_replies = running(&mut rt);
    let first = resolution_id(asked(&mut first_replies)).expect("run 1 asks for resolution");
    assert!(rt.state.model.landing_is_being_found());

    // Run 1 ends before WorkspaceResolved arrives; run 2 asks again with a new request id.
    rt.update(|window, _| window.end_run());
    let mut second_replies = running(&mut rt);
    let second = resolution_id(asked(&mut second_replies)).expect("run 2 asks again");
    assert_ne!(second, first);

    // A stale answer for run 1's request id is ignored.
    let stale_root = repository_root().join("stale");
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: first,
            result: Ok(ResolvedWorkspace::directory(stale_root.clone())),
        },
    );
    assert!(rt.state.model.landing_is_being_found());
    assert_ne!(
        rt.state.model.landing().execution_directory(),
        Some(stale_root.as_path())
    );

    // Run 2's answer is adopted, and a later run does not ask again.
    let root = repository_root();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: second,
            result: Ok(fixtures::in_a_repository(&root, &root, "main")),
        },
    );
    assert!(!rt.state.model.landing_is_being_found());
    assert_eq!(
        rt.state.model.landing().execution_directory(),
        Some(root.as_path())
    );

    rt.update(|window, _| window.end_run());
    let mut third_replies = running(&mut rt);
    assert_eq!(
        resolution_id(asked(&mut third_replies)),
        None,
        "already answered, so run 3 does not re-ask"
    );
}

#[test]
fn landing_remote_scene_shows_remote_checkout_state_and_worktree_intent() {
    let mut rt = crate::testing::Opening::new().open().rt;
    crate::testing::pose(&mut rt, "landing-remote");
    settled(&mut rt);
    assert_eq!(text_of(&rt, "reading-machine-text"), "On studio");
    assert_eq!(text_of(&rt, "reading-checkout-text"), "main");
    assert_eq!(
        text_of(&rt, "reading-worktree-intent-text"),
        NEW_WORKTREE_ON_SUBMIT
    );
}
