//! The Sidebar drawn headless from what its model lists, with no Server: each density's row as a reader sees it, the
//! settled shelf, the card a one-line row shows, the selector and the search, the menu a secondary press opens and
//! what its items ask of the run, the strip at the foot and the window's title. Rune's time is the `dt` each frame
//! passes; the moment the rows' ages and durations count to is the Sidebar's clock, which each test holds at
//! [`NOW`] and moves itself, and the scenes stamp their listings from.

use rune::{ElementInfo, Runtime};
use rune_kit::Kit;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::listing::ListingScope;
use shaman_client_model::sidebar::shelves::{SETTLED_SHELF_BATCH, SETTLED_SHELF_OPENING};
use shaman_client_runtime::Ask;
use shaman_protocol::SessionReference;

use super::*;
use crate::scenes::{SIDEBAR_ACTIVE, SIDEBAR_SETTLED};
use crate::testing::{Opening, asked, element, find, pose, press, rect, running, text_of};
use crate::theme::{self, Form, Theme};

/// The moment a test's Sidebar clock is held at as it opens, in the milliseconds a Session's timestamps count.
const NOW: u64 = 100 * 24 * 60 * 60 * 1_000;

/// The Sidebar's clock held at [`NOW`], answering what holds it, which a test moves without telling Rune.
fn holding_time(rt: &mut Runtime<Window>) -> std::rc::Rc<Cell<u64>> {
    let at = std::rc::Rc::new(Cell::new(NOW));
    let held = at.clone();
    rt.update(move |window, _| window.sidebar.clock = Clock::Held(held));
    at
}

/// The window posed in the scene `name`, its clock held, framed until its motion has settled.
fn posed(name: &str) -> Runtime<Window> {
    posed_holding(name).0
}

/// [`posed`], and what holds its clock.
fn posed_holding(name: &str) -> (Runtime<Window>, std::rc::Rc<Cell<u64>>) {
    let mut rt = Opening::new().open().rt;
    let at = holding_time(&mut rt);
    pose(&mut rt, name);
    settle(&mut rt);
    (rt, at)
}

/// A window whose run has begun, its clock held, posed in the scene `name`; and what it has asked of its run since.
fn running_posed(
    name: &str,
) -> (
    Runtime<Window>,
    shaman_client_runtime::Replies<crate::run::Desktop>,
) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    holding_time(&mut rt);
    pose(&mut rt, name);
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies)
}

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..6 {
        rt.frame(0.25);
    }
}

fn kit() -> Kit {
    theme::styles(Theme::NEUTRAL, Form::Light).kit
}

/// The Sessions the scene lists among the active, in the order they stand, the unreadable one last.
fn active(rt: &Runtime<Window>) -> Vec<SessionReference> {
    let settlement = rt.state.settlement();
    rt.state
        .model
        .sidebar()
        .active(settlement)
        .iter()
        .map(|row| row.reference().clone())
        .collect()
}

/// The key of the part `part` of the row of the `at`th active Session.
fn part(rt: &Runtime<Window>, at: usize, part: &str) -> String {
    format!("{}-{part}", key_of(&active(rt)[at]))
}

/// The scope of the Workspace the scenes' Sessions work in.
fn work(rt: &Runtime<Window>) -> ListingScope {
    rt.state
        .model
        .sidebar()
        .scopes()
        .into_iter()
        .find(|scope| scope_label(&rt.state, scope) == "work")
        .expect("the scenes' Workspace is offered")
}

/// Where the middle of an element stands from the top.
fn middle(element: &ElementInfo) -> f32 {
    element.rect[1] + element.rect[3] / 2.0
}

/// The rows the settled shelf shows, by their keys, top to bottom.
fn settled_rows(rt: &Runtime<Window>) -> Vec<String> {
    let settlement = rt.state.settlement();
    rt.state
        .model
        .sidebar()
        .settled(settlement)
        .iter()
        .map(|row| key_of(row.reference()))
        .filter(|key| find(rt, key).is_some())
        .collect()
}

// ---- Each density ----

#[test]
fn a_detailed_row_takes_three_lines_the_workspace_and_slot_the_title_then_the_checkout() {
    let rt = posed("sidebar-detailed");
    let (place, title, checkout, slot) = (
        element(&rt, &part(&rt, 1, "place")),
        element(&rt, &part(&rt, 1, "title")),
        element(&rt, &part(&rt, 1, "checkout")),
        element(&rt, &part(&rt, 1, "slot")),
    );
    assert!(middle(&place) < middle(&title) && middle(&title) < middle(&checkout));
    assert!(
        (middle(&slot) - middle(&place)).abs() < 1.0,
        "the right slot on the Workspace's line"
    );
    assert!(slot.rect[0] > place.rect[0] + place.rect[2]);
    assert_eq!(slot.text.as_deref(), Some("Needs approval"));
    assert!(checkout.rect[3] > 0.0);
}

#[test]
fn a_balanced_row_takes_two_lines_the_title_then_workspace_checkout_and_slot() {
    let rt = posed("sidebar-balanced");
    let (place, title, checkout, slot) = (
        element(&rt, &part(&rt, 1, "place")),
        element(&rt, &part(&rt, 1, "title")),
        element(&rt, &part(&rt, 1, "checkout")),
        element(&rt, &part(&rt, 1, "slot")),
    );
    assert!(middle(&title) < middle(&place));
    for (name, on) in [("checkout", &checkout), ("slot", &slot)] {
        assert!(
            (middle(on) - middle(&place)).abs() < 1.5,
            "the {name} on the Workspace's line"
        );
    }
    assert!(place.rect[0] < checkout.rect[0] && checkout.rect[0] < slot.rect[0]);
}

#[test]
fn a_compact_row_takes_one_line_mark_title_workspace_and_a_duration_or_an_age() {
    let rt = posed("sidebar-compact");
    let row = element(&rt, &key_of(&active(&rt)[0]));
    let keys = ["mark", "title", "place", "slot"].map(|name| element(&rt, &part(&rt, 0, name)));
    for (at, element) in keys.iter().enumerate() {
        assert!(
            (middle(element) - middle(&row)).abs() < 1.5,
            "part {at} on the row's one line"
        );
    }
    assert!(
        keys.windows(2)
            .all(|pair| pair[0].rect[0] < pair[1].rect[0])
    );
    // Working counts how long, without the word; a quieter row says its age.
    assert_eq!(text_of(&rt, &part(&rt, 0, "slot")), "4m");
    assert_eq!(text_of(&rt, &part(&rt, 4, "slot")), "2m");
    assert!(find(&rt, &part(&rt, 0, "rail")).is_none(), "and no Rail");
    assert!(find(&rt, &part(&rt, 0, "checkout")).is_none());
    assert!(row.rect[3] <= 30.0, "one slim line: {:?}", row.rect);
}

#[test]
fn a_compact_row_names_its_workspace_only_where_the_scope_ranges_past_one() {
    let mut rt = posed("sidebar-compact");
    assert!(find(&rt, &part(&rt, 0, "place")).is_some());
    let workspace = work(&rt);
    rt.update(move |window, _| window.choose_scope(workspace));
    settle(&mut rt);
    assert!(find(&rt, &part(&rt, 0, "place")).is_none());
}

#[test]
fn detailed_and_balanced_keep_the_rail_and_the_standings_word_in_its_colour() {
    let kit = kit();
    for scene in ["sidebar-detailed", "sidebar-balanced"] {
        let rt = posed(scene);
        for (at, colour) in [
            (0, kit.c.info.icon),
            (1, kit.c.warning.icon),
            (2, kit.c.danger.icon),
            (3, kit.c.info.icon),
        ] {
            let rail = element(&rt, &part(&rt, at, "rail"));
            assert_eq!(rail.fill, colour, "{scene}: row {at}'s Rail");
            assert_eq!(
                element(&rt, &part(&rt, at, "slot")).text_color,
                Some(colour),
                "{scene}: row {at}'s word"
            );
        }
        let quiet = element(&rt, &part(&rt, 4, "rail"));
        assert_ne!(
            quiet.fill, kit.c.info.icon,
            "{scene}: a row with no Standing draws its Rail in none"
        );
    }
}

