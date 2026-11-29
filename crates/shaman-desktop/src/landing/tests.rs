//! The Landing and the Provisional Session its first Prompt shows, fed by fixtures with no Server and no tokio: where
//! the composer stands, what the readings, the band, the Sidebar and the Aside say, what the window asks of its run,
//! and where the keys are, from the Landing to the Provisional Session and on to the Session.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::working::WorkingState;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    CheckoutKind, CheckoutRevision, CheckoutSummary, CreateSessionRequest, ExecutionDirectory,
    InitialPrompt, LandingPage, PreparationId, PreparationPrompt, PrepareCheckoutRequest,
    PrepareCheckoutResult, ProviderId, Repository, RepositoryId, RepositoryLocation,
    SessionReference, SessionSnapshot, SessionTimestamp, SourceControlAvailability,
    SourceControlCapabilities,
};

use super::*;
use crate::fixtures;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, press, rect, running, settings_as, text_of,
};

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

/// A Repository's main Worktree at `root`, standing on `branch`, as a Server resolves the Landing's directory
/// `directory` in it.
fn in_a_repository(root: &Path, directory: &Path, branch: &str) -> ResolvedWorkspace {
    let association = fixtures::worktree(root.to_owned(), CheckoutKind::Main);
    let repository = Repository {
        id: RepositoryId("repository".to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.join(".git"),
        location: RepositoryLocation::Main {
            root: root.to_owned(),
        },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
    };
    let mut workspace = Workspace::directory(root.to_owned());
    workspace.repository = Some(Box::new(repository));
    workspace.source_control = SourceControlAvailability::Available;
    ResolvedWorkspace {
        execution_status: ExecutionDirectoryStatus::Available,
        workspace,
        execution_directory: Some(ExecutionDirectory {
            path: directory.to_owned(),
        }),
        checkout: Some(association.clone()),
        checkouts: vec![CheckoutSummary {
            association,
            revision: Some(CheckoutRevision::Branch {
                name: branch.to_owned(),
                commit: Some("0123456789abcdef".to_owned()),
            }),
            availability: SourceControlAvailability::Available,
        }],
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
    let request_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::Outlook,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("the window asks where its Landing stands as its first run begins");
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Outlook::Local,
            surface: WorkspaceResolutionSurface::Outlook,
            request_id,
            result: Ok(resolved),
        },
    );
    asked(&mut replies);
    settled(&mut rt);
    (rt, replies)
}

/// A window standing on the Landing of the tests' Repository, on `main`.
fn on_the_landing() -> (Runtime<Window>, Replies) {
    let root = repository_root();
    landed_in(in_a_repository(&root, &root, "main"))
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
            Ask::Model(ClientTransition::CreateSession(request)) => Some(request),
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
    assert_eq!(said(&rt, "reading-workspace-text"), "work");
    assert_eq!(said(&rt, "reading-checkout-text"), "main");
    for key in [
        "reading-subdirectory",
        "reading-worktree-intent",
        "reading-remote",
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
        let association = window.landing.place.checkout.clone().unwrap();
        fixtures::reads_branch(window, &Outlook::Local, &association, "moved");
    });
    rt.frame(0.0);
    assert_eq!(said(&rt, "reading-checkout-text"), "moved");
}

#[test]
fn a_subdirectory_is_read_while_the_landing_stands_in_one() {
    let root = repository_root();
    let (rt, _) = landed_in(in_a_repository(&root, &root.join("crates"), "main"));
    assert_eq!(said(&rt, "reading-subdirectory-text"), "crates");
    assert!(rect(&rt, "reading-checkout").right() <= rect(&rt, "reading-subdirectory").x);
}

/// The intent to begin in a new Worktree of the tests' Repository.
fn intent() -> PrepareCheckoutRequest {
    PrepareCheckoutRequest {
        id: PreparationId::default(),
        source: ExecutionDirectory {
            path: repository_root(),
        },
        prompt: PreparationPrompt::default(),
        provider: ProviderId::new("none"),
        intended_session: None,
    }
}

