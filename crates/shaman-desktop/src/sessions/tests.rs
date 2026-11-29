//! The Sidebar drawn headless from what its model lists, with no Server: each density's row as a reader sees it, the
//! settled shelf, the card a one-line row shows, the selector and the search, the menu a secondary press opens and
//! what its items ask of the run, the strip at the foot and the window's title. Rune's time is the `dt` each frame
//! passes; the moment the rows' ages and durations count to is the Sidebar's clock, which each test holds at
//! [`NOW`] and moves itself, and the scenes stamp their listings from.

use rune::{ElementInfo, Runtime};
use rune_kit::Kit;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::sidebar::SidebarListingScope;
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
fn work(rt: &Runtime<Window>) -> SidebarListingScope {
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
    assert_eq!(slot.text.as_deref(), Some("Needs intervention"));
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
fn settled_rows_are_one_slim_line_under_the_divider_at_every_density() {
    for scene in ["sidebar-detailed", "sidebar-balanced", "sidebar-compact"] {
        let rt = posed(scene);
        let divider = rect(&rt, "settled-divider");
        let rows = settled_rows(&rt);
        assert!(!rows.is_empty(), "{scene}");
        for key in rows {
            let row = rect(&rt, &key);
            assert!(
                row.y >= divider.bottom(),
                "{scene}: {key} under the divider"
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
    assert_eq!(text_of(&rt, "session-card-standing"), "Needs intervention");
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
fn the_selector_offers_everywhere_all_workspaces_and_each_workspace_and_the_listing_follows() {
    let mut rt = posed("sidebar-detailed");
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "All workspaces");
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    let workspace = work(&rt);
    for (key, said) in [
        ("scope-everywhere".to_owned(), "Everywhere"),
        ("scope-all-workspaces".to_owned(), "All workspaces"),
        (head::scope_key(&workspace), "work"),
    ] {
        assert_eq!(element(&rt, &key).label.as_deref(), Some(said), "{key}");
    }
    press(&mut rt, &head::scope_key(&workspace));
    settle(&mut rt);
    assert_eq!(rt.state.model.sidebar().scope(), &workspace);
    assert_eq!(text_of(&rt, "sidebar-scope-label"), "work");
    assert!(find(&rt, "scope-everywhere").is_none(), "the menu closes");
    press(&mut rt, "sidebar-scope");
    settle(&mut rt);
    press(&mut rt, "scope-everywhere");
    settle(&mut rt);
    assert_eq!(
        rt.state.model.sidebar().scope(),
        &SidebarListingScope::Everywhere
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
            .listing()
            .sessions()
            .iter()
            .map(|session| (**session).clone())
            .collect::<Vec<_>>();
        listed.push(elsewhere_listed.clone());
        crate::fixtures::listing(window, listed);
    });
    settle(&mut rt);
    let key = key_of(&rt.state.model.in_outlook(elsewhere.id));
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
    assert!(find(&rt, "settled-divider").is_none());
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
fn a_secondary_press_on_a_row_offers_open_and_settle_and_each_does_what_it_says() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed");
    let second = active(&rt)[1].clone();
    secondary_press(&mut rt, &key_of(&second));
    assert_eq!(said(&rt, "row-menu-open"), words::OPEN);
    assert_eq!(said(&rt, "row-menu-settle"), words::SETTLE);
    for absent in ["Rename", "Choose icon", "Delete"] {
        assert!(
            !rt.elements().iter().any(|element| {
                element.text.as_deref() == Some(absent) || element.label.as_deref() == Some(absent)
            }),
            "{absent} joins with its dialog"
        );
    }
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
fn an_unreadable_row_offers_nothing_and_opens_nothing() {
    let mut rt = posed("sidebar-detailed");
    let unreadable = active(&rt).last().cloned().expect("the unreadable row");
    let opened = rt.state.model.open().route().cloned();
    secondary_press(&mut rt, &key_of(&unreadable));
    assert!(rt.state.sidebar.menu.is_none());
    assert!(find(&rt, "row-menu-open").is_none());
    press(&mut rt, &key_of(&unreadable));
    assert_eq!(rt.state.model.open().route().cloned(), opened);
}

#[test]
fn a_rows_accessible_name_says_its_standing_in_words() {
    let rt = posed("sidebar-detailed");
    let label = |at: usize| element(&rt, &key_of(&active(&rt)[at])).label;
    assert_eq!(
        label(1).as_deref(),
        Some(format!("{}, needs intervention", SIDEBAR_ACTIVE[1].0).as_str())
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
    let first = rt.state.model.sidebar().listing().sessions()[0]
        .reference()
        .clone();
    // A Turn begins in the first Session, as its Server's catalog says, and nothing else happens.
    let session_id = first.session_id;
    rt.update(move |window, _| {
        window.model.sidebar_mut().take_catalog_event(
            &shaman_protocol::Outlook::Local,
            &shaman_client_model::events::ManagedEvent::SessionWorkingChanged(
                shaman_protocol::SessionWorkingChanged {
                    session_id,
                    working_since: Some(SessionTimestamp(NOW - 10_000)),
                },
            ),
            true,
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
        .listing()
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