#[test]
fn working_and_monitoring_rails_fade_in_and_out_over_four_seconds_while_others_hold_steady() {
    for scene in ["sidebar-detailed", "sidebar-balanced"] {
        let mut rt = Opening::new().open().rt;
        holding_time(&mut rt);
        pose(&mut rt, scene);

        let working = part(&rt, 0, "rail");
        let approval = part(&rt, 1, "rail");
        let failed = part(&rt, 2, "rail");
        let monitoring = part(&rt, 3, "rail");
        let quiet = part(&rt, 4, "rail");

        // Starts at full strength, matching the TUI's working Rail fade.
        let at_start = element(&rt, &working);
        assert!(at_start.loop_phase.is_some(), "{scene}: Working Rail loops");
        assert!(
            (at_start.opacity - 1.0).abs() < 0.02,
            "{scene}: starts at full opacity, got {}",
            at_start.opacity
        );
        assert!(
            element(&rt, &monitoring).loop_phase.is_some(),
            "{scene}: Monitoring Rail loops as a Working one does"
        );
        // The Rails of Sessions with nothing running hold steady.
        for steady in [&approval, &failed, &quiet] {
            let rail = element(&rt, steady);
            assert_eq!(rail.loop_phase, None, "{scene}: {steady} does not loop");
            assert!(
                (rail.opacity - 1.0).abs() < 0.01,
                "{scene}: {steady} stays at full opacity, got {}",
                rail.opacity
            );
        }

        // Two seconds in: faded to half opacity.
        rt.frame(2.0);
        let at_trough = element(&rt, &working);
        assert!(
            (at_trough.opacity - 0.5).abs() < 0.02,
            "{scene}: fades to half opacity at 2s, got {}",
            at_trough.opacity
        );
        assert!(
            (element(&rt, &monitoring).opacity - at_trough.opacity).abs() < 0.02,
            "{scene}: Monitoring Rail fades in step with a Working one"
        );

        // Two seconds back (4s total): back to full opacity.
        rt.frame(2.0);
        let at_peak = element(&rt, &working);
        assert!(
            (at_peak.opacity - 1.0).abs() < 0.02,
            "{scene}: returns to full opacity at 4s, got {}",
            at_peak.opacity
        );
    }
}

/// A Session may work for hours, so its Rail's fade wakes the window by a timer rather than drawing every frame the
/// display has.
#[test]
fn a_working_rail_does_not_draw_at_the_displays_rate() {
    for scene in ["sidebar-detailed", "sidebar-balanced"] {
        let rt = posed(scene);
        assert!(
            element(&rt, &part(&rt, 0, "rail")).loop_phase.is_some(),
            "{scene}: the Rail fades"
        );
        assert!(!rt.animating, "{scene}: asks for every display frame");
        let wake = rt.next_wake().expect("the fade wakes the window");
        assert!(
            wake.as_secs_f32() > 1.0 / 60.0 && wake.as_secs_f32() < 1.0 / 20.0,
            "{scene}: wakes in {wake:?}"
        );
    }
}

#[test]
fn working_rail_respects_reduced_motion_and_restarts_with_each_working_stretch() {
    let mut rt = Opening::new().open().rt;
    holding_time(&mut rt);
    pose(&mut rt, "sidebar-detailed");
    let first = active(&rt)[0].clone();
    let rail_key = format!("{}-rail", key_of(&first));

    // Under Reduce Motion, the Working Rail holds full opacity instead of fading.
    rt.set_system_reduced_motion(true);
    rt.frame(2.0);
    assert!(
        (element(&rt, &rail_key).opacity - 1.0).abs() < 0.01,
        "reduced motion holds the Rail at full opacity"
    );

    // Turning Reduce Motion back off at t = 2s reveals the fade at its trough (0.5), then stopping work drops it.
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(
        (element(&rt, &rail_key).opacity - 0.5).abs() < 0.02,
        "reaches trough before stopping, got {}",
        element(&rt, &rail_key).opacity
    );
    let session_id = first.session_id;
    rt.update(move |window, _| {
        window.model.sidebar_mut().take_catalog_event(
            &shaman_protocol::Origin::Local,
            &shaman_client_model::events::ManagedEvent::SessionWorkingChanged(
                shaman_protocol::SessionWorkingChanged {
                    session_id,
                    working_since: None,
                },
            ),
        );
    });
    rt.frame(0.0);
    let stopped = element(&rt, &rail_key);
    assert_eq!(
        stopped.loop_phase, None,
        "stopping work drops the fade loop"
    );
    assert!(
        (stopped.opacity - 1.0).abs() < 0.01,
        "stopped Rail returns to steady full opacity"
    );

    // Advance time while idle, then start a fresh Working stretch: the fade restarts at full strength.
    rt.frame(1.5);
    rt.update(move |window, _| {
        window.model.sidebar_mut().take_catalog_event(
            &shaman_protocol::Origin::Local,
            &shaman_client_model::events::ManagedEvent::SessionWorkingChanged(
                shaman_protocol::SessionWorkingChanged {
                    session_id,
                    working_since: Some(SessionTimestamp(NOW + 5_000)),
                },
            ),
        );
    });
    rt.frame(0.0);
    let restarted = element(&rt, &rail_key);
    assert!(
        restarted.loop_phase.is_some(),
        "new Working stretch fades again"
    );
    assert!(
        (restarted.opacity - 1.0).abs() < 0.02,
        "new Working stretch restarts at full opacity, got {}",
        restarted.opacity
    );
    rt.frame(2.0);
    assert!(
        (element(&rt, &rail_key).opacity - 0.5).abs() < 0.02,
        "new Working stretch reaches half opacity at 2s"
    );
}

#[test]
fn unreachable_remotes_working_rail_holds_steady_until_recovered() {
    use shaman_client_runtime::RuntimeEvent;
    use shaman_protocol::Origin;

    let (mut rt, _) = running_posed("sidebar-remote");
    let studio = Origin::Remote("studio".to_owned());
    let first = active(&rt)[0].clone();
    let rail_key = format!("{}-rail", key_of(&first));
    assert!(
        element(&rt, &rail_key).loop_phase.is_some(),
        "reachable Remote Working Rail fades"
    );

    // While studio is unreachable, its cached row is dimmed and its Rail holds steady rather than fading.
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: shaman_managed_client::ManagedEvent::Recovering(
                shaman_managed_client::RecoveryStatus {
                    attempt: 1,
                    retry_in: std::time::Duration::from_millis(50),
                    unreachable: None,
                },
            ),
        },
    );
    rt.frame(0.0);
    assert_eq!(
        element(&rt, &rail_key).loop_phase,
        None,
        "unreachable Remote Working Rail does not fade"
    );

    // Once studio recovers, the Working Rail resumes fading.
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio,
            event: shaman_managed_client::ManagedEvent::RemoteRecovered,
        },
    );
    rt.frame(0.0);
    assert!(
        element(&rt, &rail_key).loop_phase.is_some(),
        "recovered Remote Working Rail fades again"
    );
}

#[test]
fn settled_rows_are_one_slim_line_under_the_heading_at_every_density() {
    for scene in ["sidebar-detailed", "sidebar-balanced", "sidebar-compact"] {
        let mut rt = posed(scene);
        press(&mut rt, "settled-heading");
        settle(&mut rt);
        let heading = rect(&rt, "settled-heading");
        let rows = settled_rows(&rt);
        assert!(!rows.is_empty(), "{scene}");
        for key in rows {
            let row = rect(&rt, &key);
            assert!(
                row.y >= heading.bottom(),
                "{scene}: {key} under the heading"
            );
            assert!(row.h <= 30.0, "{scene}: {key} one slim line: {row:?}");
            assert!(
                find(&rt, &format!("{key}-rail")).is_none(),
                "{scene}: no Rail"
            );
        }
    }
}

// ---- The card a one-line row shows ----

#[test]
fn a_compact_row_shows_a_card_while_the_pointer_rests_on_it() {
    let mut rt = posed("sidebar-compact");
    assert!(find(&rt, "session-card").is_none());
    let row = key_of(&active(&rt)[1]);
    let (x, y) = rt.find(&row).expect("the row");
    rt.pointer_move(x, y);
    settle(&mut rt);
    let title = element(&rt, "session-card-title");
    assert_eq!(title.text.as_deref(), Some(SIDEBAR_ACTIVE[1].0));
    let card = rect(&rt, "session-card");
    assert!(
        title.rect[0] + title.rect[2] <= card.right(),
        "within the card: {:?} in {card:?}",
        title.rect
    );
    let one_line = element(&rt, &part(&rt, 1, "title")).rect[3];
    assert!(
        title.rect[3] >= 2.0 * one_line,
        "a Title longer than the card is wide, which it wraps onto lines of their own: {:?}",
        title.rect
    );
    assert!(!title.text_cut, "the whole Title");
    assert_eq!(text_of(&rt, "session-card-standing"), "Needs approval");
    assert_eq!(text_of(&rt, "session-card-place"), "work");
    assert!(find(&rt, "session-card-checkout").is_some());
    assert_eq!(text_of(&rt, "session-card-moved"), "Last moved 2m ago");
    let card = rect(&rt, "session-card");
    assert!(
        card.x >= rect(&rt, &row).right(),
        "beside the row: {card:?}"
    );
    // Leaving the row puts the card away.
    rt.pointer_move(x + 600.0, y + 300.0);
    settle(&mut rt);
    assert!(find(&rt, "session-card").is_none());
}

#[test]
fn no_other_density_shows_a_card() {
    let mut rt = posed("sidebar-detailed");
    let (x, y) = rt.find(&key_of(&active(&rt)[1])).expect("the row");
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(find(&rt, "session-card").is_none());
}

// ---- A Title and its marker ----

