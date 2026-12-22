//! `/connect`'s list, at the Landing's reading of its machine and in the Sidebar's head: where it opens, what a choice
//! moves and refuses, and where the keys go as it closes.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::keys::KeySurface;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    LandingChoice, LandingMachine, Origin, PeerCapability, PeerGrant, PostureCeiling, RemoteStatus,
};

use super::machine_key;
use crate::fixtures;
use crate::landing::MACHINE_KEY;
use crate::run::{Ask, Desktop, OwnAnswer, OwnRequest};
use crate::testing::{
    Opened, Opening, a11y_node, a11y_states, asked, chose_on, element, find, hand, hand_own, land,
    opens_in, press, rect, remembered, running, server, text_of, within,
};
use crate::window::Window;

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

fn hear(rt: &mut Runtime<Window>, remotes: &[(&str, RemoteStatus)]) {
    let remotes = remotes
        .iter()
        .map(|(name, status)| fixtures::remote(name, &format!("{name}-fp"), *status))
        .collect();
    land(rt, server(ManagedEvent::Remotes(remotes)));
    settle(rt);
}

/// A window on this machine's Landing, its Workspace resolved, `remotes` paired.
fn landed(remotes: &[(&str, RemoteStatus)]) -> Runtime<Window> {
    let Opened { mut rt, .. } = Opening::new().open();
    let _ = running(&mut rt);
    let root = fixtures::workspace();
    opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
    hear(&mut rt, remotes);
    rt
}

fn connect(rt: &mut Runtime<Window>) {
    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::ConnectOpen, tx));
    });
    settle(rt);
}

fn tap(rt: &mut Runtime<Window>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn open_a_session(rt: &mut Runtime<Window>) {
    rt.update(|window, _| {
        let session = fixtures::session();
        fixtures::open(window, fixtures::snapshot(&session, "Mend the gate"));
    });
    settle(rt);
}

#[test]
fn the_landing_says_its_machine_first_only_while_there_is_another_to_choose() {
    let mut rt = landed(&[]);
    assert!(find(&rt, MACHINE_KEY).is_none());
    let alone = rect(&rt, "reading-workspace").x;

    hear(&mut rt, &[("studio", RemoteStatus::Unavailable)]);
    assert_eq!(text_of(&rt, "reading-machine-text"), "This machine");
    assert!(rect(&rt, MACHINE_KEY).right() <= rect(&rt, "reading-workspace").x);

    hear(&mut rt, &[("studio", RemoteStatus::Revoked)]);
    assert!(find(&rt, MACHINE_KEY).is_none());
    assert_eq!(
        rect(&rt, "reading-workspace").x,
        alone,
        "nothing keeps its place"
    );
}

#[test]
fn the_reading_is_a_control_that_opens_the_list_where_it_stands_without_the_sidebar() {
    let mut rt = landed(&[("studio", RemoteStatus::Available)]);
    rt.update(|window, tx| window.toggle_sidebar(tx));
    settle(&mut rt);
    let reading = element(&rt, MACHINE_KEY);
    assert_eq!(reading.role, "button");
    assert_eq!(reading.label.as_deref(), Some("This machine"));
    assert!(!rt.state.panes.sidebar.is_open());

    press(&mut rt, MACHINE_KEY);
    settle(&mut rt);
    assert!(!rt.state.panes.sidebar.is_peeking(), "nothing is peeked");
    let tree = rt.accessibility_json();
    let node = a11y_node(&tree, MACHINE_KEY).expect("the reading is in the tree");
    assert!(a11y_states(node).contains(&"expanded"), "{node}");
    let own = element(&rt, &machine_key(&Origin::Local));
    assert!(own.focused, "the machine stood on is focused first");
    assert!(
        rect(&rt, &machine_key(&Origin::Local)).y < rect(&rt, &machine_key(&studio())).y,
        "this machine comes first"
    );
    for entry in ["machine-manage", "machine-pair-hint"] {
        assert!(find(&rt, entry).is_some(), "{entry} stays in reach");
    }

    tap(&mut rt, Key::Escape);
    assert!(rt.state.machine_choice.is_none());
    assert!(rt.state.composer.focused, "the keys are where they were");
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
}

#[test]
fn the_command_opens_the_same_list_at_the_reading() {
    let mut rt = landed(&[("studio", RemoteStatus::Available)]);
    connect(&mut rt);
    assert!(rt.state.choosing_machine_at_the_landing());
    assert!(!rt.state.sidebar.choosing_scope);
    press(&mut rt, &machine_key(&studio()));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &studio());
    assert_eq!(text_of(&rt, "reading-machine-text"), "On studio");
    assert!(rt.state.machine_choice.is_none());
    assert!(rt.state.composer.focused);
}

