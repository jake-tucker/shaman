use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::forge_media::ForgeMediaBytes;
use shaman_client_model::issues::{IssuesAsk, IssuesRequest};
use shaman_client_runtime::{Replies, RuntimeEvent};
use shaman_protocol::{
    IssueErrorKind, IssueListSort, IssueListState, Origin, SessionId, SessionReference,
};

use super::*;
use crate::fixtures;
use crate::fixtures::issues::{World, studio};
use crate::os::Recorded;
use crate::platform::Platform;
use crate::run::Desktop;
use crate::testing::{
    NOW, Opened, Opening, a11y_node, a11y_states, asked, element, find, hand, opens_in, pose,
    press, rect, running, text_of, within,
};
use crate::theme::{Form, Theme};
use crate::window::SessionClock;

/// A window whose Servers answer the browser from a [`World`], opened on the browser as its reader would.
struct Desk {
    rt: Runtime<Window>,
    replies: Replies<Desktop>,
    recorded: Recorded,
    world: World,
    clock: Rc<Cell<u64>>,
    /// The browser's asks so far, and everything else the window asked.
    issues: Vec<IssuesAsk>,
    others: Vec<RuntimeRequest>,
    /// How often how the pull requests shown stand was asked.
    statuses_asked: usize,
}

impl Desk {
    fn open() -> Desk {
        Desk::over(|_| {})
    }

    /// The browser open over the fixtures' issues as `adjust` leaves them, everything it asked answered.
    fn over(adjust: impl FnOnce(&mut World)) -> Desk {
        let mut desk = Desk::beside(adjust);
        desk.press(ISSUES_BUTTON_KEY);
        desk
    }

    /// The same before the browser is opened.
    fn beside(adjust: impl FnOnce(&mut World)) -> Desk {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let clock = Rc::new(Cell::new(NOW));
        let replies = running(&mut rt);
        let root = fixtures::workspace();
        opens_in(&mut rt, fixtures::in_a_repository(&root, &root, "main"));
        let at = clock.clone();
        rt.update(move |window, _| {
            window.session_clock = SessionClock::at(at);
            fixtures::remotes(
                window,
                vec![fixtures::remote(
                    "studio",
                    "aa:bb",
                    shaman_protocol::RemoteStatus::Available,
                )],
            );
        });
        let mut world = World::new(shaman_protocol::SessionTimestamp(NOW));
        adjust(&mut world);
        let mut desk = Desk {
            rt,
            replies,
            recorded,
            world,
            clock,
            issues: Vec::new(),
            others: Vec::new(),
            statuses_asked: 0,
        };
        desk.settle();
        desk
    }

    /// Answers what the window asks of the browser's Servers, until it asks nothing; notes the rest.
    fn settle(&mut self) {
        self.rt.frame(0.0);
        loop {
            let asks = self.gather();
            if asks.is_empty() {
                break;
            }
            for ask in asks {
                let result = self.world.answer(&ask.origin, &ask.request);
                self.answer(&ask, result);
            }
        }
        for _ in 0..2 {
            self.rt.frame(0.5);
        }
        assert!(self.gather().is_empty(), "nothing more is asked of them");
    }

    /// What the window asked since this was last called: the browser's answered, the rest kept.
    fn gather(&mut self) -> Vec<IssuesAsk> {
        let mut asks = Vec::new();
        let mut statuses = Vec::new();
        for ask in asked(&mut self.replies) {
            match ask {
                Ask::Runtime(RuntimeRequest::Issues(ask)) => asks.push(ask),
                Ask::Runtime(RuntimeRequest::PullRequestStatuses(ask)) => statuses.push(ask),
                Ask::Runtime(other) => self.others.push(other),
                Ask::Model(ClientTransition::RememberLandingChoice(choice)) => {
                    panic!("where an issue begins is not remembered: {choice:?}")
                }
                _ => {}
            }
        }
        self.issues.extend(asks.iter().cloned());
        for ask in statuses {
            let answer = self.world.statuses(&ask);
            self.statuses_asked += 1;
            hand(
                &mut self.rt,
                RuntimeEvent::PullRequestStatuses(Box::new(answer)),
            );
        }
        asks
    }

    fn answer(
        &mut self,
        ask: &IssuesAsk,
        result: Result<
            shaman_client_model::issues::IssuesResponse,
            shaman_client_model::issues::IssueFailure,
        >,
    ) {
        hand(
            &mut self.rt,
            RuntimeEvent::Issues(Box::new(IssuesAnswer { id: ask.id, result })),
        );
    }

    /// Presses what is keyed `key`, what it asks left unanswered.
    fn tap(&mut self, key: &str) {
        assert!(self.shows(key), "{key:?} is drawn to be pressed");
        self.rt.update({
            let key = key.to_owned();
            move |_, tx| tx.scroll_into_view(key)
        });
        for _ in 0..2 {
            self.rt.frame(0.5);
        }
        press(&mut self.rt, key);
    }

    fn press(&mut self, key: &str) {
        self.tap(key);
        self.settle();
    }

    fn key(&mut self, key: Key) {
        self.chord(key, Mods::default());
    }

    fn chord(&mut self, key: Key, mods: Mods) {
        self.rt.key(KeyEvent { key, mods });
        self.settle();
    }

    /// The chord that sends on this platform.
    fn send(&mut self) {
        let mac = Platform::current() == Platform::Mac;
        self.chord(
            Key::Enter,
            Mods {
                cmd: mac,
                ctrl: !mac,
                ..Mods::default()
            },
        );
    }

    fn type_in(&mut self, key: &str, words: &str) {
        self.press(key);
        self.write(words);
        self.settle();
    }