#[test]
fn unreadable_follows_a_title_and_is_never_cut_the_title_is_cut_instead() {
    for scene in ["sidebar-detailed", "sidebar-balanced", "sidebar-compact"] {
        let mut rt = posed(scene);
        // A Sidebar narrower than the Title and its marker together.
        rt.update(|window, _| window.panes.sidebar.set_width(240.0));
        settle(&mut rt);
        let unreadable = active(&rt).len() - 1;
        let title = element(&rt, &part(&rt, unreadable, "title"));
        let marker = element(&rt, &part(&rt, unreadable, "unreadable"));
        let name = rect(&rt, &part(&rt, unreadable, "name"));
        assert_eq!(marker.text.as_deref(), Some("[unreadable]"), "{scene}");
        assert!(
            marker.rect[0] >= title.rect[0] + title.rect[2],
            "{scene}: after the Title"
        );
        assert!(
            marker.rect[0] + marker.rect[2] <= name.right() + 0.5,
            "{scene}: whole"
        );
        assert!(title.text_cut, "{scene}: the Title is cut");
        assert!(!marker.text_cut, "{scene}: the marker is not");
    }
}

// ---- Scope and search ----

#[test]
fn with_no_remote_paired_the_selector_offers_all_workspaces_and_each_workspace_alone() {
    let mut rt = posed("sidebar-detailed");
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "All workspaces");
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    let workspace = work(&rt);
    for (key, said) in [
        ("scope-all-workspaces".to_owned(), "All workspaces"),
        (head::scope_key(&workspace), "work"),
    ] {
        assert_eq!(element(&rt, &key).label.as_deref(), Some(said), "{key}");
    }
    assert!(find(&rt, "scope-this-machine").is_none());
    press(&mut rt, &head::scope_key(&workspace));
    settle(&mut rt);
    assert_eq!(rt.state.model.sidebar().scope(), &workspace);
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "work");
    assert!(
        find(&rt, "scope-all-workspaces").is_none(),
        "the menu closes"
    );
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    press(&mut rt, "scope-all-workspaces");
    settle(&mut rt);
    assert_eq!(
        rt.state.model.sidebar().scope(),
        &ListingScope::AllWorkspaces
    );
}

#[test]
fn narrowing_to_a_workspace_lists_only_its_sessions() {
    let mut rt = posed("sidebar-detailed");
    let elsewhere = crate::fixtures::session();
    let mut elsewhere_listed =
        crate::fixtures::listed_at(&elsewhere, "Somewhere else", SessionTimestamp(NOW));
    let other = std::path::PathBuf::from(if cfg!(windows) {
        r"C:\Users\someone\other"
    } else {
        "/Users/someone/other"
    });
    crate::fixtures::summary_of(&mut elsewhere_listed)
        .session
        .workspace = shaman_protocol::Workspace::directory(other);
    rt.update(move |window, _| {
        let mut listed = window
            .model
            .sidebar()
            .sessions()
            .into_iter()
            .map(|session| (**session).clone())
            .collect::<Vec<_>>();
        listed.push(elsewhere_listed.clone());
        crate::fixtures::listing(window, listed);
    });
    settle(&mut rt);
    let key = key_of(&rt.state.model.on_landing_origin(elsewhere.id));
    assert!(find(&rt, &key).is_some());
    let work = work(&rt);
    rt.update(move |window, _| window.choose_scope(work));
    settle(&mut rt);
    assert!(
        find(&rt, &key).is_none(),
        "another Workspace's Session leaves"
    );
    assert!(find(&rt, &key_of(&active(&rt)[0])).is_some());
}

#[test]
fn a_search_narrows_by_title_and_lays_both_shelves_down() {
    let mut rt = posed("sidebar-detailed");
    press(&mut rt, "sidebar-search");
    rt.paste("RELAY");
    settle(&mut rt);
    assert_eq!(rt.state.sidebar.search.text, "RELAY");
    let shown = active(&rt)
        .iter()
        .filter(|reference| find(&rt, &key_of(reference)).is_some())
        .count();
    assert_eq!(shown, 1, "only the Title carrying it");
    assert!(find(&rt, &key_of(&active(&rt)[1])).is_some());
    assert!(find(&rt, "settled-heading").is_none());
    assert!(find(&rt, "show-more").is_none());
    rt.update(|window, _| window.sidebar.search = rune::TextEdit::new("nothing at all"));
    settle(&mut rt);
    assert_eq!(text_of(&rt, "sessions-empty"), words::NO_MATCH);
}

// ---- The shelf ----

#[test]
fn the_shelf_opens_on_its_first_rows_and_ends_in_show_n_more() {
    let mut rt = posed("sidebar-detailed");
    // A window tall enough for the whole shelf.
    rt.set_viewport((1280.0, 1600.0), 1.0);
    settle(&mut rt);
    assert!(settled_rows(&rt).is_empty());
    let heading = element(&rt, "settled-heading");
    assert_eq!(heading.role, "button");
    assert_eq!(heading.label, Some(format!("Settled, {SIDEBAR_SETTLED}")));
    assert!(rect(&rt, "session-list").bottom() - rect(&rt, "settled-heading").bottom() < 12.0);
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    assert_eq!(settled_rows(&rt).len(), SETTLED_SHELF_OPENING);
    let hidden = SIDEBAR_SETTLED - SETTLED_SHELF_OPENING;
    assert_eq!(
        said(&rt, "show-more"),
        format!("Show {} more", hidden.min(SETTLED_SHELF_BATCH))
    );
    let last = rect(&rt, &settled_rows(&rt)[SETTLED_SHELF_OPENING - 1]);
    assert!(
        rect(&rt, "show-more").y >= last.bottom(),
        "at the shelf's end"
    );
    press(&mut rt, "show-more");
    settle(&mut rt);
    assert_eq!(settled_rows(&rt).len(), SIDEBAR_SETTLED);
    assert!(find(&rt, "show-more").is_none(), "the whole shelf is up");
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    assert!(settled_rows(&rt).is_empty());
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    assert_eq!(settled_rows(&rt).len(), SIDEBAR_SETTLED);
}

#[test]
fn a_short_window_scrolls_to_the_first_two_rows_when_the_shelf_opens() {
    let mut rt = posed("sidebar-detailed");
    rt.set_viewport((1280.0, 570.0), 1.0);
    settle(&mut rt);
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    let list = rect(&rt, "session-list");
    assert!(rect(&rt, "settled-heading").y >= list.y);
    assert!(rect(&rt, &settled_rows(&rt)[1]).bottom() <= list.bottom());
}

#[test]
fn the_open_session_has_one_row_even_beyond_the_walked_shelf() {
    let mut rt = posed("sidebar-detailed");
    let deep = rt
        .state
        .model
        .sidebar()
        .settled(rt.state.settlement())
        .last()
        .unwrap()
        .reference()
        .clone();
    let key = key_of(&deep);
    rt.update(move |window, _| window.open_session(deep));
    settle(&mut rt);
    assert_eq!(settled_rows(&rt), [key.as_str()]);
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    let rows = settled_rows(&rt);
    assert_eq!(rows.len(), SETTLED_SHELF_OPENING + 1);
    assert_eq!(rows.last(), Some(&key));
    assert_eq!(
        said(&rt, "show-more"),
        format!("Show {} more", SIDEBAR_SETTLED - rows.len())
    );
}

// ---- The pointer ----

#[test]
fn a_press_opens_a_rows_session_and_fills_its_row() {
    let mut rt = posed("sidebar-detailed");
    let kit = kit();
    let second = active(&rt)[1].clone();
    assert_eq!(element(&rt, &key_of(&active(&rt)[0])).fill, kit.c.layer_03);
    press(&mut rt, &key_of(&second));
    settle(&mut rt);
    assert_eq!(rt.state.model.open().route(), Some(&second));
    assert_eq!(element(&rt, &key_of(&second)).fill, kit.c.layer_03);
    assert_ne!(element(&rt, &key_of(&active(&rt)[0])).fill, kit.c.layer_03);
}

/// What a menu's item keyed `key` says.
fn said(rt: &Runtime<Window>, key: &str) -> String {
    element(rt, key)
        .label
        .unwrap_or_else(|| panic!("{key:?} says nothing"))
}

/// A secondary press on the element keyed `key`.
fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
}

#[test]
fn a_secondary_press_on_a_row_offers_open_settle_rename_icon_and_delete() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    let second = active(&rt)[1].clone();
    secondary_press(&mut rt, &key_of(&second));
    assert_eq!(said(&rt, "row-menu-open"), words::OPEN);
    assert_eq!(said(&rt, "row-menu-settle"), words::SETTLE);
    assert_eq!(said(&rt, "row-menu-rename"), words::RENAME);
    assert_eq!(said(&rt, "row-menu-icon"), words::CHOOSE_ICON);
    assert_eq!(said(&rt, "row-menu-delete"), words::DELETE);
    press(&mut rt, "row-menu-settle");
    settle(&mut rt);
    assert!(rt.state.sidebar.menu.is_none(), "the menu closes");
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::SettleSession { session, settled: true })
                if *session == second
        )),
        "the run is asked to settle it"
    );
    secondary_press(&mut rt, &key_of(&second));
    press(&mut rt, "row-menu-open");
    settle(&mut rt);
    assert_eq!(rt.state.model.open().route(), Some(&second));
}

#[test]
fn a_settled_row_offers_unsettle() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    let first = settled_rows(&rt)[0].clone();
    secondary_press(&mut rt, &first);
    assert_eq!(said(&rt, "row-menu-settle"), words::UNSETTLE);
    let _ = asked(&mut replies);
    press(&mut rt, "row-menu-settle");
    settle(&mut rt);
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Model(ClientTransition::SettleSession { settled: false, .. })
    )));
}