#[test]
fn the_sidebars_scopes_open_in_place_of_the_list_at_the_reading() {
    let mut rt = landed(&[("studio", RemoteStatus::Available)]);
    connect(&mut rt);
    assert!(rt.state.choosing_machine_at_the_landing());
    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::SidebarScopeChoose, tx));
    });
    settle(&mut rt);
    assert!(rt.state.sidebar.choosing_scope);
    assert!(rt.state.machine_choice.is_none());
}

#[test]
fn the_keyboard_opens_the_list_from_the_reading_and_is_returned_to_it() {
    let mut rt = landed(&[("studio", RemoteStatus::Available)]);
    rt.update(|window, tx| {
        window.composer.focused = false;
        tx.focus(MACHINE_KEY, true);
    });
    settle(&mut rt);
    assert!(element(&rt, MACHINE_KEY).focused);

    tap(&mut rt, Key::Enter);
    assert!(rt.state.choosing_machine_at_the_landing());
    tap(&mut rt, Key::Escape);
    assert!(rt.state.machine_choice.is_none());
    assert!(element(&rt, MACHINE_KEY).focused);

    tap(&mut rt, Key::Enter);
    press(&mut rt, &machine_key(&studio()));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &studio());
    assert!(element(&rt, MACHINE_KEY).focused, "and after a choice too");
}

/// A window as [`landed`] opens one, and what it asks of its run.
fn told(remotes: &[(&str, RemoteStatus)]) -> (Runtime<Window>, Replies<Desktop>) {
    let Opened { mut rt, .. } = Opening::new().open();
    let replies = running(&mut rt);
    let root = fixtures::workspace();
    opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
    hear(&mut rt, remotes);
    (rt, replies)
}

/// Chooses studio in the list, and whether it is asked again how it stands.
fn choose_studio(rt: &mut Runtime<Window>, replies: &mut Replies<Desktop>) -> bool {
    asked(replies);
    press(rt, &machine_key(&studio()));
    settle(rt);
    asked(replies).into_iter().any(|ask| {
        matches!(ask, Ask::Own(OwnRequest::AskChosenRemote { remote, .. }) if remote == "studio")
    })
}

/// Studio answers as of `answered`, or could not be asked.
fn answers(rt: &mut Runtime<Window>, answered: Option<RemoteStatus>) {
    hand_own(
        rt,
        OwnAnswer::ChosenRemoteAnswered {
            fingerprint: "studio-fp".to_owned(),
            answered,
        },
    );
    settle(rt);
}

/// The list stands open at the Landing, saying `why` on `name`'s row.
fn refused_on_its_row(rt: &Runtime<Window>, name: &str, why: &str) {
    let key = machine_key(&Origin::Remote(name.to_owned()));
    let said = element(rt, &key).label.unwrap_or_default();
    assert!(said.starts_with(why), "{name}: {said}");
    assert!(!said.contains("version"), "{said}");
    assert!(rt.state.choosing_machine_at_the_landing(), "the list stays");
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
}