    /// Types `words` where the keys are, a character at a time.
    fn write(&mut self, words: &str) {
        for character in words.chars() {
            self.rt.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: Mods::default(),
            });
            self.rt.frame(0.0);
        }
    }

    /// What the composer says while nothing is written in it.
    fn unwritten(&self) -> String {
        let tree = self.rt.accessibility_json();
        a11y_node(&tree, "composer").expect("the composer")["placeholder"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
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

    fn focused(&self) -> String {
        self.rt
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .map(|element| element.path)
            .unwrap_or_default()
    }

    fn listed(&self) -> Vec<String> {
        self.rt
            .state
            .model
            .issues()
            .rows()
            .into_iter()
            .map(|row| row.summary.display_key)
            .filter(|_| self.shows(inbox::ROWS_KEY))
            .collect()
    }

    fn row(&self, key: &str) -> String {
        self.rt
            .state
            .model
            .issues()
            .rows()
            .into_iter()
            .find(|row| row.summary.issue.key == key)
            .map(|row| inbox::row_key(&row.at))
            .unwrap_or_else(|| panic!("{key} is listed"))
    }

    /// The last ask `is` picks out.
    fn last(&self, is: impl Fn(&IssuesRequest) -> bool) -> &IssuesRequest {
        self.issues
            .iter()
            .rev()
            .map(|ask| &ask.request)
            .find(|request| is(request))
            .expect("it was asked")
    }

    fn resize(&mut self, width: f32, height: f32) {
        self.rt.set_viewport((width, height), 2.0);
        self.settle();
        self.settle();
    }
}

fn down(key: &str) -> String {
    format!("{key}-words")
}

// ---- Coming and going ----

#[test]
fn the_foots_button_turns_the_panes_to_the_issues_and_back() {
    let mut desk = Desk::beside(|_| {});
    let button = element(&desk.rt, ISSUES_BUTTON_KEY);
    assert_eq!(
        (button.role, button.label.as_deref()),
        ("button", Some("Issues"))
    );
    assert!(desk.shows("sessions"));
    desk.press(ISSUES_BUTTON_KEY);
    for part in [
        inbox::INBOX_KEY,
        reader::READER_KEY,
        inspector::INSPECTOR_KEY,
        "sidebar-foot",
    ] {
        assert!(desk.shows(part), "{part}");
    }
    assert!(!desk.shows("sessions") && !desk.shows("composer"));
    assert_eq!(desk.text("band-title"), "Issues");
    let tree = desk.rt.accessibility_json();
    let pressed = a11y_node(&tree, ISSUES_BUTTON_KEY).expect("the toggle");
    assert_eq!(pressed["name"].as_str(), Some("Issues"));
    assert!(a11y_states(pressed).contains(&"checked"), "{pressed}");
    assert!(desk.focused().contains(inbox::SEARCH_KEY));
    desk.press(ISSUES_BUTTON_KEY);
    assert!(desk.shows("sessions") && desk.shows("composer"));
    assert!(desk.focused().contains("composer"), "{}", desk.focused());
    for back in [inbox::BACK_KEY, "escape"] {
        desk.press(ISSUES_BUTTON_KEY);
        if back == "escape" {
            desk.key(Key::Escape);
        } else {
            desk.press(back);
        }
        assert!(desk.shows("sessions"), "{back}");
    }
}

#[test]
fn the_command_its_chord_and_its_slash_open_it_and_metrics_takes_its_place() {
    let mut desk = Desk::beside(|_| {});
    desk.rt.update(|window, tx| {
        window.run_command(SemanticCommandId::IssuesToggle, tx);
    });
    desk.settle();
    assert!(desk.shows(inbox::INBOX_KEY));
    desk.press(crate::metrics::METRICS_BUTTON_KEY);
    assert!(!desk.shows(inbox::INBOX_KEY) && desk.rt.state.metrics.is_open());
    desk.press(ISSUES_BUTTON_KEY);
    assert!(desk.shows(inbox::INBOX_KEY) && !desk.rt.state.metrics.is_open());
    let platform = Platform::current();
    let mods = Mods {
        cmd: platform == Platform::Mac,
        ctrl: platform != Platform::Mac,
        shift: true,
        ..Mods::default()
    };
    desk.chord(Key::Command('i'), mods);
    assert!(!desk.shows(inbox::INBOX_KEY), "its chord leaves it");
    desk.chord(Key::Command('i'), mods);
    assert!(desk.shows(inbox::INBOX_KEY), "and opens it");
    desk.press(ISSUES_BUTTON_KEY);
    desk.write("/issues");
    desk.settle();
    desk.key(Key::Enter);
    if !desk.shows(inbox::INBOX_KEY) {
        // The first Return takes the completion, the second sends it.
        desk.key(Key::Enter);
    }
    assert!(desk.shows(inbox::INBOX_KEY));
}

#[test]
fn what_acts_on_the_sessions_leaves_the_issues_first() {
    let mut desk = Desk::open();
    desk.rt.update(|window, tx| {
        window.run_command(SemanticCommandId::SessionList, tx);
    });
    desk.settle();
    assert!(desk.shows("sessions") && !desk.shows(inbox::INBOX_KEY));
    assert!(desk.focused().contains("sidebar-search"));
}

#[test]
fn a_run_that_ends_leaves_nothing_under_way_and_the_next_reads_it_all_again() {
    let mut desk = Desk::open();
    desk.type_in(reader::COMMENT_KEY, "Nearly sent");
    desk.tap(reader::SEND_KEY);
    desk.gather();
    desk.rt.update(|window, _| window.end_run());
    desk.rt.frame(0.0);
    desk.replies = running(&mut desk.rt);
    desk.settle();
    assert!(desk.shows(inbox::INBOX_KEY));
    assert_eq!(desk.rt.state.issues.fields.comment.text, "Nearly sent");
    assert!(
        desk.said(reader::READER_KEY)
            .contains("Couldn't add the comment")
    );
    let before = desk.issues.len();
    assert!(
        desk.issues[..before]
            .iter()
            .filter(|ask| matches!(ask.request, IssuesRequest::SavedViews))
            .count()
            >= 2
    );
    desk.press(reader::SEND_KEY);
    assert_eq!(desk.rt.state.issues.fields.comment.text, "");
}

// ---- The inbox ----

#[test]
fn the_inbox_lists_every_servers_issues_and_says_what_each_is() {
    let mut desk = Desk::open();
    assert_eq!(desk.listed(), ["#128", "#121", "#9", "#6021", "#44"]);
    let first = element(&desk.rt, &desk.row("128"));
    assert_eq!(first.role, "option");
    assert_eq!(
        first.label.as_deref(),
        Some("#128 The scope menu opens over the band and can't be pressed")
    );
    assert!(desk.said(&desk.row("9")).contains("studio"));
    assert!(desk.said(&desk.row("6021")).contains("Read-only"));
    desk.press(&desk.row("9"));
    assert_eq!(
        desk.text(reader::TITLE_KEY),
        "The render queue stalls overnight"
    );
    assert_eq!(desk.said("issue-origin"), "studio");
    desk.key(Key::Up);
    assert!(
        desk.text(reader::TITLE_KEY)
            .starts_with("Keep the composer's")
    );
    desk.press(inbox::MORE_KEY);
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::List(_))),
        IssuesRequest::List(request) if !request.cursors.is_empty()
    ));
    assert!(!desk.shows(inbox::MORE_KEY), "nothing stands past it");
}

#[test]
fn the_search_narrows_as_it_is_typed_searches_on_return_and_is_cleared() {
    let mut desk = Desk::open();
    desk.type_in(inbox::SEARCH_KEY, "render");
    assert_eq!(desk.listed(), ["#9"]);
    let asked = desk.issues.len();
    desk.key(Key::Enter);
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::List(_))),
        IssuesRequest::List(request) if request.filter.text == "render"
    ));
    assert!(desk.issues.len() > asked);
    desk.key(Key::Escape);
    assert_eq!(desk.listed().len(), 5, "Esc clears it");
    assert!(desk.shows(inbox::INBOX_KEY), "and leaves the browser open");
    desk.key(Key::Down);
    assert!(
        desk.text(reader::TITLE_KEY)
            .starts_with("Keep the composer's")
    );
}

#[test]
fn a_late_answer_to_another_filter_moves_nothing() {
    let mut desk = Desk::open();
    desk.tap(inbox::FILTERS_KEY);
    desk.settle();
    desk.rt.update(|window, tx| {
        window.run_issues(
            IssuesAct::Filter(FilterChoice::State(IssueListState::Closed)),
            tx,
        );
    });
    let late = desk.gather();
    desk.rt.update(|window, tx| {
        window.run_issues(
            IssuesAct::Filter(FilterChoice::State(IssueListState::All)),
            tx,
        );
    });
    desk.settle();
    let standing = (desk.listed(), desk.text(reader::TITLE_KEY), desk.focused());
    for ask in late {
        let result = desk.world.answer(&ask.origin, &ask.request);
        desk.answer(&ask, result);
    }
    desk.settle();
    assert_eq!(
        (desk.listed(), desk.text(reader::TITLE_KEY), desk.focused()),
        standing
    );
}

#[test]
fn the_filters_show_every_value_and_take_each_at_once() {
    let mut desk = Desk::open();
    assert_eq!(desk.text(&down(inbox::FILTERS_KEY)), "Filters");
    desk.press(inbox::FILTERS_KEY);
    assert!(desk.shows(inbox::FILTERS_PANEL_KEY));
    desk.press(&format!("{}-1", inbox::INVOLVEMENT_KEY));
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::List(_))),
        IssuesRequest::List(request) if request.filter.assignee.as_deref() == Some("@me")
    ));
    desk.press(&format!("{}-0", inbox::INVOLVEMENT_KEY));
    desk.type_in(inbox::LABELS_KEY, "bug");
    desk.key(Key::Enter);
    assert_eq!(desk.listed(), ["#128", "#9"]);
    desk.press(&inbox::workspace_key(2));
    assert_eq!(
        desk.listed(),
        ["#128"],
        "the Remote's Workspace is left out"
    );
    assert_eq!(desk.text(&down(inbox::FILTERS_KEY)), "Filters · 2");
    assert!(
        rect(&desk.rt, inbox::FILTERS_KEY).right()
            <= rect(&desk.rt, inbox::SEARCH_KEY).right() + 0.5,
        "the view's name gives way to what stands after it"
    );
    assert_eq!(
        element(&desk.rt, inbox::FILTERS_KEY).label.as_deref(),
        Some("Filters, 2 on")
    );
    desk.press(inbox::RESET_KEY);
    assert_eq!(desk.listed().len(), 5);
    assert_eq!(desk.rt.state.issues.fields.labels.text, "");
    desk.rt.update(|window, tx| {
        window.run_issues(
            IssuesAct::Filter(FilterChoice::Sort(IssueListSort::Created)),
            tx,
        );
    });
    desk.settle();
    desk.key(Key::Escape);
    assert!(!desk.shows(inbox::FILTERS_PANEL_KEY));
    assert!(desk.focused().contains(inbox::FILTERS_KEY));
}

#[test]
fn the_servers_read_are_chosen_from_a_menu() {
    let mut desk = Desk::open();
    assert_eq!(desk.text(&down(inbox::ORIGINS_KEY)), "Everywhere");
    desk.press(inbox::ORIGINS_KEY);
    desk.press(&inbox::origin_key(&OriginScope::One(studio())));
    assert_eq!(desk.listed(), ["#9"]);
    assert_eq!(desk.text(&down(inbox::ORIGINS_KEY)), "studio");
    desk.press(inbox::ORIGINS_KEY);
    desk.press(&inbox::origin_key(&OriginScope::One(Origin::Local)));
    assert_eq!(desk.listed(), ["#128", "#121", "#6021", "#44"]);
}