#[test]
fn an_unreadable_row_offers_delete_alone_and_opens_nothing() {
    let mut rt = posed("sidebar-detailed");
    let unreadable = active(&rt).last().cloned().expect("the unreadable row");
    let opened = rt.state.model.open().route().cloned();
    press(&mut rt, &key_of(&unreadable));
    assert_eq!(rt.state.model.open().route().cloned(), opened);
    secondary_press(&mut rt, &key_of(&unreadable));
    assert!(rt.state.sidebar.menu.is_some());
    assert_eq!(said(&rt, "row-menu-delete"), words::DELETE);
    for absent in [
        "row-menu-open",
        "row-menu-settle",
        "row-menu-rename",
        "row-menu-icon",
    ] {
        assert!(
            find(&rt, absent).is_none(),
            "unreadable row must not offer {absent}"
        );
    }
}

#[test]
fn a_rows_accessible_name_says_its_standing_in_words() {
    let mut rt = posed("sidebar-detailed");
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    let label = |at: usize| element(&rt, &key_of(&active(&rt)[at])).label;
    assert_eq!(
        label(1).as_deref(),
        Some(format!("{}, needs approval", SIDEBAR_ACTIVE[1].0).as_str())
    );
    assert_eq!(
        label(2).as_deref(),
        Some("Chase the flaky pairing test, failed")
    );
    assert_eq!(
        label(0).as_deref(),
        Some("Draw the Sidebar at three densities, working 4m")
    );
    assert_eq!(label(4).as_deref(), Some("Port the keymap to chords"));
    assert!(
        label(5).is_some_and(|label| label.ends_with(", unreadable")),
        "{:?}",
        label(5)
    );
    let row = element(&rt, &key_of(&active(&rt)[1]));
    assert_eq!(row.role, "button");
    assert_eq!(
        element(&rt, &settled_rows(&rt)[0]).label.as_deref(),
        Some("Settled work 1, settled")
    );
}

// ---- The foot and the title ----

#[test]
fn the_foot_names_a_channel_other_than_the_release_one_as_the_title_does() {
    let rt = posed("sidebar-detailed");
    assert_eq!(text_of(&rt, "channel-tag-name"), "debug");
    let foot = rect(&rt, "sidebar-foot");
    assert!(
        (foot.bottom() - rect(&rt, "sidebar-pane").bottom()).abs() < 0.5,
        "at the Sidebar's foot"
    );
    assert_eq!(window_title_of(&rt), "Shaman · debug");

    let mut rt = Opening::new()
        .on(shaman_managed_client::channel::Channel::RELEASE)
        .open()
        .rt;
    pose(&mut rt, "sidebar-detailed");
    settle(&mut rt);
    assert!(find(&rt, "sidebar-foot").is_some());
    assert!(
        find(&rt, "channel-tag").is_none(),
        "the release one is never named"
    );
    assert_eq!(window_title_of(&rt), "Shaman");
}

/// The window's title, as a screen reader is told it: the name of the tree's root, the window.
fn window_title_of(rt: &Runtime<Window>) -> String {
    let tree = rt.accessibility_json();
    assert_eq!(tree["role"], "window", "{tree:#}");
    tree["name"]
        .as_str()
        .unwrap_or_else(|| panic!("the window is named: {tree:#}"))
        .to_owned()
}

#[test]
fn the_window_title_names_any_channel_but_the_release_one() {
    use shaman_managed_client::channel::Channel;
    assert_eq!(
        window_title(&Channel::new("debug").unwrap()),
        "Shaman · debug"
    );
    assert_eq!(
        window_title(&Channel::new(Channel::RELEASE).unwrap()),
        "Shaman"
    );
}

#[test]
fn the_new_session_affordance_leaves_for_the_landing() {
    let mut rt = posed("sidebar-detailed");
    assert!(rt.state.model.open().route().is_some());
    let new = element(&rt, "new-session");
    assert_eq!(new.label.as_deref(), Some(head::NEW_SESSION));
    press(&mut rt, "new-session");
    settle(&mut rt);
    assert!(rt.state.model.open().route().is_none());
}

#[test]
fn a_sidebar_showing_live_work_draws_its_durations_again_as_time_passes() {
    let (mut rt, at) = posed_holding("sidebar-detailed");
    let tick = rt.state.timings.live_work_tick.as_secs_f64();
    let slot = part(&rt, 0, "slot");
    assert_eq!(text_of(&rt, &slot), "Working 4m");
    assert!(
        rt.wake_deadline().is_some(),
        "the window asks to be woken for the next tick"
    );
    // A minute passes, and Rune is told nothing of it but the frames it draws.
    at.set(NOW + 60_000);
    for _ in 0..3 {
        rt.frame(tick);
    }
    assert_eq!(text_of(&rt, &slot), "Working 5m", "drawn again on the tick");
}

#[test]
fn live_work_arms_a_wake_at_once_and_each_tick_arms_the_next() {
    let mut rt = Opening::new().open().rt;
    holding_time(&mut rt);
    // Posed and framed with no time passing: nothing has ticked yet, so the wake is the one the first poll arms.
    pose(&mut rt, "sidebar-detailed");
    let first = rt
        .wake_deadline()
        .expect("live work drawn arms a wake at once");
    let tick = rt.state.timings.live_work_tick.as_secs_f64();
    rt.frame(tick);
    let next = rt.wake_deadline().expect("the tick arms the next wake");
    assert!(next > first, "{next} after {first}");
}

#[test]
fn live_work_arriving_by_an_event_starts_the_tick_with_no_other_input() {
    let (mut rt, at) = posed_holding("sessions");
    let tick = rt.state.timings.live_work_tick.as_secs_f64();
    assert_eq!(rt.wake_deadline(), None, "nothing is live yet");
    let first = rt.state.model.sidebar().sessions()[0].reference().clone();
    // A Turn begins in the first Session, as its Server's catalog says, and nothing else happens.
    let session_id = first.session_id;
    rt.update(move |window, _| {
        window.model.sidebar_mut().take_catalog_event(
            &shaman_protocol::Origin::Local,
            &shaman_client_model::events::ManagedEvent::SessionWorkingChanged(
                shaman_protocol::SessionWorkingChanged {
                    session_id,
                    working_since: Some(SessionTimestamp(NOW - 10_000)),
                },
            ),
        );
    });
    rt.frame(0.0);
    let slot = format!("{}-slot", key_of(&first));
    assert_eq!(text_of(&rt, &slot), "Working 10s");
    assert!(
        rt.wake_deadline().is_some(),
        "the window asks to be woken, though nothing else will wake it"
    );
    // The frame that wake brings polls, and arms the tick.
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some(), "the tick is armed");
    at.set(NOW + 5_000);
    rt.frame(tick);
    assert_eq!(text_of(&rt, &slot), "Working 15s", "and the duration moves");
}

#[test]
fn a_sidebar_showing_no_live_work_is_not_drawn_again_as_time_passes() {
    let (mut rt, at) = posed_holding("sessions");
    let tick = rt.state.timings.live_work_tick.as_secs_f64();
    let first = rt
        .state
        .model
        .sidebar()
        .sessions()
        .first()
        .map(|session| key_of(session.reference()))
        .expect("a Session is listed");
    let slot = format!("{first}-slot");
    assert_eq!(text_of(&rt, &slot), "2m");
    at.set(NOW + 60 * 60_000);
    for _ in 0..3 {
        rt.frame(tick);
    }
    assert_eq!(text_of(&rt, &slot), "2m", "an age alone wakes nothing");
    assert_eq!(rt.wake_deadline(), None, "nor asks to be woken");
}

#[test]
fn a_sidebar_whose_pane_is_shut_is_not_drawn_again_for_its_live_work() {
    let (mut rt, at) = posed_holding("sidebar-detailed");
    let tick = rt.state.timings.live_work_tick.as_secs_f64();
    rt.update(|window, _| window.panes.sidebar.set_open(false));
    for _ in 0..8 {
        rt.frame(0.25);
    }
    assert!(!rt.state.sidebar.shows_live_work.get());
    assert_eq!(rt.wake_deadline(), None);
    let slot = part(&rt, 0, "slot");
    at.set(NOW + 60_000);
    for _ in 0..3 {
        rt.frame(tick);
    }
    assert_ne!(
        find(&rt, &slot).and_then(|slot| slot.text),
        Some("Working 5m".to_owned())
    );
}

#[test]
fn settling_the_open_session_from_its_rows_menu_leaves_it_for_the_landing_once_settled() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    let open = active(&rt)[0].clone();
    assert_eq!(rt.state.model.open().route(), Some(&open));
    secondary_press(&mut rt, &key_of(&open));
    press(&mut rt, "row-menu-settle");
    settle(&mut rt);
    assert_eq!(
        rt.state.model.open().route(),
        Some(&open),
        "asking moves nothing yet"
    );
    let _ = asked(&mut replies);
    crate::testing::hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::SessionSettled {
            session: open.clone(),
        },
    );
    settle(&mut rt);
    assert!(rt.state.model.open().route().is_none(), "on the Landing");
    assert_eq!(
        crate::testing::text_of(&rt, "band-title"),
        crate::band::NEW_SESSION
    );
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(shaman_client_runtime::RuntimeRequest::LeaveSession)
        )),
        "the Session's stream is let go of"
    );
}