#[test]
fn a_machine_chosen_is_remembered_even_where_the_landing_already_stands_on_it() {
    let (mut rt, mut replies) = told(&[("studio", RemoteStatus::Available)]);
    for (origin, machine) in [
        (Origin::Local, LandingMachine::ThisMachine),
        (
            studio(),
            LandingMachine::Remote {
                fingerprint: "studio-fp".to_owned(),
            },
        ),
    ] {
        connect(&mut rt);
        asked(&mut replies);
        press(&mut rt, &machine_key(&origin));
        settle(&mut rt);
        assert_eq!(remembered(&mut replies), [LandingChoice::Machine(machine)]);
    }
}

#[test]
fn a_machine_that_ended_the_pairing_is_refused_on_its_row_at_once() {
    let (mut rt, mut replies) = told(&[("studio", RemoteStatus::Revoked)]);
    // With no other machine to choose the landing says none, so the list opens in the sidebar.
    connect(&mut rt);
    assert!(!choose_studio(&mut rt, &mut replies));
    let said = element(&rt, &machine_key(&studio()))
        .label
        .unwrap_or_default();
    assert!(said.starts_with("studio removed this machine."), "{said}");
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
}

#[test]
fn a_machine_too_old_is_asked_again_and_refused_as_it_answers() {
    for (known, answered, why) in [
        (
            RemoteStatus::Behind,
            RemoteStatus::Behind,
            "studio runs an older Shaman.",
        ),
        (
            RemoteStatus::Behind,
            RemoteStatus::Ahead,
            "Update Shaman on this machine to reach studio.",
        ),
        (
            RemoteStatus::Ahead,
            RemoteStatus::Revoked,
            "studio removed this machine.",
        ),
    ] {
        let (mut rt, mut replies) = told(&[("studio", known), ("laptop", RemoteStatus::Available)]);
        connect(&mut rt);
        assert!(choose_studio(&mut rt, &mut replies), "it is asked again");
        let said = element(&rt, &machine_key(&studio())).label;
        assert_eq!(said.as_deref(), Some("studio, Checking…"));
        assert!(!choose_studio(&mut rt, &mut replies), "once is enough");

        answers(&mut rt, Some(answered));
        refused_on_its_row(&rt, "studio", why);
    }
}

#[test]
fn a_machine_updated_since_is_begun_on_as_it_answers() {
    for known in [RemoteStatus::Behind, RemoteStatus::Ahead] {
        let (mut rt, mut replies) = told(&[("studio", known), ("laptop", RemoteStatus::Available)]);
        connect(&mut rt);
        assert!(choose_studio(&mut rt, &mut replies), "it is asked again");
        answers(&mut rt, Some(RemoteStatus::Available));
        assert_eq!(rt.state.model.landing_origin(), &studio());
        assert!(rt.state.machine_choice.is_none());
        assert_eq!(text_of(&rt, "reading-machine-text"), "On studio");
        assert!(rt.state.composer.focused);
    }
}

/// Where the check can't be made, what was last known of the machine says why.
#[test]
fn a_machine_too_old_that_could_not_be_asked_is_refused_by_what_was_known() {
    let (mut rt, mut replies) = told(&[
        ("studio", RemoteStatus::Behind),
        ("laptop", RemoteStatus::Available),
    ]);
    connect(&mut rt);
    assert!(choose_studio(&mut rt, &mut replies), "it is asked again");
    answers(&mut rt, None);
    refused_on_its_row(&rt, "studio", "studio runs an older Shaman.");
}