#[test]
fn views_are_turned_to_saved_renamed_updated_and_removed_once_asked() {
    let mut desk = Desk::open();
    desk.press(inbox::VIEWS_KEY);
    assert_eq!(
        element(&desk.rt, &popovers::row_key(0)).label.as_deref(),
        Some("All open")
    );
    desk.press(&popovers::row_key(1));
    assert_eq!(desk.text(&down(inbox::VIEWS_KEY)), "Assigned to me");
    assert!(!desk.shows(popovers::POPOVER_KEY), "choosing one closes it");
    assert!(desk.focused().contains(inbox::VIEWS_KEY));
    // Kept under a name of the reader's own.
    desk.press(inbox::VIEWS_KEY);
    desk.press(popovers::NEW_VIEW_KEY);
    assert!(desk.focused().contains(popovers::VIEW_NAME_KEY));
    desk.write("Mine");
    desk.key(Key::Enter);
    assert_eq!(desk.world.views.last().unwrap().name, "Mine");
    // Esc gives up a name, and then the menu.
    desk.press(popovers::NEW_VIEW_KEY);
    desk.key(Key::Escape);
    assert!(!desk.shows(popovers::VIEW_NAME_KEY) && desk.shows(popovers::POPOVER_KEY));
    desk.press(&popovers::rename_key(4));
    assert_eq!(desk.rt.state.issues.fields.view_name.text, "Mine");
    desk.write("!");
    desk.press(popovers::VIEW_SAVE_KEY);
    assert_eq!(desk.world.views.last().unwrap().name, "Mine!");
    desk.key(Key::Escape);
    // Its filters moved on, it keeps them once told to.
    desk.rt.update(|window, tx| {
        window.run_issues(
            IssuesAct::Filter(FilterChoice::State(IssueListState::All)),
            tx,
        );
    });
    desk.settle();
    assert_eq!(desk.text(&down(inbox::VIEWS_KEY)), "Mine!");
    assert!(desk.shows(inbox::EDITED_KEY));
    assert_eq!(
        element(&desk.rt, inbox::VIEWS_KEY).label.as_deref(),
        Some("View: Mine!, edited")
    );
    desk.press(inbox::VIEWS_KEY);
    desk.press(popovers::REFILTER_KEY);
    assert_eq!(
        desk.world.views.last().unwrap().filter.state,
        IssueListState::All
    );
    desk.press(&popovers::remove_key(4));
    assert_eq!(desk.world.views.len(), 2, "it is asked after first");
    desk.press(popovers::VIEW_REMOVE_KEY);
    assert_eq!(desk.world.views.len(), 1);
}

// ---- The reader ----

#[test]
fn an_issue_is_read_whole_with_its_thread_and_what_happened_to_it() {
    let mut desk = Desk::open();
    assert_eq!(desk.text(reader::PLACE_KEY), "acme/widgets · #128");
    assert_eq!(desk.said(reader::STATE_KEY), "Open");
    assert!(
        desk.said(reader::BODY_KEY)
            .contains("Make the window short")
    );
    let said = desk.said(reader::READER_KEY);
    for words in [
        "@lin renamed this from “Menu broken” to “The scope menu opens over the band and can't be pressed”",
        "@lin added the label bug",
        "@lin assigned @lin",
        "@lin mentioned this in “Clamp a menu to the panes”",
        "I can reproduce it at",
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
    desk.press(reader::TIMELINE_KEY);
    assert!(!desk.said(reader::READER_KEY).contains("added the label"));
    assert_eq!(desk.text(reader::OLDER_KEY), "Load 12 older comments");
    desk.press(reader::OLDER_KEY);
    assert!(
        desk.said(&reader::comment_body_key("c0"))
            .contains("last release")
    );
    assert!(!desk.shows(reader::OLDER_KEY));
    desk.press(reader::OPEN_KEY);
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/acme/widgets/issues/128"]
    );
}

#[test]
fn the_reader_is_paged_by_the_keys_that_turn_a_page() {
    let mut desk = Desk::open();
    desk.press(&desk.row("128"));
    desk.rt
        .update(|_, tx| tx.focus_when_shown(reader::READER_KEY, false));
    desk.settle();
    let top = rect(&desk.rt, reader::TITLE_KEY).y;
    desk.key(Key::PageDown);
    desk.settle();
    assert!(rect(&desk.rt, reader::TITLE_KEY).y < top - 100.0);
    desk.key(Key::Home);
    desk.settle();
    assert_eq!(rect(&desk.rt, reader::TITLE_KEY).y, top);
}

#[test]
fn what_a_tracker_plans_an_issue_as_is_what_its_pill_and_its_picker_say() {
    let mut desk = Desk::over(|world| {
        let issue = world.issue(&Origin::Local, "121").unwrap();
        let option = |name: &str, current| shaman_protocol::IssueStateOption {
            name: name.to_owned(),
            category: shaman_protocol::IssueStateCategory::Open,
            close_reason: None,
            current,
        };
        issue.states.insert(0, option("Todo", false));
        issue.states.insert(1, option("In progress", true));
    });
    desk.press(&desk.row("121"));
    assert_eq!(desk.said(reader::STATE_KEY), "In progress");
    desk.press(&inspector::item_key(&InspectorItem::State));
    assert_eq!(
        element(&desk.rt, &popovers::row_key(0)).label.as_deref(),
        Some("Todo")
    );
    assert!(
        desk.focused().contains(&popovers::row_key(1)),
        "{}",
        desk.focused()
    );
    desk.key(Key::Up);
    desk.key(Key::Enter);
    assert_eq!(desk.said(reader::STATE_KEY), "Todo");
    assert!(!desk.shows(popovers::POPOVER_KEY));
    assert!(
        desk.focused()
            .contains(&inspector::item_key(&InspectorItem::State))
    );
}

