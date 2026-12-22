//! `/connect`'s list, at the Landing's reading of its machine and in the Sidebar's head: where it opens, what a choice
//! moves and refuses, and where the keys go as it closes.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::keys::KeySurface;
use shaman_client_runtime::RuntimeEvent;
use shaman_protocol::{Origin, RemoteStatus};

use super::machine_key;
use crate::fixtures;
use crate::landing::MACHINE_KEY;
use crate::testing::{
    Opened, Opening, a11y_node, a11y_states, element, find, hand, land, opens_in, press, rect,
    running, server, text_of, within,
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

#[test]
fn a_machine_out_of_reach_is_begun_on_and_one_ended_or_too_old_is_refused_on_its_row() {
    let mut rt = landed(&[
        ("studio", RemoteStatus::Available),
        ("gone", RemoteStatus::Revoked),
        ("older", RemoteStatus::Behind),
        ("newer", RemoteStatus::Ahead),
        ("silent", RemoteStatus::Unavailable),
    ]);
    connect(&mut rt);
    for (name, why) in [
        ("gone", "gone removed this machine."),
        ("older", "older runs an older Shaman."),
        ("newer", "Update Shaman on this machine to reach newer."),
    ] {
        let key = machine_key(&Origin::Remote(name.to_owned()));
        press(&mut rt, &key);
        settle(&mut rt);
        let said = element(&rt, &key).label.unwrap_or_default();
        assert!(said.starts_with(why), "{name}: {said}");
        assert!(!said.contains("version"), "{said}");
        assert!(rt.state.choosing_machine_at_the_landing(), "the list stays");
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    }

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