// ---- Landing, Remotes, and Unreachable ----

#[test]
fn the_selector_offers_all_workspaces_then_each_machine_then_the_workspaces_and_the_pair_hint() {
    let mut rt = posed("sidebar-scope-menu");
    let all_workspaces = element(&rt, "scope-all-workspaces");
    let local = element(&rt, "scope-this-machine");
    let studio = element(&rt, "scope-remote-studio");
    let laptop = element(&rt, "scope-remote-laptop");
    let workspace = element(&rt, &head::scope_key(&work(&rt)));
    let hint = element(&rt, "machine-pair-hint");

    assert!(all_workspaces.rect[1] < local.rect[1]);
    assert!(local.rect[1] < studio.rect[1]);
    assert!(studio.rect[1] < laptop.rect[1]);
    assert!(laptop.rect[1] < workspace.rect[1]);
    assert!(workspace.rect[1] < hint.rect[1]);

    assert_eq!(local.label.as_deref(), Some("This machine"));
    assert_eq!(studio.label.as_deref(), Some("studio"));
    assert_eq!(
        laptop.label.as_deref(),
        Some("laptop, unreachable"),
        "an Unreachable Remote is marked for screen readers too"
    );
    assert!(
        crate::testing::said_by(&rt, "scope-remote-laptop")
            .is_some_and(|text| text.contains(head::UNREACHABLE_BADGE)),
        "an Unreachable Remote carries its badge"
    );
    assert_eq!(hint.role, "menuitem");
    assert_eq!(
        hint.label.as_deref(),
        Some(crate::machine_choice::PAIR_HINT)
    );
    assert!(
        rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("machine-pair-hint"))
            .is_some_and(|(_, node)| !node.is_disabled()),
        "pairing is available from the selector"
    );
    press(&mut rt, "machine-pair-hint");
    settle(&mut rt);
    assert!(!rt.state.sidebar.choosing_scope);
    assert!(find(&rt, "invite-retry").is_some());
}

#[test]
fn choosing_a_machine_in_the_selector_filters_the_sidebar_and_nothing_more() {
    use shaman_protocol::Origin;

    let (mut rt, mut replies) = running_posed("sidebar-machines");
    let studio = Origin::Remote("studio".to_owned());
    let listed = |rt: &Runtime<Window>| {
        active(rt)
            .into_iter()
            .map(|row| row.origin)
            .collect::<Vec<_>>()
    };
    let open = rt.state.model.open().route().cloned();
    for (key, said, origin) in [
        ("scope-remote-studio", "studio", &studio),
        ("scope-this-machine", "This machine", &Origin::Local),
    ] {
        press(&mut rt, "sidebar-scope");
        settle(&mut rt);
        press(&mut rt, key);
        settle(&mut rt);
        assert_eq!(text_of(&rt, "sidebar-scope-label"), said);
        assert_eq!(listed(&rt), std::slice::from_ref(origin));
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert_eq!(rt.state.model.open().route(), open.as_ref());
    }
    assert!(
        asked(&mut replies).is_empty(),
        "a filter asks no server for anything"
    );
}

/// This machine's Server starting again asks every Server afresh, and takes no row off the Sidebar until each answers.
#[test]
fn a_run_beginning_again_keeps_every_row_until_its_server_answers() {
    use shaman_client_runtime::RuntimeRequest;

    let (mut rt, _) = running_posed("sidebar-machines");
    let listed = active(&rt);
    assert!(
        listed
            .iter()
            .any(|row| row.origin.remote_name() == Some("studio"))
    );

    let (replier, mut replies) = shaman_client_runtime::replies();
    rt.update(move |window, _| {
        window.end_run();
        window.begin_run(replier);
    });
    settle(&mut rt);

    assert_eq!(active(&rt), listed);
    let relisted = asked(&mut replies)
        .iter()
        .filter(|ask| {
            matches!(
                ask,
                Ask::Runtime(RuntimeRequest::ListSessions(request))
                    if request.surface() == shaman_client_model::listing::SessionListSurface::Sidebar
            )
        })
        .count();
    assert_eq!(relisted, rt.state.model.sidebar().origins().len());
}

#[test]
fn looking_into_a_remote_leaves_what_the_sidebar_is_narrowed_to() {
    use shaman_client_runtime::RuntimeRequest;
    use shaman_protocol::{Origin, RemoteStatus};

    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    let studio = Origin::Remote("studio".to_owned());
    crate::testing::land(
        &mut rt,
        crate::testing::server(shaman_managed_client::ManagedEvent::Remotes(vec![
            crate::fixtures::remote("studio", "aa", RemoteStatus::Available),
        ])),
    );
    rt.update({
        let studio = studio.clone();
        move |window, _| {
            crate::testing::chose_on(window, studio, &crate::fixtures::workspace());
        }
    });
    let _ = asked(&mut replies);
    let local_work = work(&rt);
    rt.update({
        let local_work = local_work.clone();
        move |window, _| window.choose_scope(local_work)
    });
    settle(&mut rt);

    rt.update(|window, tx| window.choose_where_to_begin(tx));
    settle(&mut rt);
    assert!(
        find(&rt, "scope-all-workspaces").is_none(),
        "the machines stand in place of the scopes"
    );
    press(&mut rt, &crate::machine_choice::machine_key(&studio));
    settle(&mut rt);

    assert_eq!(rt.state.model.landing_origin(), &studio);
    assert_eq!(rt.state.model.sidebar().scope(), &local_work);
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "work");
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ResolveWorkspace { origin, .. }) if origin == &studio
        )),
        "turning resolves studio's Landing workspace: {asks:?}"
    );
    assert!(
        !asks
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ListSessions(_)))),
        "and lists nothing afresh: {asks:?}"
    );
}

#[test]
fn a_remotes_rows_carry_its_name_and_this_machines_none() {
    let mut rt = posed("sidebar-machines");
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "All workspaces");

    let active_rows = active(&rt);
    let local_row = active_rows
        .iter()
        .find(|reference| reference.origin == shaman_protocol::Origin::Local)
        .expect("a local active Session");
    let remote_row = active_rows
        .iter()
        .find(|reference| reference.origin.remote_name() == Some("studio"))
        .expect("a studio active Session");

    assert_eq!(
        text_of(&rt, &format!("{}-place-text", key_of(local_row))),
        "work",
        "this machine's row names no machine"
    );
    assert_eq!(
        text_of(&rt, &format!("{}-place-text", key_of(remote_row))),
        "studio › work",
        "a Remote's row carries its Remote's name"
    );

    let settled = rt.state.model.sidebar().settled(rt.state.settlement());
    let local_settled = settled
        .iter()
        .find(|row| row.reference().origin == shaman_protocol::Origin::Local)
        .expect("a local settled Session");
    let remote_settled = settled
        .iter()
        .find(|row| row.reference().origin.remote_name() == Some("studio"))
        .expect("a studio settled Session");
    assert!(
        find(
            &rt,
            &format!("{}-remote", key_of(local_settled.reference()))
        )
        .is_none(),
        "this machine's settled row names no machine"
    );
    assert_eq!(
        text_of(
            &rt,
            &format!("{}-remote", key_of(remote_settled.reference()))
        ),
        "studio"
    );
}

#[test]
fn opening_a_remotes_session_leaves_the_sidebars_scope_and_listing_alone() {
    use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
    use shaman_protocol::Origin;

    let (mut rt, mut replies) = running_posed("sidebar-machines");
    let studio = Origin::Remote("studio".to_owned());
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    rt.update({
        let studio = studio.clone();
        move |window, _| window.choose_scope(ListingScope::Origin(studio))
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    let remote_ref = active(&rt)
        .into_iter()
        .find(|reference| reference.origin == studio)
        .expect("a studio row");
    press(&mut rt, &key_of(&remote_ref));
    settle(&mut rt);

    assert_eq!(
        rt.state.model.landing_origin(),
        &Origin::Local,
        "opening a Remote's Session leaves the landing where it is"
    );
    assert_eq!(
        rt.state.model.sidebar().scope(),
        &ListingScope::Origin(studio.clone()),
        "and leaves the Sidebar narrowed as it was"
    );
    let asks = asked(&mut replies);
    assert!(
        !asks.iter().any(
            |ask| matches!(ask, Ask::Runtime(RuntimeRequest::ListSessions(request))
                if request.surface() == shaman_client_model::listing::SessionListSurface::Sidebar)
        ),
        "nothing is listed afresh: {asks:?}"
    );
    assert!(
        !asks
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::MoveLanding { .. }))),
        "{asks:?}"
    );
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(reference)) if *reference == remote_ref
        )),
        "{asks:?}"
    );

    let mut session = crate::fixtures::session();
    session.id = remote_ref.session_id;
    let snapshot = crate::fixtures::snapshot(&session, "Studio build pipeline");
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: remote_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, "band-remote"), "studio");

    // Opening a local Session drops the Remote tag.
    rt.update(|window, _| window.choose_scope(ListingScope::AllWorkspaces));
    settle(&mut rt);
    let local_ref = active(&rt)
        .into_iter()
        .find(|reference| reference.origin == Origin::Local)
        .expect("a local row");
    press(&mut rt, &key_of(&local_ref));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    let mut local_session = crate::fixtures::session();
    local_session.id = local_ref.session_id;
    let local_snapshot = crate::fixtures::snapshot(&local_session, "Local desktop polish");
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: local_ref,
            snapshot: Box::new(local_snapshot),
        },
    );
    settle(&mut rt);
    assert!(
        find(&rt, "band-remote").is_none(),
        "a Session of this machine's names no machine"
    );
}