#[test]
fn an_issues_image_is_fetched_as_it_nears_view_drawn_and_opened_whole() {
    let mut desk = Desk::open();
    let media = |desk: &Desk| {
        desk.others
            .iter()
            .filter_map(|other| match other {
                RuntimeRequest::FetchForgeMedia { request, media } => {
                    Some((*request, media.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let fetched = media(&desk);
    let [(request, shot)] = fetched.as_slice() else {
        panic!("the issue's one image is asked for once: {fetched:?}");
    };
    assert_eq!(shot.url, fixtures::issues::SHOT);
    assert_eq!(shot.repo.as_deref(), Some("acme/widgets"));
    let key = format!("{}-image-0", reader::BODY_KEY);
    assert_eq!(
        element(&desk.rt, &key).label.as_deref(),
        Some(fixtures::issues::SHOT_ALT)
    );
    let png = crate::pictures::assets::solid_png(64, 32, [1, 2, 3]);
    hand(
        &mut desk.rt,
        RuntimeEvent::ForgeMediaFetched {
            request: *request,
            result: Ok(ForgeMediaBytes(Arc::from(png))),
        },
    );
    desk.rt
        .update(|window, _| window.forge_media.held().wait_all_decoded());
    desk.settle();
    assert_eq!(rect(&desk.rt, &key).w, 64.0, "the image is drawn");
    desk.press(&key);
    assert!(desk.rt.state.forge_media.lightbox_open());
    assert!(desk.shows(crate::forge_media::LIGHTBOX_IMAGE_KEY));
    desk.key(Key::Escape);
    assert!(!desk.rt.state.forge_media.lightbox_open());
    assert!(desk.shows(inbox::INBOX_KEY), "only the lightbox is left");
    // Another issue's images are another's, and leaving the browser shows none.
    desk.press(&desk.row("121"));
    assert!(desk.rt.state.issues.shown.is_empty());
    desk.press(&desk.row("128"));
    assert_eq!(desk.rt.state.issues.shown.len(), 1);
    desk.press(ISSUES_BUTTON_KEY);
    assert!(desk.rt.state.issues.shown.is_empty());
}

#[test]
fn an_image_that_cannot_be_drawn_is_a_link_and_one_nowhere_is_its_name() {
    let mut desk = Desk::over(|world| {
        world.issue(&Origin::Local, "128").unwrap().body = "\
![A film](https://github.com/user-attachments/assets/film.mp4)\n\n![Passwords](file:///etc/passwd)\n"
            .to_owned();
    });
    let fetched = desk
        .others
        .iter()
        .filter_map(|other| match other {
            RuntimeRequest::FetchForgeMedia { request, media } => {
                Some((*request, media.url.clone()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(fetched.len(), 1, "only the web's is asked for: {fetched:?}");
    hand(
        &mut desk.rt,
        RuntimeEvent::ForgeMediaFetched {
            request: fetched[0].0,
            result: Err(shaman_client_model::forge_media::ForgeMediaFailure::Refused),
        },
    );
    desk.settle();
    desk.press(&format!("{}-image-0", reader::BODY_KEY));
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/user-attachments/assets/film.mp4"]
    );
    assert_eq!(
        desk.text(&format!("{}-image-1", reader::BODY_KEY)),
        "Passwords"
    );
}

#[test]
fn reactions_are_given_and_taken_back_where_they_stand() {
    let mut desk = Desk::open();
    let thumbs = reader::reaction_key(None, IssueReactionKind::ThumbsUp);
    assert_eq!(
        element(&desk.rt, &thumbs).label.as_deref(),
        Some("Thumbs up, 4")
    );
    desk.press(&thumbs);
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::React(_))),
        IssuesRequest::React(request) if !request.add && request.comment_id.is_none()
    ));
    desk.press(&reader::react_key(Some("c1")));
    desk.press(&popovers::row_key(5));
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::React(_))),
        IssuesRequest::React(request)
            if request.add
                && request.comment_id.as_deref() == Some("c1")
                && request.reaction == IssueReactionKind::Heart
    ));
    assert!(desk.shows(&reader::reaction_key(Some("c1"), IssueReactionKind::Heart)));
    assert!(!desk.shows(popovers::POPOVER_KEY));
}

#[test]
fn an_issue_is_edited_in_its_own_place_and_let_go_of_only_once_asked() {
    let mut desk = Desk::open();
    desk.press(reader::EDIT_KEY);
    assert!(desk.focused().contains(reader::EDIT_TITLE_KEY));
    assert!(!desk.shows(reader::TITLE_KEY) && !desk.shows(reader::EDIT_KEY));
    desk.write("!");
    desk.press(reader::CANCEL_EDIT_KEY);
    assert!(desk.shows(reader::DISCARD_EDIT_KEY));
    desk.press(reader::KEEP_EDITING_KEY);
    // A label changed meanwhile loses nothing of it.
    desk.press(&inspector::item_key(&InspectorItem::Labels));
    desk.press(&popovers::row_key(3));
    desk.press(popovers::SAVE_KEY);
    assert!(desk.rt.state.issues.fields.edit_title.text.ends_with('!'));
    desk.press(reader::SAVE_EDIT_KEY);
    assert!(desk.text(reader::TITLE_KEY).ends_with("pressed!"));
    let IssuesRequest::Update(request) = desk
        .last(|request| matches!(request, IssuesRequest::Update(update) if update.title.is_some()))
    else {
        unreachable!()
    };
    assert_eq!(request.body, None, "only what changed is sent");
    desk.press(reader::EDIT_KEY);
    desk.write("?");
    desk.press(reader::CANCEL_EDIT_KEY);
    desk.press(reader::DISCARD_EDIT_KEY);
    assert!(desk.text(reader::TITLE_KEY).ends_with("pressed!"));
}

#[test]
fn a_comment_stands_until_it_is_sent_and_is_sent_as_it_is_shown() {
    let mut desk = Desk::open();
    desk.type_in(reader::COMMENT_KEY, "Seen\u{202e} here too");
    assert_eq!(
        desk.rt.state.issues.fields.comment.text, "Seen here too",
        "nothing turns it about"
    );
    // It is its own issue's alone, and waits for its writer.
    desk.press(&desk.row("121"));
    assert_eq!(desk.rt.state.issues.fields.comment.text, "");
    desk.press(&desk.row("128"));
    assert_eq!(desk.rt.state.issues.fields.comment.text, "Seen here too");
    // So does it through a search.
    desk.type_in(inbox::SEARCH_KEY, "scope");
    assert_eq!(desk.rt.state.issues.fields.comment.text, "Seen here too");
    desk.key(Key::Escape);
    desk.press(&desk.row("128"));
    desk.press(reader::COMMENT_KEY);
    desk.send();
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::Comment(_))),
        IssuesRequest::Comment(request) if request.body == "Seen here too"
    ));
    assert_eq!(desk.rt.state.issues.fields.comment.text, "");
    assert!(
        desk.said(&reader::comment_body_key("c9"))
            .contains("Seen here too")
    );
}

#[test]
fn a_comment_that_fails_is_kept_with_why_where_it_was_written() {
    let mut desk = Desk::open();
    desk.type_in(reader::COMMENT_KEY, "Worth keeping");
    desk.tap(reader::SEND_KEY);
    let sent = desk.gather();
    let comment = sent
        .iter()
        .find(|ask| matches!(ask.request, IssuesRequest::Comment(_)))
        .expect("it is sent");
    desk.world
        .issue(&Origin::Local, "128")
        .unwrap()
        .summary
        .writable = false;
    desk.answer(
        comment,
        Err(shaman_client_model::issues::IssueFailure::new(
            Some(IssueErrorKind::ReadOnly),
            "read-only",
        )),
    );
    desk.settle();
    // Now it may not be sent at all, it is there to be copied.
    assert!(desk.said(reader::KEPT_KEY).contains("Worth keeping"));
    assert!(!desk.shows(reader::COMMENT_KEY));
}

#[test]
fn an_issue_outside_the_workspaces_is_read_and_changed_nowhere() {
    let mut desk = Desk::open();
    desk.press(&desk.row("6021"));
    assert_eq!(
        desk.said(reader::READ_ONLY_KEY),
        "Read-only · outside local workspaces"
    );
    for withheld in [
        reader::EDIT_KEY.to_owned(),
        reader::COMMENT_KEY.to_owned(),
        reader::react_key(None),
        inspector::item_key(&InspectorItem::State),
        inspector::item_key(&InspectorItem::Labels),
        inspector::item_key(&InspectorItem::Assignees),
    ] {
        assert!(!desk.shows(&withheld), "{withheld}");
    }
    assert!(desk.shows(reader::WITHHELD_KEY));
    assert!(desk.shows(&inspector::item_key(&InspectorItem::Start)));
}

#[test]
fn a_rate_limit_counts_down_over_what_was_read_waking_only_as_it_changes() {
    let mut desk = Desk::over(|world| {
        world.errors.insert(
            Origin::Local,
            vec![fixtures::issues::rate_limited(NOW + 4 * 60_000)],
        );
        world
            .errors
            .insert(studio(), vec![fixtures::issues::signed_out()]);
    });
    let banner = |desk: &Desk| desk.said(&reader::banner_key(0));
    assert!(banner(&desk).contains("GitHub rate limit reached — resuming in 4m"));
    assert!(banner(&desk).contains("Showing cached data"));
    assert!(
        desk.said(&reader::banner_key(1))
            .contains("GitHub isn't signed in on studio — sign in with gh")
    );
    assert_eq!(desk.listed().len(), 5, "what was read stands beneath");
    let due = desk
        .rt
        .state
        .model
        .issues()
        .countdown_changes_at()
        .expect("a countdown runs");
    desk.clock.set(due.0);
    desk.rt.frame(0.0);
    desk.rt.frame(0.0);
    assert!(
        banner(&desk).contains("resuming in 3m"),
        "{}",
        banner(&desk)
    );
    // Run out, it is read again of its own accord.
    desk.world.errors.clear();
    desk.clock.set(NOW + 5 * 60_000);
    desk.rt.update(|_, tx| tx.request_poll());
    desk.settle();
    assert!(!desk.said(reader::READER_KEY).contains("rate limit"));
}

#[test]
fn this_machines_missing_sign_in_opens_its_settings() {
    let mut desk = Desk::over(|world| {
        world
            .errors
            .insert(Origin::Local, vec![fixtures::issues::signed_out()]);
    });
    desk.press(&format!("{}-act", reader::banner_key(0)));
    assert!(desk.rt.state.settings.is_open());
    assert!(desk.shows(crate::settings::integrations::INTEGRATIONS_KEY));
}

// ---- The inspector ----

#[test]
fn labels_and_assignees_are_chosen_and_saved_over_what_the_issue_holds() {
    let mut desk = Desk::open();
    desk.press(&inspector::item_key(&InspectorItem::Labels));
    assert!(desk.focused().contains(popovers::QUERY_KEY));
    desk.write("good");
    desk.settle();
    desk.key(Key::Enter);
    desk.send();
    let IssuesRequest::Update(request) =
        desk.last(|request| matches!(request, IssuesRequest::Update(_)))
    else {
        unreachable!()
    };
    assert_eq!(
        request.labels.as_deref(),
        Some(
            [
                "bug".to_owned(),
                "desktop".to_owned(),
                "good first issue".to_owned()
            ]
            .as_slice()
        )
    );
    assert!(!desk.shows(popovers::POPOVER_KEY));
    assert!(
        desk.focused()
            .contains(&inspector::item_key(&InspectorItem::Labels))
    );
    desk.press(&inspector::item_key(&InspectorItem::Assignees));
    desk.press(&popovers::row_key(0));
    desk.press(popovers::SAVE_KEY);
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::Update(_))),
        IssuesRequest::Update(request) if request.assignees.as_deref() == Some(&[])
    ));
}