#[test]
fn an_answer_to_a_choice_let_go_of_moves_nothing() {
    let closed = |rt: &mut Runtime<Window>| tap(rt, Key::Escape);
    let reopened = |rt: &mut Runtime<Window>| {
        tap(rt, Key::Escape);
        connect(rt);
    };
    let chose_another = |rt: &mut Runtime<Window>| {
        press(rt, &machine_key(&Origin::Remote("gone".to_owned())));
        settle(rt);
    };
    let chose_this_machine = |rt: &mut Runtime<Window>| {
        press(rt, &machine_key(&Origin::Local));
        settle(rt);
    };
    let let_go: [fn(&mut Runtime<Window>); 4] =
        [closed, reopened, chose_another, chose_this_machine];
    for (at, let_go) in let_go.into_iter().enumerate() {
        let (mut rt, mut replies) = told(&[
            ("studio", RemoteStatus::Behind),
            ("gone", RemoteStatus::Revoked),
            ("laptop", RemoteStatus::Available),
        ]);
        connect(&mut rt);
        assert!(choose_studio(&mut rt, &mut replies), "it is asked again");
        let_go(&mut rt);
        answers(&mut rt, Some(RemoteStatus::Available));
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local, "{at}");
    }
}

/// Where access is paused, or its Sessions may not be operated, the machine is the one reading left, and the way to
/// choose another.
#[test]
fn a_landing_with_no_session_to_begin_says_its_machine_alone_and_opens_the_list() {
    for grant in [
        PeerGrant::new([], PostureCeiling::Unrestricted),
        PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Unrestricted),
    ] {
        let mut rt = landed(&[("studio", RemoteStatus::Available)]);
        rt.update(|window, _| window.move_landing(studio()));
        let withheld = fixtures::granting("studio", grant);
        land(&mut rt, server(ManagedEvent::Remotes(vec![withheld])));
        settle(&mut rt);
        assert!(rt.state.model.why_no_composer().is_some());
        assert_eq!(text_of(&rt, "reading-machine-text"), "On studio");
        assert!(
            find(&rt, "reading-workspace").is_none(),
            "the rest say nothing"
        );
        assert_eq!(
            within(&rt, "landing-readings")
                .iter()
                .filter(|shown| shown.key.as_deref().is_some_and(|key| {
                    key.starts_with("reading-") && !key.starts_with("reading-machine")
                }))
                .count(),
            0
        );

        press(&mut rt, MACHINE_KEY);
        settle(&mut rt);
        assert!(rt.state.choosing_machine_at_the_landing());
        press(&mut rt, &machine_key(&Origin::Local));
        settle(&mut rt);
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert!(find(&rt, "reading-resolving").is_some());
    }
}

#[test]
fn a_machine_out_of_reach_is_begun_on() {
    let mut rt = landed(&[("silent", RemoteStatus::Unavailable)]);
    connect(&mut rt);
    let silent = Origin::Remote("silent".to_owned());
    press(&mut rt, &machine_key(&silent));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &silent);
    assert_eq!(text_of(&rt, "reading-machine-text"), "On silent");
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: silent.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    hand(&mut rt, RuntimeEvent::GraceElapsed(silent));
    settle(&mut rt);
    assert!(
        within(&rt, "landing").iter().any(|shown| shown
            .text
            .as_deref()
            .is_some_and(|text| text.contains("silent is unreachable"))),
        "the landing says so"
    );
}

#[test]
fn inside_a_session_the_list_opens_in_the_sidebar_and_a_choice_leaves_it_for_the_landing() {
    for chosen in [Origin::Local, studio()] {
        let mut rt = landed(&[("studio", RemoteStatus::Available)]);
        rt.update(|window, tx| window.toggle_sidebar(tx));
        open_a_session(&mut rt);
        connect(&mut rt);
        assert!(rt.state.choosing_machine_in_the_sidebar());
        assert!(rt.state.panes.sidebar.is_peeking());

        press(&mut rt, &machine_key(&chosen));
        settle(&mut rt);
        assert_eq!(rt.state.model.landing_origin(), &chosen);
        assert!(rt.state.model.open().route().is_none());
        assert!(find(&rt, "landing").is_some());
        assert!(!rt.state.panes.sidebar.is_peeking());
        assert!(rt.state.composer.focused);
    }
}