#[test]
fn an_unreachable_remote_keeps_its_rows_dimmed_with_a_slim_unreachable_row_and_try_again() {
    use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
    use shaman_protocol::Origin;

    let (mut rt, mut replies) = running_posed("sidebar-unreachable");
    let studio = Origin::Remote("studio".to_owned());

    let active_rows = active(&rt);
    let local_row = active_rows
        .iter()
        .find(|reference| reference.origin == Origin::Local)
        .expect("a local row");
    let remote_row = active_rows
        .iter()
        .find(|reference| reference.origin == studio)
        .expect("a studio row");

    // The Unreachable Remote keeps its rows, dimmed, while this machine's rows stay bright.
    assert!(
        element(&rt, &key_of(remote_row)).opacity < 0.8,
        "studio's row is dimmed"
    );
    assert!(
        (element(&rt, &key_of(local_row)).opacity - 1.0).abs() < 0.01,
        "this machine's row is not dimmed"
    );

    // Its slim `[unreachable]` row stands at the foot of the active list, above the settled heading.
    let unreachable = element(&rt, &unreachable_key("studio"));
    assert!(
        unreachable.rect[3] <= 30.0,
        "slim row: {:?}",
        unreachable.rect
    );
    let heading = rect(&rt, "settled-heading");
    let last_active = rect(&rt, &key_of(active_rows.last().unwrap()));
    assert!(
        unreachable.rect[1] >= last_active.bottom() - 0.5,
        "at the foot of the active list"
    );
    assert!(
        unreachable.rect[1] + unreachable.rect[3] <= heading.y + 0.5,
        "above the settled heading"
    );
    assert_eq!(text_of(&rt, "unreachable-studio-name"), "studio");
    assert_eq!(text_of(&rt, "unreachable-studio-marker"), "[unreachable]");
    assert_eq!(text_of(&rt, &unreachable_retry_key("studio")), "Try again");

    // Pressing "Try again" asks the runtime to retry studio's catalog origin at once.
    press(&mut rt, &unreachable_retry_key("studio"));
    settle(&mut rt);
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(request)) if request.origin() == &studio
        )),
        "Try again retries studio's catalog origin: {asks:?}"
    );

    // When studio answers again, the `[unreachable]` row leaves and its rows brighten.
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: shaman_managed_client::ManagedEvent::RemoteRecovered,
        },
    );
    settle(&mut rt);
    assert!(find(&rt, &unreachable_key("studio")).is_none());
    assert!(
        (element(&rt, &key_of(remote_row)).opacity - 1.0).abs() < 0.01,
        "studio's row is no longer dimmed"
    );

    // The same holds when the Landing stands on studio.
    let (mut rt_remote, _) = running_posed("sidebar-remote");
    let first_remote = active(&rt_remote)[0].clone();
    crate::testing::hand(
        &mut rt_remote,
        RuntimeEvent::Catalog {
            origin: studio,
            event: shaman_managed_client::ManagedEvent::Recovering(
                shaman_managed_client::RecoveryStatus {
                    attempt: 1,
                    retry_in: std::time::Duration::from_millis(50),
                    unreachable: None,
                },
            ),
        },
    );
    settle(&mut rt_remote);
    assert!(
        element(&rt_remote, &key_of(&first_remote)).opacity < 0.8,
        "studio's row is dimmed while the landing stands on it"
    );
    assert_eq!(
        text_of(&rt_remote, "unreachable-studio-marker"),
        "[unreachable]"
    );
    assert_eq!(
        text_of(&rt_remote, &unreachable_retry_key("studio")),
        "Try again"
    );
}

#[test]
fn a_remote_paired_or_renamed_via_managed_event_updates_the_sidebar_and_band_with_no_relaunch() {
    use shaman_client_runtime::RuntimeRequest;
    use shaman_managed_client::ManagedEvent;
    use shaman_protocol::{Origin, RemoteStatus};

    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    let _ = asked(&mut replies);

    // A Remote paired from a TUI arrives on the lifecycle stream with no relaunch.
    crate::testing::land(
        &mut rt,
        crate::testing::server(ManagedEvent::Remotes(vec![crate::fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    let studio = Origin::Remote("studio".to_owned());
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins { catalog_origins, requests })
                if catalog_origins.contains(&studio)
                    && requests.iter().any(|req| req.origin() == &studio)
        )),
        "the newly paired Remote is listed: {asks:?}"
    );

    // It stands in the selector immediately.
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    assert_eq!(
        element(&rt, "scope-remote-studio").label.as_deref(),
        Some("studio")
    );
    press(&mut rt, "scope-remote-studio");
    settle(&mut rt);

    // Turn toward studio and open a studio Session.
    rt.update(|window, tx| window.choose_where_to_begin(tx));
    settle(&mut rt);
    press(&mut rt, &crate::machine_choice::machine_key(&studio));
    settle(&mut rt);
    let remote_session = crate::fixtures::session();
    let remote_ref = SessionReference::new(studio.clone(), remote_session.id);
    rt.update({
        let remote_session = remote_session.clone();
        move |window, _| {
            let snapshot = crate::fixtures::snapshot(&remote_session, "Studio work");
            crate::fixtures::open(window, snapshot);
        }
    });
    settle(&mut rt);
    assert_eq!(text_of(&rt, "band-remote"), "studio");
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "studio");
    let _ = asked(&mut replies);

    press(&mut rt, "band-remote");
    settle(&mut rt);
    assert!(rt.state.settings.is_open());
    let manage = crate::settings::peers::part_key("aa", "manage");
    assert!(find(&rt, &manage).is_some());

    // The Remote is renamed from a TUI: "studio" -> "desk" (same key fingerprint "aa").
    crate::testing::land(
        &mut rt,
        crate::testing::server(ManagedEvent::Remotes(vec![crate::fixtures::remote(
            "desk",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    let desk = Origin::Remote("desk".to_owned());
    assert_eq!(rt.state.model.landing_origin(), &desk);
    settle(&mut rt);
    assert!(find(&rt, &manage).is_some());
    rt.update(|w, tx| w.close_settings(tx));
    settle(&mut rt);
    assert_eq!(text_of(&rt, "band-remote"), "desk");
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "desk");

    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Subscribe(reference))
                if *reference == SessionReference::new(desk.clone(), remote_ref.session_id)
        )),
        "the open Session re-subscribes under the renamed Remote: {asks:?}"
    );
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins { catalog_origins, .. })
                if catalog_origins.contains(&desk) && !catalog_origins.contains(&studio)
        )),
        "catalog streams follow the renamed Remote: {asks:?}"
    );

    // The selector shows the new name and not the old.
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    assert!(find(&rt, "scope-remote-studio").is_none());
    assert_eq!(
        element(&rt, "scope-remote-desk").label.as_deref(),
        Some("desk")
    );
}

#[test]
fn machine_choice_marks_each_remote_that_does_not_answer_whichever_server_the_landing_stands_on() {
    use shaman_client_runtime::RuntimeEvent;
    use shaman_managed_client::{ManagedEvent, RecoveryStatus};
    use shaman_protocol::{Origin, RemoteStatus};

    let (mut rt, mut replies) = running_posed("sidebar-remote");
    let studio = Origin::Remote("studio".to_owned());
    let laptop = Origin::Remote("laptop".to_owned());
    crate::testing::land(
        &mut rt,
        crate::testing::server(ManagedEvent::Remotes(vec![
            crate::fixtures::remote("studio", "aa", RemoteStatus::Available),
            crate::fixtures::remote("laptop", "bb", RemoteStatus::Unavailable),
            crate::fixtures::remote("older", "cc", RemoteStatus::Behind),
        ])),
    );
    let _ = asked(&mut replies);

    // While studio is followed, a live Recovering event marks it unreachable in "Begin on".
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    settle(&mut rt);
    rt.update(|window, tx| window.choose_where_to_begin(tx));
    settle(&mut rt);
    assert_eq!(
        element(&rt, &crate::machine_choice::machine_key(&studio))
            .label
            .as_deref(),
        Some("studio, unreachable")
    );
    // An unfollowed Remote with RemoteStatus::Behind is listed like the rest, without a bare "behind" badge, and says
    // why it can't be begun on once chosen.
    let older = Origin::Remote("older".to_owned());
    assert_eq!(
        element(&rt, &crate::machine_choice::machine_key(&older))
            .label
            .as_deref(),
        Some("older")
    );
    assert!(
        !rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("machine-remote-older"))
            .is_some_and(|(_, node)| node.is_disabled()),
        "a paired Remote can be pressed under Begin on, whatever comes of it"
    );

    // Turn back to This machine: because the desktop app always holds every paired Remote's catalog for Notifications,
    // `studio` remains followed in `catalog_origins()` and keeps reflecting live recovery until it answers again.
    press(&mut rt, &crate::machine_choice::machine_key(&Origin::Local));
    settle(&mut rt);
    assert!(rt.state.catalog_origins().contains(&studio));
    rt.update(|window, tx| window.choose_where_to_begin(tx));
    settle(&mut rt);
    assert_eq!(
        element(&rt, &crate::machine_choice::machine_key(&studio))
            .label
            .as_deref(),
        Some("studio, unreachable"),
        "a followed Remote keeps showing live recovery even when the landing moves back to this machine"
    );
    assert_eq!(
        element(&rt, &crate::machine_choice::machine_key(&laptop))
            .label
            .as_deref(),
        Some("laptop, unreachable")
    );
}