#[test]
fn a_linked_session_is_turned_to_and_its_link_taken_away() {
    let session = SessionId::new();
    let mut desk = Desk::over(|world| {
        world.linked = vec![fixtures::issues::linked(session, "Clamp the menu", NOW)];
    });
    let reference = SessionReference::new(Origin::Local, session);
    let card = inspector::item_key(&InspectorItem::Session(reference.clone()));
    assert_eq!(
        element(&desk.rt, &card).label.as_deref(),
        Some("Open Clamp the menu")
    );
    let unlink = format!("{card}-unlink");
    assert_eq!(
        element(&desk.rt, &unlink).label.as_deref(),
        Some("Unlink Clamp the menu")
    );
    desk.press(&unlink);
    assert!(!desk.shows(&card));
    desk.world.linked = vec![fixtures::issues::linked(session, "Clamp the menu", NOW)];
    desk.press(inbox::REFRESH_KEY);
    desk.press(&card);
    assert!(!desk.shows(inbox::INBOX_KEY));
    assert_eq!(desk.rt.state.model.open().route(), Some(&reference));
}

#[test]
fn pull_requests_say_whether_they_close_the_issue_and_open_in_the_browser() {
    let mut desk = Desk::open();
    let item = |url: &str| {
        inspector::item_key(&InspectorItem::PullRequest(format!(
            "https://github.com/acme/widgets/pull/{url}"
        )))
    };
    assert!(
        desk.said(&item("131"))
            .contains("Closes this issue · open\nChecks failing")
    );
    assert!(
        desk.said(&item("97"))
            .contains("Mentions this issue · merged\nChecks passing")
    );
    assert_eq!(desk.statuses_asked, 1, "once for the issue's reading");
    desk.world
        .checks
        .insert(131, shaman_protocol::PullRequestChecksState::Pending);
    desk.world
        .checks
        .insert(97, shaman_protocol::PullRequestChecksState::Unknown);
    desk.press(inbox::REFRESH_KEY);
    assert_eq!(desk.statuses_asked, 2, "and once for its reading again");
    assert!(desk.said(&item("131")).contains("Checks running"));
    assert!(!desk.said(&item("97")).contains("Checks"));
    desk.press(&item("131"));
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/acme/widgets/pull/131"]
    );
}

#[test]
fn an_issue_is_linked_to_a_top_level_session_from_its_picker() {
    let session = fixtures::session();
    let mut desk = Desk::over(|world| {
        let mut item = fixtures::listed(&session, "Clamp the menu");
        world.sessions = vec![fixtures::summary_of(&mut item).clone()];
    });
    desk.press(&inspector::item_key(&InspectorItem::Link));
    assert_eq!(
        element(&desk.rt, &popovers::row_key(0)).label.as_deref(),
        Some("Clamp the menu")
    );
    desk.press(&popovers::row_key(0));
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::Link { .. })),
        IssuesRequest::Link { session_id, .. } if *session_id == session.id
    ));
    desk.key(Key::Escape);
    assert!(
        desk.said(inspector::INSPECTOR_KEY)
            .contains("Clamp the menu")
    );
}

// ---- Giving way ----

#[test]
fn a_narrow_window_promotes_what_each_pane_alone_held_and_keeps_the_keys_in_sight() {
    let mut desk = Desk::open();
    assert!(!desk.shows(reader::START_KEY) && !desk.shows(crate::band::BAND_SESSIONS_KEY));
    desk.press(&inspector::item_key(&InspectorItem::Labels));
    desk.resize(960.0, 760.0);
    assert!(!desk.rt.state.panes.aside.is_open() && desk.rt.state.panes.sidebar.is_open());
    assert!(desk.shows(reader::START_KEY));
    assert!(
        !desk.shows(popovers::POPOVER_KEY),
        "its picker went with it"
    );
    assert!(
        desk.focused().contains(reader::READER_KEY),
        "{}",
        desk.focused()
    );
    desk.press(inbox::SEARCH_KEY);
    desk.resize(620.0, 760.0);
    assert!(!desk.rt.state.panes.sidebar.is_open());
    assert!(desk.shows(crate::band::BAND_SESSIONS_KEY));
    assert!(
        desk.focused().contains(reader::READER_KEY),
        "{}",
        desk.focused()
    );
    assert_eq!(desk.rt.state.model.issues().focus(), IssuesFocus::Reader);
    desk.press(crate::band::BAND_SESSIONS_KEY);
    assert!(!desk.rt.state.issues_open());
    // Opened where there is no room for the Aside, it opens none, and the Sessions get theirs back with the room.
    desk.rt.update(|window, tx| window.toggle_issues(tx));
    desk.settle();
    assert!(desk.shows(reader::START_KEY));
    assert!(desk.focused().contains(reader::READER_KEY));
    desk.rt.update(|window, tx| window.toggle_issues(tx));
    desk.resize(1280.0, 800.0);
    assert!(desk.rt.state.panes.aside.is_open());
}

// ---- Filing one ----

#[test]
fn an_issue_is_filed_from_a_template_where_its_repository_takes_them() {
    let mut desk = Desk::open();
    desk.press(inbox::NEW_KEY);
    assert!(desk.rt.state.overlay_open());
    let targets = desk.rt.state.model.issues().create_targets();
    let fork = targets
        .iter()
        .find(|target| !target.enabled)
        .expect("the fork is offered");
    let fork_key = create::target_key(fork);
    assert!(
        desk.said(&fork_key)
            .contains("this fork doesn't take issues")
    );
    desk.press(&fork_key);
    assert!(
        matches!(
            desk.rt.state.model.issues().sheet(),
            Some(IssuesSheet::Create(sheet)) if sheet.target.as_ref().is_some_and(|stood| stood.enabled)
        ),
        "pressing it chooses nothing"
    );
    assert!(
        desk.said(create::TEMPLATES_KEY)
            .contains("Report a vulnerability")
    );
    desk.press(&create::template_key(2));
    assert_eq!(
        *desk.recorded.opened.borrow(),
        ["https://github.com/acme/widgets/security/advisories/new"]
    );
    desk.press(&create::template_key(0));
    assert!(
        desk.focused().contains(create::TITLE_KEY),
        "{}",
        desk.focused()
    );
    assert_eq!(desk.rt.state.issues.fields.create_title.text, "Bug: ");
    desk.write("the menu wobbles");
    desk.settle();
    desk.press(create::ASSIGNEES_KEY);
    desk.press(&popovers::row_key(0));
    desk.press(popovers::SAVE_KEY);
    assert!(desk.said(create::DIALOG_KEY).contains("@ada"));
    desk.press(create::FILE_KEY);
    let IssuesRequest::Create(request) =
        desk.last(|request| matches!(request, IssuesRequest::Create(_)))
    else {
        unreachable!()
    };
    assert_eq!(request.title, "Bug: the menu wobbles");
    assert_eq!(request.labels, ["bug"]);
    assert_eq!(request.assignees, ["ada"]);
    assert_eq!(request.session_id, None, "no Session is open behind it");
    assert!(!desk.shows(create::DIALOG_KEY));
    assert_eq!(desk.text(reader::TITLE_KEY), "Bug: the menu wobbles");
    assert_eq!(desk.text_notice(), "Filed #140");
}

impl Desk {
    fn text_notice(&self) -> String {
        self.said(reader::NOTICE_WORDS_KEY)
    }
}

#[test]
fn an_issue_filed_is_linked_to_the_session_open_behind_unless_told_not_to() {
    let mut desk = Desk::beside(|_| {});
    let session = fixtures::session();
    let snapshot = fixtures::snapshot(&session, "Clamp the menu");
    desk.rt
        .update(move |window, _| fixtures::open(window, snapshot));
    desk.press(ISSUES_BUTTON_KEY);
    desk.press(inbox::NEW_KEY);
    desk.press(&create::template_key(3));
    assert!(
        element(&desk.rt, create::LINK_KEY)
            .label
            .is_some_and(|label| label.contains("“Clamp the menu”"))
    );
    desk.write("Blank");
    desk.press(create::LINK_KEY);
    desk.press(create::LINK_KEY);
    desk.press(create::FILE_KEY);
    assert!(matches!(
        desk.last(|request| matches!(request, IssuesRequest::Create(_))),
        IssuesRequest::Create(request) if request.session_id == Some(session.id)
    ));
}