#[test]
fn a_pending_worktree_intent_reads_after_the_checkout_state() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| window.landing.new_worktree = Some(intent()));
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
    assert_eq!(said(&rt, "reading-workspace-text"), "notes");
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
fn toward_a_remote_the_band_says_on_studio_and_the_workspace_reading_is_preceded_by_the_remote() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| fixtures::turned(window, Outlook::Remote("studio".to_owned())));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
    assert_eq!(text_of(&rt, "band-outlook"), "on studio");
    assert_eq!(said(&rt, "reading-remote-text"), "studio");
    assert!(rect(&rt, "reading-remote").right() <= rect(&rt, "reading-workspace").x);

    // This machine's Landing names no Remote.
    let (rt, _) = on_the_landing();
    assert!(find(&rt, "band-outlook").is_none());
    assert!(find(&rt, "reading-remote").is_none());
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
    let column = rect(&rt, "provisional-rows");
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

    // The band holds its Title and the place it claims; the Sidebar lists and marks nothing; the Aside its entry.
    assert_eq!(text_of(&rt, "band-title"), "Draw the landing");
    assert_eq!(text_of(&rt, "band-workspace"), "work");
    assert!(
        find(&rt, "band-checkout").is_none(),
        "no Checkout State yet"
    );
    assert_eq!(rt.state.model.sidebar().listing().sessions().len(), 0);
    assert_eq!(
        rect(&rt, "sessions"),
        listed,
        "nothing beside the main view moves"
    );
    assert_eq!(
        text_of(&rt, &format!("{}-title", crate::aside::OWN_ENTRY)),
        "Draw the landing"
    );
    assert_eq!(rect(&rt, "aside-subagents").y, aside.y);
    assert!(find(&rt, "aside-subagents-none").is_none());
}

#[test]
fn a_new_worktree_is_said_as_it_is_made_and_the_session_begins_in_it() {
    let (mut rt, mut replies) = on_the_landing();
    let intent = intent();
    rt.update({
        let intent = intent.clone();
        move |window, _| window.landing.new_worktree = Some(intent)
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
    let mut location = in_a_repository(&repository_root(), &made, "draw-the-landing");
    location.checkout = Some(fixtures::worktree(made.clone(), CheckoutKind::Linked));
    let preparation = prepared_checkout(&intent, &made);
    hand(
        &mut rt,
        RuntimeEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            result: Box::new(PrepareCheckoutResult {
                preparation,
                location: Some(location),
                error: None,
            }),
        },
    );
    let request = creation(asked(&mut replies));
    assert_eq!(request.execution_directory.path, made);
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        WorkingState::Working.label()
    );
    assert!(
        find(&rt, "band-checkout").is_none(),
        "made, and not read yet"
    );

    // The Server answers with the Session; the Landing goes back where it stood, as `worktree.afterCreation` says.
    hand(
        &mut rt,
        RuntimeEvent::SessionCreated(Box::new(created(&request))),
    );
    assert_eq!(
        rt.state.landing.place.execution_directory.as_deref(),
        Some(repository_root().as_path())
    );
}

#[test]
fn under_stay_the_landing_stays_in_the_worktree_made() {
    let (mut rt, _) = on_the_landing();
    land(
        &mut rt,
        settings_as(|settings| {
            settings.worktree.after_creation = AfterWorktreeCreation::Stay;
        }),
    );
    let made = repository_root().join("worktrees").join("made");
    rt.update({
        let made = made.clone();
        move |window, _| {
            let outlook = window.model.outlook().clone();
            window.landing.move_into(
                &outlook,
                in_a_repository(&repository_root(), &made, "made"),
                true,
                true,
            );
            window
                .landing
                .let_go(&outlook, window.model.settings().worktree.after_creation);
        }
    });
    assert_eq!(
        rt.state.landing.place.execution_directory.as_deref(),
        Some(made.as_path())
    );
    // Under return, it goes back.
    rt.update({
        let made = made.clone();
        move |window, _| {
            let outlook = window.model.outlook().clone();
            let before = window.landing.place.execution_directory.clone();
            window.landing.move_into(
                &outlook,
                in_a_repository(&repository_root(), &made.join("again"), "again"),
                true,
                false,
            );
            window
                .landing
                .let_go(&outlook, AfterWorktreeCreation::Return);
            assert_eq!(window.landing.place.execution_directory, before);
        }
    });
}

/// A preparation of `intent`'s, made and ready at `made`, as its Server records it.
fn prepared_checkout(
    intent: &PrepareCheckoutRequest,
    made: &Path,
) -> shaman_protocol::PreparedCheckout {
    let resolved = in_a_repository(&repository_root(), &repository_root(), "main");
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
        for_move: Default::default(),
    }
}

#[test]
fn stop_returns_the_prompt_to_the_landing() {
    let (mut rt, _) = on_the_landing();
    rt.update(|window, _| window.landing.new_worktree = Some(intent()));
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
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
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
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
    press(&mut rt, "composer-button");
    assert_eq!(creation(asked(&mut replies)).prompt, request.prompt);
    hand(
        &mut rt,
        RuntimeEvent::SessionCreationFailed {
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
    rt.update(|window, _| window.landing.new_worktree = Some(intent()));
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
        fixtures::reads_branch(window, &Outlook::Local, &association, "main");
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
        pressed(&mut rt, Key::Text("n".to_owned()), mods);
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
    assert_eq!(element(&rt, "sidebar-new-session").role, "button");
    press(&mut rt, "sidebar-new-session");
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