#[test]
fn opening_rows_elsewhere_preserves_the_landing_and_its_answered_opening_across_reconnect() {
    use shaman_client_runtime::RuntimeRequest;
    use shaman_protocol::{Origin, RemoteStatus};

    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let _ = asked(&mut replies);

    let chosen_path = if cfg!(windows) {
        std::path::PathBuf::from(r"C:\Users\someone\chosen")
    } else {
        std::path::PathBuf::from("/Users/someone/chosen")
    };
    crate::testing::opens_in(
        &mut rt,
        crate::fixtures::in_a_repository(&chosen_path, &chosen_path, "main"),
    );
    assert!(!rt.state.model.landing_is_being_found());
    assert_eq!(rt.state.model.landing().workspace().path, chosen_path);

    // List a local Session and a Remote Session.
    let studio = Origin::Remote("studio".to_owned());
    let local_session = crate::fixtures::session();
    let remote_session = crate::fixtures::session();
    let local_ref = SessionReference::new(Origin::Local, local_session.id);
    let remote_ref = SessionReference::new(studio.clone(), remote_session.id);
    rt.update({
        let local_session = local_session.clone();
        let remote_session = remote_session.clone();
        let studio = studio.clone();
        move |window, _| {
            let now = window.sidebar.clock.now();
            crate::fixtures::listing_across(
                window,
                vec![crate::fixtures::remote(
                    "studio",
                    "aa",
                    RemoteStatus::Available,
                )],
                vec![
                    (
                        Origin::Local,
                        vec![crate::fixtures::listed_at(
                            &local_session,
                            "Local work",
                            now,
                        )],
                    ),
                    (
                        studio,
                        vec![crate::fixtures::listed_at(
                            &remote_session,
                            "Studio work",
                            now,
                        )],
                    ),
                ],
            );
        }
    });
    settle(&mut rt);

    // Open the Remote Session from its row, then the Local Session.
    press(&mut rt, &key_of(&remote_ref));
    settle(&mut rt);
    assert_eq!(rt.state.model.open().route(), Some(&remote_ref));
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.model.landing().workspace().path, chosen_path);
    press(&mut rt, &key_of(&local_ref));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.model.landing().workspace().path, chosen_path);

    // Reconnect the local run: the window must not ask where it opens again and clobber the remembered Workspace.
    rt.update(|window, _| window.end_run());
    let (replier, mut reconnected_replies) = shaman_client_runtime::replies();
    crate::testing::land(&mut rt, crate::start::StartEvent::Running(replier));
    let reconnect_asks = asked(&mut reconnected_replies);
    assert!(
        !rt.state.model.landing_is_being_found(),
        "where the window opens stays answered across what is opened"
    );
    assert!(
        !reconnect_asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { .. })
        )),
        "reconnect must not ask where the window opens again: {reconnect_asks:?}"
    );
    assert_eq!(rt.state.model.landing().workspace().path, chosen_path);
}

#[test]
fn sidebar_listing_error_shows_in_danger_colour_and_clears_when_sessions_load() {
    let mut rt = posed("sessions");
    let kit = kit();
    let session = crate::fixtures::session();

    rt.update(|window, _| {
        window.model.sidebar_mut().ask_for_sessions();
        let request = window
            .model
            .sidebar_mut()
            .take_listing_requests()
            .pop()
            .expect("sidebar asked for sessions");
        window.model.sidebar_mut().fail_listing(
            &request,
            "Could not reach the server to load sessions".to_owned(),
        );
    });
    settle(&mut rt);

    let error_el = element(&rt, "sessions-error");
    assert_eq!(
        error_el.text.as_deref(),
        Some("Could not reach the server to load sessions")
    );
    assert_eq!(error_el.text_color, Some(kit.c.danger.fg));

    rt.update({
        let session = session.clone();
        move |window, _| {
            let now = window.sidebar.clock.now();
            window.model.sidebar_mut().catch_up_origin(Origin::Local);
            let request = window
                .model
                .sidebar_mut()
                .take_listing_requests()
                .pop()
                .expect("sidebar asked to catch up");
            window.model.sidebar_mut().load(
                &request,
                vec![crate::fixtures::listed_at(&session, "Local work", now)],
            );
        }
    });
    settle(&mut rt);

    assert!(
        find(&rt, "sessions-error").is_none(),
        "a successful listing clears the error line"
    );
    assert!(
        find(
            &rt,
            &key_of(&SessionReference::new(Origin::Local, session.id))
        )
        .is_some()
    );
}

#[test]
fn an_unreachable_remote_suppresses_duplicate_listing_error() {
    use shaman_protocol::RemoteStatus;

    let mut rt = posed("sessions");
    let studio = Origin::Remote("studio".to_owned());
    let remote_session = crate::fixtures::session();

    rt.update({
        let studio = studio.clone();
        let remote_session = remote_session.clone();
        move |window, _| {
            let now = window.sidebar.clock.now();
            crate::fixtures::listing_across(
                window,
                vec![crate::fixtures::remote(
                    "studio",
                    "aa",
                    RemoteStatus::Unavailable,
                )],
                vec![(
                    studio.clone(),
                    vec![crate::fixtures::listed_at(
                        &remote_session,
                        "Studio work",
                        now,
                    )],
                )],
            );
            window
                .model
                .sidebar_mut()
                .mark_origin_recovering(studio.clone());
            window.model.sidebar_mut().catch_up_origin(studio);
            let request = window
                .model
                .sidebar_mut()
                .take_listing_requests()
                .pop()
                .expect("sidebar asked for studio's sessions");
            window.model.sidebar_mut().fail_listing(
                &request,
                "Could not reach the server to load sessions".to_owned(),
            );
        }
    });
    settle(&mut rt);

    assert!(
        find(&rt, &unreachable_key("studio")).is_some(),
        "the [unreachable] row already stands for studio"
    );
    assert!(
        find(&rt, "sessions-error").is_none(),
        "do not also draw a duplicate listing error above the rows while studio is unreachable"
    );
}

// ---- Hover Settle and Unsettle ----

#[test]
fn hovering_an_idle_active_row_swaps_its_right_slot_to_settle_without_opening_on_press() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    // Row 4 has no Standing (idle); row 0 is currently open.
    let open_before = rt.state.model.open().route().cloned();
    let idle = active(&rt)[4].clone();
    let row_id = key_of(&idle);
    let slot_id = format!("{row_id}-slot");
    let settle_id = format!("{row_id}-settle");

    let height_before = rect(&rt, &row_id).h;
    assert_eq!(text_of(&rt, &slot_id), "2m");
    assert!(find(&rt, &settle_id).is_none());

    let (x, y) = rt.find(&row_id).expect("idle row");
    rt.pointer_move(x, y);
    settle(&mut rt);

    assert!(
        find(&rt, &slot_id).is_none(),
        "right slot gives way to Settle"
    );
    let button = element(&rt, &settle_id);
    assert_eq!(button.role, "button");
    assert_eq!(
        button.label.as_deref(),
        Some(format!("{} {}", words::SETTLE, SIDEBAR_ACTIVE[4].0).as_str())
    );
    assert_eq!(text_of(&rt, &settle_id), words::SETTLE);
    assert!(
        (rect(&rt, &row_id).h - height_before).abs() < 0.5,
        "swapping to Settle must not shift the row's height"
    );

    press(&mut rt, &settle_id);
    settle(&mut rt);
    assert_eq!(
        rt.state.model.open().route().cloned(),
        open_before,
        "pressing Settle must not open the row's Session"
    );
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::SettleSession { session, settled: true })
                if *session == idle
        )),
        "pressing Settle asks the run to settle that Session"
    );

    // Moving the pointer off the row restores the right slot.
    rt.pointer_move(x + 600.0, y + 300.0);
    settle(&mut rt);
    assert!(find(&rt, &settle_id).is_none());
    assert_eq!(text_of(&rt, &slot_id), "2m");
}