#[test]
fn what_was_written_of_a_new_issue_is_let_go_of_only_once_asked() {
    let mut desk = Desk::open();
    desk.press(inbox::NEW_KEY);
    desk.press(&create::template_key(3));
    desk.write("Half");
    desk.settle();
    desk.key(Key::Escape);
    assert!(desk.said(create::DIALOG_KEY).contains("Discard it?"));
    desk.press("issue-create-keep");
    assert_eq!(desk.rt.state.issues.fields.create_title.text, "Half");
    desk.press(create::BACK_KEY);
    desk.press(create::DISCARD_KEY);
    assert!(desk.shows(create::TEMPLATES_KEY));
    desk.press(create::CLOSE_KEY);
    assert!(!desk.shows(create::DIALOG_KEY));
    assert!(
        desk.focused().contains(inbox::NEW_KEY),
        "{}",
        desk.focused()
    );
}

// ---- Beginning a Session ----

#[test]
fn a_session_begins_on_a_landing_that_shows_exactly_what_it_sends() {
    let mut desk = Desk::open();
    desk.press(&inspector::item_key(&InspectorItem::Start));
    assert!(!desk.shows(inbox::INBOX_KEY));
    let (request_id, path) = desk
        .others
        .iter()
        .rev()
        .find_map(|other| match other {
            RuntimeRequest::ResolveWorkspace {
                request_id,
                request,
                ..
            } => Some((*request_id, format!("{request:?}"))),
            _ => None,
        })
        .expect("the issue's Workspace is resolved");
    assert!(path.contains("widgets"), "{path}");
    let root = fixtures::issues::path_of("widgets");
    hand(
        &mut desk.rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: shaman_client_model::workspaces::WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            result: Ok(fixtures::in_a_repository(&root, &root, "main")),
        },
    );
    desk.settle();
    assert_eq!(
        desk.text("landing-issue-words"),
        "#128 The scope menu opens over the band and can't be pressed"
    );
    let landing = desk.said("landing");
    assert!(!landing.to_lowercase().contains("context"), "{landing}");
    let shown = desk
        .rt
        .state
        .model
        .landing()
        .beginning_prompt()
        .expect("it begins from the issue");
    assert_eq!(
        shown,
        "Work on #128: The scope menu opens over the band and can't be pressed"
    );
    assert_eq!(desk.unwritten(), shown);
    desk.press(crate::landing::DETACH_ISSUE_KEY);
    assert!(!desk.shows(crate::landing::ISSUE_KEY));
    assert_eq!(desk.unwritten(), crate::composer::PLACEHOLDER);
}

#[test]
fn a_remotes_issue_begins_on_the_remote() {
    let mut desk = Desk::open();
    desk.press(&desk.row("9"));
    desk.press(&inspector::item_key(&InspectorItem::Start));
    assert_eq!(*desk.rt.state.model.landing_origin(), studio());
    assert!(
        desk.text("landing-issue-words")
            .starts_with("#9 The render")
    );
    let resolved = desk.others.iter().rev().find_map(|other| match other {
        RuntimeRequest::ResolveWorkspace {
            origin, request, ..
        } => Some((origin.clone(), format!("{request:?}"))),
        _ => None,
    });
    let (origin, request) = resolved.expect("the Landing's Workspace is resolved there");
    assert_eq!(origin, studio());
    assert!(request.contains("studio-tools"), "{request}");
}

#[test]
fn a_picker_stands_beside_what_opened_it() {
    let mut desk = Desk::open();
    for item in [
        InspectorItem::State,
        InspectorItem::Labels,
        InspectorItem::Assignees,
        InspectorItem::Link,
    ] {
        let key = inspector::item_key(&item);
        desk.press(&key);
        let (opener, picker) = (rect(&desk.rt, &key), rect(&desk.rt, popovers::POPOVER_KEY));
        assert!(
            picker.y > opener.y && picker.y < opener.y + 60.0 && picker.right() > opener.x,
            "{key}: {opener:?} {picker:?}"
        );
        desk.key(Key::Escape);
        assert!(
            !desk.shows(popovers::POPOVER_KEY),
            "{key} closes: {:?}",
            desk.rt.state.model.issues().sheet()
        );
    }
}

#[test]
fn an_issue_of_no_workspace_asks_for_one_and_stays_attached() {
    let mut desk = Desk::open();
    desk.press(&desk.row("6021"));
    desk.press(&inspector::item_key(&InspectorItem::Start));
    assert!(!desk.shows(inbox::INBOX_KEY));
    assert!(desk.rt.state.has_picker_open());
    assert!(desk.shows(crate::landing::ISSUE_KEY));

    // Where it is begun is not remembered, which the desk panics at.
    let request = desk
        .others
        .iter()
        .find_map(|ask| match ask {
            RuntimeRequest::ListWorkspaces(request) => Some(request.clone()),
            _ => None,
        })
        .expect("the picker lists the workspaces");
    let picked = fixtures::workspace().join("picked");
    hand(
        &mut desk.rt,
        RuntimeEvent::WorkspacesListed {
            request,
            listing: shaman_protocol::WorkspaceListing {
                revision: shaman_protocol::WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: Default::default(),
                workspaces: vec![shaman_protocol::Workspace::directory(picked.clone())],
            },
        },
    );
    desk.rt.frame(0.0);
    desk.key(Key::Down);
    desk.key(Key::Enter);
    let (request_id, directory) = desk
        .others
        .iter()
        .find_map(|ask| match ask {
            RuntimeRequest::ResolveWorkspace {
                surface:
                    shaman_client_model::workspaces::WorkspaceResolutionSurface::WorkspacePicker,
                request_id,
                request,
                ..
            } => Some((*request_id, request.path.clone())),
            _ => None,
        })
        .expect("what is picked is resolved");
    assert_eq!(directory, picked);
    hand(
        &mut desk.rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: shaman_client_model::workspaces::WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            result: Ok(shaman_protocol::ResolvedWorkspace::directory(
                picked.clone(),
            )),
        },
    );
    desk.settle();
    assert_eq!(desk.rt.state.model.landing().workspace().path, picked);
}

// ---- What it looks and sounds like ----

/// `over` laid on `under` as a display blends them.
fn laid(over: Color, under: [f64; 3]) -> [f64; 3] {
    let hex = over.hex();
    let channel = |at: usize| f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
    let alpha = f64::from(over.a);
    let ink = [channel(1), channel(3), channel(5)];
    std::array::from_fn(|at| ink[at] * alpha + under[at] * (1.0 - alpha))
}

fn luminance(colour: [f64; 3]) -> f64 {
    let linear = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(colour[0]) + 0.7152 * linear(colour[1]) + 0.0722 * linear(colour[2])
}

const SCENES: [&str; 11] = [
    "issues-browser",
    "issues-browser-narrow",
    "issues-create-template",
    "issues-create-form",
    "issues-rate-limited",
    "issues-filters",
    "issues-labels",
    "issues-views",
    "issues-edit",
    "issues-read-only",
    "issues-comment-failed",
];

#[test]
fn every_word_of_the_browsers_reads_against_what_it_stands_on() {
    let mut low = Vec::new();
    for form in [Form::Light, Form::Dark] {
        for scene in SCENES {
            let mut rt = Opening::new().theme(Theme::NEUTRAL).os(form).open().rt;
            pose(&mut rt, scene);
            rt.frame(0.5);
            let elements = rt.elements();
            for element in &elements {
                let Some(ink) = element.text_color.filter(|_| {
                    element
                        .text
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                }) else {
                    continue;
                };
                let mut over = Vec::new();
                let mut keys = Vec::new();
                let mut at = element.parent;
                let mut faded = element.opacity < 0.99;
                over.push(element.fill);
                while let Some(parent) = at {
                    let parent = &elements[parent];
                    over.push(parent.fill);
                    keys.extend(parent.key.clone());
                    faded |= parent.opacity < 0.99;
                    at = parent.parent;
                }
                // The browser's own words: the Sidebar's foot and the window's band are others', a disabled control's
                // are dimmed on purpose, and a body's code is the theme's.
                let ours = keys.iter().any(|key| {
                    [
                        inbox::LIST_KEY,
                        reader::READER_KEY,
                        inspector::INSPECTOR_KEY,
                        create::DIALOG_KEY,
                        popovers::POPOVER_KEY,
                    ]
                    .iter()
                    .any(|part| key.starts_with(part))
                }) && !faded
                    && !keys
                        .iter()
                        .any(|key| key.ends_with("-body") || key == reader::BODY_KEY);
                if !ours {
                    continue;
                }
                let ground = over
                    .iter()
                    .rev()
                    .fold([1.0; 3], |under, fill| laid(*fill, under));
                let (a, b) = (luminance(laid(ink, ground)), luminance(ground));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                if ratio < 4.5 {
                    low.push(format!(
                        "{form:?} {scene}: {:?} {ratio:.2} in {:?}",
                        element.text,
                        keys.first()
                    ));
                }
            }
        }
    }
    low.sort();
    low.dedup();
    assert!(low.is_empty(), "{low:#?}");
}