#[test]
fn a_choice_leaves_a_session_still_being_created_for_the_landing() {
    for chosen in [Origin::Local, studio()] {
        let mut rt = landed(&[("studio", RemoteStatus::Available)]);
        tap(&mut rt, Key::Text("Mend the gate".to_owned()));
        tap(&mut rt, Key::Enter);
        assert!(rt.state.model.provisional().is_some());
        connect(&mut rt);
        press(&mut rt, &machine_key(&chosen));
        settle(&mut rt);
        assert_eq!(rt.state.model.landing_origin(), &chosen);
        assert!(rt.state.model.landing_is_shown());
        assert!(find(&rt, "landing").is_some());
    }
}

#[test]
fn over_the_metrics_the_list_opens_in_the_sidebar_and_a_choice_shows_the_landing() {
    for chosen in [Origin::Local, studio()] {
        let mut rt = landed(&[("studio", RemoteStatus::Available)]);
        rt.update(|window, _| window.open_metrics());
        settle(&mut rt);
        connect(&mut rt);
        assert!(rt.state.choosing_machine_in_the_sidebar());
        press(&mut rt, &machine_key(&chosen));
        settle(&mut rt);
        assert_eq!(rt.state.model.landing_origin(), &chosen);
        assert!(!rt.state.metrics.is_open());
        assert!(find(&rt, "landing").is_some());
    }
}

#[test]
fn the_list_closes_with_the_reading_it_stands_at() {
    let mut rt = landed(&[("studio", RemoteStatus::Available)]);
    press(&mut rt, MACHINE_KEY);
    settle(&mut rt);
    assert!(rt.state.choosing_machine_at_the_landing());
    hear(&mut rt, &[]);
    assert!(rt.state.machine_choice.is_none());
    assert!(find(&rt, MACHINE_KEY).is_none());
    assert!(rt.state.composer.focused);
}

/// The loss can be heard of only after what it cost was.
#[test]
fn a_machine_lost_as_it_is_chosen_is_asked_where_it_would_begin_as_it_answers_again() {
    let (mut rt, mut replies) = told(&[("studio", RemoteStatus::Available)]);
    let asks_where = |replies: &mut Replies<Desktop>| {
        asked(replies).into_iter().find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                origin,
                surface: WorkspaceResolutionSurface::Landing,
                request_id,
                ..
            }) if origin == studio() => Some(request_id),
            _ => None,
        })
    };
    let answers = |rt: &mut Runtime<Window>, request_id, result| {
        hand(
            rt,
            RuntimeEvent::WorkspaceResolved {
                origin: studio(),
                surface: WorkspaceResolutionSurface::Landing,
                request_id,
                result,
            },
        );
        settle(rt);
    };
    rt.update(|window, _| chose_on(window, studio(), &fixtures::workspace()));
    asks_where(&mut replies);
    connect(&mut rt);
    press(&mut rt, &machine_key(&studio()));
    settle(&mut rt);
    let first = asks_where(&mut replies).expect("it is asked where it would begin");
    answers(&mut rt, first, Err("the connection was lost".to_owned()));

    let catalog = |rt: &mut Runtime<Window>, event| {
        hand(
            rt,
            RuntimeEvent::Catalog {
                origin: studio(),
                event,
            },
        );
        settle(rt);
    };
    catalog(
        &mut rt,
        ManagedEvent::Recovering(RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_millis(50),
            unreachable: None,
        }),
    );
    assert_eq!(asks_where(&mut replies), None, "nothing answers there");
    catalog(&mut rt, ManagedEvent::RemoteRecovered);
    let second = asks_where(&mut replies).expect("it is asked again");
    let root = fixtures::workspace();
    answers(
        &mut rt,
        second,
        Ok(fixtures::in_a_repository(&root, &root, "main")),
    );
    assert!(!rt.state.model.landing_is_being_found());
    assert_eq!(
        rt.state.model.composer_line(),
        None,
        "nor is it said to have failed"
    );
}