#[test]
fn hover_settle_appears_only_on_idle_standings_and_never_on_live_waiting_or_unreadable_rows() {
    let mut rt = posed("sidebar-detailed");
    let rows = active(&rt);
    // [0] Working, [1] NeedsIntervention, [2] Failed, [3] Monitoring, [4] None, [5] Unreadable.
    for (at, expects_settle, standing_name) in [
        (0, false, "Working"),
        (1, false, "NeedsIntervention"),
        (2, true, "Failed"),
        (3, false, "Monitoring"),
        (4, true, "no Standing"),
        (5, false, "unreadable"),
    ] {
        let row_id = key_of(&rows[at]);
        let settle_id = format!("{row_id}-settle");
        let slot_id = format!("{row_id}-slot");
        let (x, y) = rt.find(&row_id).expect("row");
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert_eq!(
            find(&rt, &settle_id).is_some(),
            expects_settle,
            "{standing_name} row hover Settle expectation"
        );
        assert_eq!(
            find(&rt, &slot_id).is_none(),
            expects_settle,
            "{standing_name} row right slot swap expectation"
        );
    }

    // Done Standing (idle, unviewed) also offers Settle on hover.
    let done = crate::fixtures::session();
    let done_ref = rt.state.model.on_landing_origin(done.id);
    rt.update(move |window, _| {
        let now = window.sidebar.clock.now();
        let item = crate::fixtures::standing(
            crate::fixtures::listed_at(&done, "Finished work", now),
            shaman_protocol::SessionStanding::Done,
            now,
        );
        crate::fixtures::listing(window, vec![item]);
    });
    settle(&mut rt);
    let done_row = key_of(&done_ref);
    let done_settle = format!("{done_row}-settle");
    let done_slot = format!("{done_row}-slot");
    assert_eq!(text_of(&rt, &done_slot), "Done");
    let (x, y) = rt.find(&done_row).expect("done row");
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(find(&rt, &done_slot).is_none());
    assert_eq!(text_of(&rt, &done_settle), words::SETTLE);
}

#[test]
fn hovering_an_unreachable_remote_row_does_not_offer_settle() {
    let mut rt = posed("sidebar-unreachable");
    let remote_row = active(&rt)
        .into_iter()
        .find(|session| session.origin.remote_name().is_some())
        .expect("an unreachable Remote's row");
    let row_id = key_of(&remote_row);
    let (x, y) = rt.find(&row_id).expect("remote row");
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(
        find(&rt, &format!("{row_id}-settle")).is_none(),
        "unreachable Remote row must not offer hover Settle"
    );
    assert!(find(&rt, &format!("{row_id}-slot")).is_some());
}

#[test]
fn hovering_a_settled_shelf_row_swaps_its_age_to_unsettle_without_opening_on_press() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    press(&mut rt, "settled-heading");
    settle(&mut rt);
    let open_before = rt.state.model.open().route().cloned();
    let settled_row = settled_rows(&rt)[0].clone();
    let slot_id = format!("{settled_row}-slot");
    let settle_id = format!("{settled_row}-settle");

    let age_before = text_of(&rt, &slot_id);
    let (x, y) = rt.find(&settled_row).expect("settled row");
    rt.pointer_move(x, y);
    settle(&mut rt);

    assert!(find(&rt, &slot_id).is_none());
    let button = element(&rt, &settle_id);
    assert_eq!(button.role, "button");
    assert_eq!(
        button.label.as_deref(),
        Some(format!("{} Settled work 1", words::UNSETTLE).as_str())
    );
    assert_eq!(text_of(&rt, &settle_id), words::UNSETTLE);

    press(&mut rt, &settle_id);
    settle(&mut rt);
    assert_eq!(
        rt.state.model.open().route().cloned(),
        open_before,
        "pressing Unsettle must not open the settled Session"
    );
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::SettleSession { settled: false, .. })
        )),
        "pressing Unsettle asks the run to unsettle that Session"
    );

    rt.pointer_move(x + 600.0, y + 300.0);
    settle(&mut rt);
    assert!(find(&rt, &settle_id).is_none());
    assert_eq!(text_of(&rt, &slot_id), age_before);
}

#[test]
fn hover_settle_works_across_all_row_densities_and_keeps_the_compact_hover_card() {
    for scene in ["sidebar-detailed", "sidebar-balanced", "sidebar-compact"] {
        let mut rt = posed(scene);
        let idle = active(&rt)[4].clone();
        let row_id = key_of(&idle);
        let settle_id = format!("{row_id}-settle");
        let slot_id = format!("{row_id}-slot");

        let (x, y) = rt.find(&row_id).expect("idle row");
        rt.pointer_move(x, y);
        settle(&mut rt);

        assert!(
            find(&rt, &slot_id).is_none(),
            "{scene}: right slot gives way to Settle"
        );
        assert_eq!(
            text_of(&rt, &settle_id),
            words::SETTLE,
            "{scene}: Settle button is shown"
        );
        assert_eq!(
            find(&rt, "session-card").is_some(),
            scene == "sidebar-compact",
            "{scene}: Compact density keeps its hover card beside the row"
        );
    }
}

#[test]
fn hover_settle_on_the_open_session_keeps_it_open_and_keeps_a_peeking_sidebar_open() {
    let (mut rt, mut replies) = running_posed("sidebar-peek");
    let idle = rt
        .state
        .model
        .sidebar()
        .active(rt.state.settlement())
        .into_iter()
        .find(|row| row.reading(None).standing().is_none())
        .expect("an idle row in sidebar-peek")
        .reference()
        .clone();
    let row_id = key_of(&idle);
    let settle_id = format!("{row_id}-settle");
    rt.update({
        let idle = idle.clone();
        move |window, _| {
            window.open_session(idle);
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);
    assert!(rt.state.panes.sidebar.is_peeking());

    let (x, y) = rt.find(&row_id).expect("open idle row in peeking Sidebar");
    rt.pointer_move(x, y);
    settle(&mut rt);
    press(&mut rt, &settle_id);
    settle(&mut rt);

    assert_eq!(
        rt.state.model.open().route(),
        Some(&idle),
        "asking to settle does not navigate away before the server answers"
    );
    assert!(
        rt.state.panes.sidebar.is_peeking(),
        "settling from a peeking Sidebar keeps it peeking"
    );
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Model(ClientTransition::SettleSession { session, settled: true })
            if *session == idle
    )));
}

#[test]
fn keyboard_highlight_alone_does_not_swap_the_right_slot_to_settle() {
    let mut rt = posed("sidebar-detailed");
    let idle = active(&rt)[4].clone();
    let row_id = key_of(&idle);
    rt.update({
        let idle = idle.clone();
        move |window, _| {
            window.surface_entered_from_view(FocusedSurface::Sidebar);
            window.sidebar.highlighted = Some(SidebarItem::Session(idle));
        }
    });
    settle(&mut rt);
    assert!(
        find(&rt, &format!("{row_id}-settle")).is_none(),
        "keyboard highlight must not swap the right slot to Settle"
    );
    assert_eq!(text_of(&rt, &format!("{row_id}-slot")), "2m");
}

#[test]
fn managing_from_the_sidebar_leaves_the_listing_alone() {
    let mut rt = posed("sidebar-scope-menu");
    let scope = rt.state.model.sidebar().scope().clone();
    press(&mut rt, "machine-manage");
    settle(&mut rt);
    assert!(rt.state.settings.is_open());
    assert!(!rt.state.sidebar.choosing_scope);
    rt.update(|w, tx| w.close_settings(tx));
    settle(&mut rt);
    assert_eq!(rt.state.model.sidebar().scope(), &scope);
    assert!(element(&rt, "sidebar-scope").focused);
}

#[test]
fn remote_child_opens_its_own_machine_over_a_local_parent_even_during_an_outage() {
    for scene in ["subagent-remote-open", "subagent-remote-unreachable"] {
        let mut rt = posed(scene);
        let route = rt.state.model.open().route().cloned();
        assert_eq!(
            rt.state.model.landing_origin(),
            &shaman_protocol::Origin::Local
        );
        assert_eq!(text_of(&rt, "band-remote"), "studio");
        press(&mut rt, "band-remote");
        settle(&mut rt);
        let manage =
            crate::settings::peers::part_key(crate::fixtures::remote_tree::STUDIO_FP, "manage");
        assert!(element(&rt, &manage).focused);
        rt.update(|w, tx| w.close_settings(tx));
        settle(&mut rt);
        assert_eq!(rt.state.model.open().route(), route.as_ref());
        assert!(element(&rt, "band-remote").focused);
    }
}

#[test]
fn vanished_access_openers_fall_back_to_the_composer() {
    for sidebar in [false, true] {
        let mut rt = posed(if sidebar {
            "sidebar-scope-menu"
        } else {
            "band-remote"
        });
        press(
            &mut rt,
            if sidebar {
                "machine-manage"
            } else {
                "band-remote"
            },
        );
        settle(&mut rt);
        assert!(rt.state.settings.is_open());
        rt.update(|w, _| {
            if sidebar {
                w.panes.sidebar.set_open(false);
                w.panes.sidebar.end_peek();
            } else {
                w.leave_session();
            }
        });
        settle(&mut rt);
        rt.update(|w, tx| w.close_settings(tx));
        settle(&mut rt);
        assert!(rt.state.composer.focused);
        assert!(element(&rt, "composer").focused);
    }
}