#[test]
fn every_control_has_a_name_and_no_two_of_a_scene_share_one() {
    for scene in SCENES {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, scene);
        rt.frame(0.5);
        let mut names = std::collections::BTreeMap::<String, Vec<String>>::new();
        let tree = rt.accessibility_json();
        let mut nodes = vec![&tree];
        while let Some(node) = nodes.pop() {
            nodes.extend(node["children"].as_array().into_iter().flatten());
            let key = node["key"].as_str().unwrap_or_default();
            let acts = node["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "click"));
            if !acts || !(key.starts_with("issue") || key.starts_with("band-issues")) {
                continue;
            }
            let name = node["name"].as_str().unwrap_or_default().trim();
            assert!(!name.is_empty(), "{scene}: {key} has no name: {node}");
            names
                .entry(name.to_owned())
                .or_default()
                .push(key.to_owned());
        }
        assert!(names.len() > 5, "{scene}: {names:?}");
        let shared = names
            .into_iter()
            .filter(|(name, keys)| keys.len() > 1 && name != "Add a reaction")
            .collect::<Vec<_>>();
        assert!(shared.is_empty(), "{scene}: {shared:?}");
    }
}

// ---- What the review asked to be held ----

#[test]
fn the_filters_open_hold_back_no_chord_and_shut_with_the_sidebar() {
    let mut desk = Desk::open();
    desk.press(inbox::FILTERS_KEY);
    assert!(desk.shows(inbox::FILTERS_PANEL_KEY));
    assert!(!desk.rt.state.has_open_menu() && !desk.rt.state.window_covered());
    let platform = Platform::current();
    let mods = Mods {
        cmd: platform == Platform::Mac,
        ctrl: platform != Platform::Mac,
        shift: true,
        ..Mods::default()
    };
    desk.chord(Key::Command('p'), mods);
    assert!(desk.rt.state.model.command_palette().is_open());
    desk.key(Key::Escape);
    assert!(
        desk.shows(inbox::FILTERS_PANEL_KEY),
        "they stand as they did"
    );
    // With the keys elsewhere, the Sidebar giving way shuts them all the same.
    desk.press(reader::COMMENT_KEY);
    desk.resize(620.0, 760.0);
    assert!(!desk.rt.state.issues.filters_open);
    desk.resize(1280.0, 800.0);
    assert!(!desk.shows(inbox::FILTERS_PANEL_KEY));
}

#[test]
fn an_image_put_in_anothers_place_is_asked_for_in_its_stead() {
    let mut desk = Desk::over(|world| {
        world.issue(&Origin::Local, "128").unwrap().body =
            "![Shot](https://github.com/user-attachments/assets/before.png)".to_owned();
    });
    let urls = |desk: &Desk| {
        desk.others
            .iter()
            .filter_map(|other| match other {
                RuntimeRequest::FetchForgeMedia { media, .. } => {
                    media.url.rsplit('/').next().map(str::to_owned)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(urls(&desk), ["before.png"]);
    desk.world.issue(&Origin::Local, "128").unwrap().body =
        "![Shot](https://github.com/user-attachments/assets/after.png)".to_owned();
    desk.press(inbox::REFRESH_KEY);
    assert_eq!(urls(&desk), ["before.png", "after.png"]);
    assert_eq!(
        desk.rt.state.issues.shown.len(),
        1,
        "the first is let go of"
    );
    // An edit stands in the body's place, its images with it.
    desk.press(reader::EDIT_KEY);
    desk.settle();
    assert!(desk.rt.state.issues.shown.is_empty());
}

#[test]
fn a_long_thread_builds_only_what_is_near_view_and_fetches_no_more() {
    let mut desk = Desk::over(|world| {
        let issue = world.issue(&Origin::Local, "128").unwrap();
        issue.body = "Short".to_owned();
        issue.timeline.clear();
        issue.comments_cursor = None;
        issue.comments = (0..200)
            .map(|at| {
                fixtures::issues::comment(
                    &format!("long-{at}"),
                    "lin",
                    &format!("Comment {at}\n\n![Shot](https://github.com/user-attachments/assets/{at}.png)"),
                    NOW - 1_000_000 + at,
                )
            })
            .collect();
    });
    let built = |desk: &Desk| {
        (0..200)
            .filter(|at| desk.shows(&reader::comment_key(&format!("long-{at}"))))
            .collect::<Vec<_>>()
    };
    let first = built(&desk);
    assert!(first.contains(&0) && first.len() < 60, "{first:?}");
    assert!(desk.rt.state.issues.shown.len() < 30);
    let at = desk.rt.state.model.issues().selected().unwrap();
    for _ in 0..3 {
        let scroll = reader::scroll_key(&at);
        desk.rt
            .update(move |_, tx| tx.scroll_to_bottom_instant(scroll));
        desk.settle();
    }
    let last = built(&desk);
    assert!(last.contains(&199) && !last.contains(&0), "{last:?}");
    let shown = &desk.rt.state.issues.shown;
    assert!(
        !shown.is_empty() && shown.iter().all(|media| !media.url.ends_with("/0.png")),
        "what the list let go of went with it: {shown:?}"
    );
    // A reaction's picker stands by a comment near the foot.
    desk.press(&reader::react_key(Some("long-199")));
    assert!(desk.shows(popovers::POPOVER_KEY));
}

#[test]
fn a_single_older_comment_is_counted_as_one_and_many_as_many() {
    for (count, words) in [
        (3, "Load 1 older comment"),
        (13, "Load 11 older comments"),
        (23, "Load 21 older comments"),
    ] {
        let desk = Desk::over(|world| {
            let issue = world.issue(&Origin::Local, "128").unwrap();
            issue.summary.comment_count = count;
        });
        assert_eq!(desk.text(reader::OLDER_KEY), words);
    }
}

#[test]
fn a_templates_labels_are_shown_in_their_own_colours() {
    let mut desk = Desk::open();
    desk.press(inbox::NEW_KEY);
    desk.press(&create::template_key(0));
    let Some(IssuesSheet::Create(sheet)) = desk.rt.state.model.issues().sheet() else {
        panic!("the form is open");
    };
    assert_eq!(sheet.label("bug").color.as_deref(), Some("d73a4a"));
    assert_eq!(sheet.label("nonesuch").color, None);
}

#[test]
fn what_acts_on_a_view_is_no_part_of_the_list_of_them() {
    let mut desk = Desk::open();
    desk.press(inbox::VIEWS_KEY);
    let tree = desk.rt.accessibility_json();
    fn lists<'a>(node: &'a rune::rune_json::Value, found: &mut Vec<&'a rune::rune_json::Value>) {
        if node["role"] == "list-box" || node["role"] == "listbox" {
            found.push(node);
        }
        for child in node["children"].as_array().into_iter().flatten() {
            lists(child, found);
        }
    }
    let mut found = Vec::new();
    lists(&tree, &mut found);
    let views = found
        .into_iter()
        .find(|list| list["name"] == "Views")
        .expect("the views are a list");
    assert!(a11y_node(views, &popovers::row_key(3)).is_some());
    assert!(a11y_node(views, &popovers::rename_key(3)).is_none());
    assert!(a11y_node(&tree, &popovers::rename_key(3)).is_some());
}

#[test]
fn a_body_two_issues_share_asks_for_its_image_of_each_ones_own_server() {
    let shared = "![Shot](https://github.com/user-attachments/assets/shared.png)";
    let mut desk = Desk::over(|world| {
        world.issue(&Origin::Local, "128").unwrap().body = shared.to_owned();
        world.issue(&studio(), "9").unwrap().body = shared.to_owned();
    });
    let asked_of = |desk: &Desk| {
        desk.others
            .iter()
            .filter_map(|other| match other {
                RuntimeRequest::FetchForgeMedia { media, .. } => Some(media.origin.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(asked_of(&desk), [Origin::Local]);
    // Neither is here yet, so nothing but whose it is tells the two drawings apart.
    desk.press(&desk.row("9"));
    assert_eq!(asked_of(&desk), [Origin::Local, studio()]);
    assert_eq!(desk.rt.state.issues.shown[0].origin, studio());
}

#[test]
fn what_happened_keeps_its_row_as_older_comments_come_in_above_it() {
    let mut desk = Desk::open();
    // Two comments and four events, the last event after the first comment.
    let mentioned = reader::event_key(3);
    let said = desk.said(&mentioned);
    assert!(said.contains("mentioned this in"), "{said}");
    desk.press(reader::OLDER_KEY);
    assert!(desk.shows(&reader::comment_key("c0")));
    assert_eq!(desk.said(&mentioned), said);
}

#[test]
fn issue_bodies_and_comments_offer_focusable_copy_buttons_for_code_and_quotes() {
    use std::time::Duration;

    use crate::markdown_copy::{code_copy_key, diff_copy_key, quote_copy_key};

    let mut desk = Desk::over(|world| {
        let issue = world.issue(&Origin::Local, "128").unwrap();
        issue.body = concat!(
            "```rust\n",
            "let issue_code = 42;\n",
            "```\n\n",
            "```diff\n",
            "-before\n",
            "+after\n",
            "```\n\n",
            "> Quoted from the bug report.\n",
        )
        .to_owned();
        if let Some(comment) = issue.comments.last_mut() {
            comment.body = "> Comment quote\n\n```sh\ncargo check\n```\n".to_owned();
        }
    });
    let last_comment_id = desk
        .world
        .issue(&Origin::Local, "128")
        .unwrap()
        .comments
        .last()
        .unwrap()
        .id
        .clone();

    desk.rt.update(|window, _| {
        window.timings.markdown_copy_feedback = Duration::from_secs(2);
    });
    desk.press(&desk.row("128"));

    let body_code = code_copy_key(reader::BODY_KEY, 0);
    let body_diff = diff_copy_key(reader::BODY_KEY, 0);
    let body_quote = quote_copy_key(reader::BODY_KEY, 0);
    let comment_owner = reader::comment_body_key(&last_comment_id);
    let comment_quote = quote_copy_key(&comment_owner, 0);
    let comment_code = code_copy_key(&comment_owner, 0);

    // Issue body copy buttons work and confirm through body memo invalidation.
    desk.press(&body_code);
    assert_eq!(
        desk.recorded.copied.borrow().last().map(String::as_str),
        Some("let issue_code = 42;")
    );
    assert_eq!(
        element(&desk.rt, &body_code).label.as_deref(),
        Some("Copied")
    );

    desk.press(&body_diff);
    assert_eq!(
        desk.recorded.copied.borrow().last().map(String::as_str),
        Some("-before\n+after")
    );
    assert_eq!(
        element(&desk.rt, &body_diff).label.as_deref(),
        Some("Copied")
    );
    assert_eq!(
        element(&desk.rt, &body_code).label.as_deref(),
        Some("Copy code")
    );

    desk.press(&body_quote);
    assert_eq!(
        desk.recorded.copied.borrow().last().map(String::as_str),
        Some("Quoted from the bug report.")
    );
    assert_eq!(
        element(&desk.rt, &body_quote).label.as_deref(),
        Some("Copied")
    );

    // Comment copy buttons work too.
    desk.press(&comment_quote);
    assert_eq!(
        desk.recorded.copied.borrow().last().map(String::as_str),
        Some("Comment quote")
    );
    assert_eq!(
        element(&desk.rt, &comment_quote).label.as_deref(),
        Some("Copied")
    );

    desk.press(&comment_code);
    assert_eq!(
        desk.recorded.copied.borrow().last().map(String::as_str),
        Some("cargo check")
    );
    assert_eq!(
        element(&desk.rt, &comment_code).label.as_deref(),
        Some("Copied")
    );

    // Issues browser copy buttons are keyboard-focusable (revealed on focus via `hover_group`).
    desk.rt.set_full_keyboard_access(true);
    desk.rt.update({
        let key = body_code.clone();
        move |_, tx| tx.focus_when_shown(key, true)
    });
    desk.rt.frame(0.0);
    assert!(
        element(&desk.rt, &body_code).focused,
        "Issues browser copy buttons accept keyboard focus"
    );

    // Confirmation reverts after the timeout elapses (`Desk::press` already advanced 1.0s).
    desk.rt.frame(1.2);
    assert_eq!(
        element(&desk.rt, &comment_code).label.as_deref(),
        Some("Copy code")
    );
}

#[test]
fn issue_description_and_comments_render_mermaid_with_independent_keyboard_source_toggles() {
    let mut desk = Desk::over(|world| {
        let issue = world.issue(&Origin::Local, "128").unwrap();
        issue.body = "Architecture:\n\n```mermaid\nstateDiagram-v2\n  title Issue lifecycle\n  [*] --> Open\n  Open --> Closed\n```\n\n```mermaid\nkanban\n  Backlog\n```\n"
            .to_owned();
        if let Some(comment) = issue.comments.first_mut() {
            comment.body =
                "```mermaid\nflowchart LR\n  title Follow-up\n  A --> B\n```\n".to_owned();
        }
    });

    // Issue description renders its valid diagram with accessible name and falls back on unsupported diagram.
    let desc_d0 = crate::mermaid::diagram_key(reader::BODY_KEY, 0);
    let desc_t0 = crate::mermaid::toggle_key(reader::BODY_KEY, 0);
    let desc_s0 = crate::mermaid::source_key(reader::BODY_KEY, 0);
    let desc_d1 = crate::mermaid::diagram_key(reader::BODY_KEY, 1);
    let desc_r1 = crate::mermaid::reason_key(reader::BODY_KEY, 1);
    assert!(
        within(&desk.rt, &desc_d0)
            .iter()
            .any(|e| e.key.as_deref() == Some("card")),
        "issue description renders Mermaid diagram"
    );
    let desc_fig = within(&desk.rt, &desc_d0)
        .into_iter()
        .find(|e| e.role == "figure")
        .expect("description diagram figure");
    assert_eq!(
        desc_fig.label.as_deref(),
        Some("State diagram: Issue lifecycle")
    );
    assert!(
        !within(&desk.rt, &desc_d1)
            .iter()
            .any(|e| e.key.as_deref() == Some("card")),
        "unsupported diagram in issue description falls back"
    );
    assert_eq!(
        text_of(&desk.rt, &desc_r1),
        "Unsupported diagram type: kanban"
    );

    // Comment renders its own Mermaid diagram independently.
    let comment_id = desk.world.issue(&Origin::Local, "128").unwrap().comments[0]
        .id
        .clone();
    let comment_body_key = reader::comment_body_key(&comment_id);
    let comment_d0 = crate::mermaid::diagram_key(&comment_body_key, 0);
    assert!(
        within(&desk.rt, &comment_d0)
            .iter()
            .any(|e| e.key.as_deref() == Some("card")),
        "issue comment renders Mermaid diagram"
    );

    // Keyboard toggle on the issue description's diagram leaves the comment's diagram rendered.
    desk.rt.set_full_keyboard_access(true);
    desk.rt.update({
        let key = desc_t0.clone();
        move |_, tx| tx.focus(key, true)
    });
    desk.settle();
    desk.rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    desk.settle();
    assert!(
        find(&desk.rt, &desc_s0).is_some(),
        "Space toggles issue description diagram to source"
    );
    assert!(
        text_of(&desk.rt, &desc_s0).contains("Open --> Closed"),
        "source text shown"
    );
    assert!(
        within(&desk.rt, &comment_d0)
            .iter()
            .any(|e| e.key.as_deref() == Some("card")),
        "comment diagram remains rendered"
    );

    desk.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    desk.settle();
    assert!(
        within(&desk.rt, &desc_d0)
            .iter()
            .any(|e| e.key.as_deref() == Some("card")),
        "Return toggles issue description diagram back to rendered view"
    );

    // Issue description diagram exposes Expand, Copy source, Copy image, Save as SVG and Save as PNG;
    // expanding via keyboard and dismissing via Esc restores focus to the originating button.
    let desc_e0 = crate::mermaid::expand_key(reader::BODY_KEY, 0);
    let desc_cs0 = crate::mermaid::copy_source_key(reader::BODY_KEY, 0);
    let desc_ci0 = crate::mermaid::copy_image_key(reader::BODY_KEY, 0);
    let desc_svg0 = crate::mermaid::save_svg_key(reader::BODY_KEY, 0);
    let desc_png0 = crate::mermaid::save_png_key(reader::BODY_KEY, 0);
    for key in [&desc_e0, &desc_cs0, &desc_ci0, &desc_svg0, &desc_png0] {
        assert!(
            find(&desk.rt, key).is_some(),
            "missing issue diagram toolbar control {key}"
        );
    }
    desk.press(&desc_cs0);
    assert!(
        desk.recorded
            .copied
            .borrow()
            .last()
            .is_some_and(|s| s.contains("stateDiagram-v2") && !s.contains("```")),
        "Copy source on issue diagram yields raw Mermaid without fence"
    );
    desk.rt.update({
        let key = desc_e0.clone();
        move |_, tx| tx.focus(key, true)
    });
    desk.settle();
    desk.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    desk.settle();
    assert!(desk.rt.state.mermaid_viewer_open());
    desk.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    desk.settle();
    assert!(!desk.rt.state.mermaid_viewer_open());
    let restored = desk
        .rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.focused)
        .and_then(|e| e.key);
    assert_eq!(
        restored.as_deref(),
        Some(desc_e0.as_str()),
        "dismissing expanded viewer restores focus to issue description Expand button"
    );
}
