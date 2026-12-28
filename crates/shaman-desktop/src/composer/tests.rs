//! The composer played key by key, with no Server and no tokio: what each key did to the draft the model holds, to
//! what the window asked of its run, and to what the composer reads as, read off the element tree.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AdmitPromptRequest, MessageStatus, PromptDelivery, SessionReference, SessionSnapshot,
    TurnStatus,
};

use super::*;
use crate::fixtures;
use crate::testing::{asked, element, find, hand, opened, press, running, text_of};
use crate::transcript::LATEST;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

/// A Session of `turns` settled Turns and, where `working`, one still at work.
fn session(title: &str, turns: usize, working: bool) -> SessionSnapshot {
    let mut snapshot = fixtures::snapshot(&fixtures::session(), title);
    fixtures::conversation(&mut snapshot, turns);
    if !working {
        snapshot.turns.last_mut().unwrap().status = TurnStatus::Completed;
        snapshot.messages.last_mut().unwrap().status = MessageStatus::Completed;
        snapshot.session.status = shaman_protocol::SessionStatus::Idle;
    }
    snapshot
}

fn reference(snapshot: &SessionSnapshot) -> SessionReference {
    SessionReference::new(Default::default(), snapshot.session.id)
}

/// A window whose run has listed `sessions`, with the first of them open and the keys in its composer, as the reader
/// opening it from the list leaves them; what it asked so far read.
fn reading(sessions: &[&SessionSnapshot]) -> (Runtime<Window>, Replies) {
    let (rt, replies, _) = reading_recorded(sessions);
    (rt, replies)
}

/// As [`reading`], with what the OS's services were asked.
fn reading_recorded(
    sessions: &[&SessionSnapshot],
) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let crate::testing::Opened {
        mut rt, recorded, ..
    } = opened();
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("the window asks for this machine's Sessions as its run begins");
    let listed = sessions
        .iter()
        .map(|snapshot| fixtures::listed(&snapshot.session, &snapshot.title))
        .collect();
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: listed,
        },
    );
    open(&mut rt, sessions[0]);
    asked(&mut replies);
    (rt, replies, recorded)
}

/// Opens the listed Session `snapshot` from its row in the Sidebar, and lands it as its attach answers.
fn open(rt: &mut Runtime<Window>, snapshot: &SessionSnapshot) {
    press(rt, &crate::sessions::key_of(&reference(snapshot)));
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference: reference(snapshot),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(rt);
}

/// Frames until every row has eased to its height and the scroll to where it is going.
fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

/// `count` frames, a sixtieth of a second each.
fn frames(rt: &mut Runtime<Window>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

/// `key` pressed with `mods`, and drawn.
fn chord(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

/// `key` pressed alone, and drawn.
fn tap(rt: &mut Runtime<Window>, key: Key) {
    chord(rt, key, Mods::default());
}

/// `words` typed where the caret is.
fn typed(rt: &mut Runtime<Window>, words: &str) {
    tap(rt, Key::Text(words.to_owned()));
}

const SHIFT: Mods = Mods {
    shift: true,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};
const ALT: Mods = Mods {
    alt: true,
    ..SHIFT_OFF
};
/// The Control key, as a test sends it on any platform: off macOS this build reads it as the primary modifier too.
const CTRL: Mods = Mods {
    ctrl: true,
    ..SHIFT_OFF
};
/// The primary modifier alone, as a script sends it: ⌘ on a Mac, Ctrl elsewhere.
const PRIMARY: Mods = Mods {
    cmd: true,
    ..SHIFT_OFF
};
const SHIFT_OFF: Mods = Mods {
    shift: false,
    ..SHIFT
};

/// The draft of the Session in view, as the model holds it.
fn draft(rt: &Runtime<Window>) -> String {
    let key = rt.state.model.draft_in_view();
    rt.state.model.drafts().text(&key).to_owned()
}

/// Whether the composer's field holds the keys.
fn in_composer(rt: &Runtime<Window>) -> bool {
    element(rt, "composer").focused
}

/// Every Prompt the window asked a Session to admit since this was last asked.
fn admitted(replies: &mut Replies) -> Vec<AdmitPromptRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request),
            _ => None,
        })
        .collect()
}

/// Whether the window asked its run to interrupt a Session since this was last asked.
fn interrupted(replies: &mut Replies) -> bool {
    asked(replies)
        .iter()
        .any(|ask| matches!(ask, Ask::Model(ClientTransition::InterruptSession { .. })))
}

/// What the composer's button says, as the reader is told it, and the words it prints of its key, if any.
fn button(rt: &Runtime<Window>) -> (String, Option<String>) {
    let button = element(rt, "composer-button");
    assert_eq!(button.role, "button");
    let printed = find(rt, "composer-button-keys").and_then(|keys| keys.text);
    (button.label.unwrap_or_default(), printed)
}

/// The Prompt the window just asked `snapshot`'s Session to admit, admitted by it and delivered, as its Server would
/// answer and then report it: the model follows a Prompt it sent until its Session reports it.
fn delivered(
    rt: &mut Runtime<Window>,
    snapshot: &mut SessionSnapshot,
    request: AdmitPromptRequest,
) {
    let prompt = request.prompt;
    hand(
        rt,
        RuntimeEvent::PromptAdmitted {
            session: reference(snapshot),
            prompt_id: prompt.id,
        },
    );
    snapshot.revision = shaman_protocol::SessionRevision(snapshot.revision.0 + 1);
    let order = snapshot.prompts.len() as u64 + 1;
    snapshot.prompts.push(shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: request.delivery,
        admission_order: shaman_protocol::PromptOrder(order),
        status: shaman_protocol::PromptStatus::Delivered,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    hand(
        rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
            snapshot.clone(),
        )),
    );
}

#[test]
fn return_sends_and_steers_a_working_turn_and_alt_return_queues() {
    let idle = session("Idle", 1, false);
    let working = session("Working", 1, true);
    let (mut rt, mut replies) = reading(&[&idle, &working]);
    assert!(
        in_composer(&rt),
        "opening a Session puts the keys in its composer"
    );
    assert_eq!(button(&rt).0, SEND);

    typed(&mut rt, "begin");
    tap(&mut rt, Key::Enter);
    let sent = admitted(&mut replies);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (sent[0].prompt.text.as_str(), sent[0].delivery),
        ("begin", PromptDelivery::Steer)
    );
    assert_eq!(
        text_of(&rt, "composer"),
        "",
        "the draft is spent as it sends"
    );
    assert!(in_composer(&rt), "and the keys stay in the composer");
    // One Prompt is on its way at a time: its Session reports it before the next is sent.
    let mut idle = idle;
    delivered(&mut rt, &mut idle, sent.into_iter().next().unwrap());

    let mut working = working;
    open(&mut rt, &working);
    assert!(in_composer(&rt));
    typed(&mut rt, "and also");
    assert_eq!(
        button(&rt).0,
        STEER,
        "something typed under a working Turn steers it"
    );
    tap(&mut rt, Key::Enter);
    let steered = admitted(&mut replies);
    assert_eq!(
        (steered[0].prompt.text.as_str(), steered[0].delivery),
        ("and also", PromptDelivery::Steer)
    );
    delivered(&mut rt, &mut working, steered.into_iter().next().unwrap());

    typed(&mut rt, "after that");
    chord(&mut rt, Key::Enter, ALT);
    let queued = admitted(&mut replies);
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (queued[0].prompt.text.as_str(), queued[0].delivery),
        ("after that", PromptDelivery::Queue)
    );
    assert_eq!(draft(&rt), "");
}

#[test]
fn shift_ctrl_and_cmd_return_and_ctrl_j_are_a_new_line_and_send_nothing() {
    for platform in Platform::ALL {
        let name = platform.name();
        let idle = session("Lines", 1, false);
        let (mut rt, mut replies) = reading(&[&idle]);
        rt.update(move |window, _| window.platform = platform);
        rt.frame(0.0);
        typed(&mut rt, "one");
        chord(&mut rt, Key::Enter, SHIFT);
        typed(&mut rt, "two");
        chord(&mut rt, Key::Enter, CTRL);
        typed(&mut rt, "three");
        // Ctrl+J: a Mac's Control key types the letter, which no field takes; off macOS Ctrl is the command chord.
        let j = match platform {
            Platform::Mac => Key::Text("j".to_owned()),
            Platform::Windows | Platform::Linux => Key::Command('j'),
        };
        chord(&mut rt, j, CTRL);
        typed(&mut rt, "four");
        let mut expected = "one\ntwo\nthree\nfour".to_owned();
        if platform == Platform::Mac {
            // ⌘Return.
            chord(&mut rt, Key::Enter, PRIMARY);
            typed(&mut rt, "five");
            expected.push_str("\nfive");
        }
        assert_eq!(
            draft(&rt),
            expected,
            "{name}: each is a line break in the draft"
        );
        assert_eq!(
            text_of(&rt, "composer"),
            expected,
            "{name}: and in the field"
        );
        assert!(admitted(&mut replies).is_empty(), "{name}: nothing is sent");
        assert!(
            rt.state.model.composer_line().is_none(),
            "{name}: nor refused"
        );
    }
}

#[test]
fn esc_arms_the_interrupt_a_second_stops_and_any_other_key_disarms() {
    let working = session("Working", 1, true);
    let (mut rt, mut replies) = reading(&[&working]);
    assert_eq!(
        button(&rt),
        (STOP.to_owned(), Some(STOP_KEY.to_owned())),
        "under a working Turn with nothing typed the button is Stop"
    );

    tap(&mut rt, Key::Escape);
    assert_eq!(button(&rt), (STOP.to_owned(), Some(STOP_ARMED.to_owned())));
    assert!(!interrupted(&mut replies), "one Esc only arms");
    assert!(in_composer(&rt), "Esc never leaves the field");

    tap(&mut rt, Key::Left);
    assert_eq!(
        button(&rt),
        (STOP.to_owned(), Some(STOP_KEY.to_owned())),
        "another key disarms"
    );
    tap(&mut rt, Key::Escape);
    typed(&mut rt, "x");
    assert!(
        !rt.state.model.interrupt_armed(),
        "as one that types does, typing as it does"
    );
    assert_eq!(draft(&rt), "x");
    tap(&mut rt, Key::Backspace);

    tap(&mut rt, Key::Escape);
    tap(&mut rt, Key::Escape);
    assert!(interrupted(&mut replies), "a second Esc stops the Turn");
    assert!(in_composer(&rt));
}

#[test]
fn stop_pressed_stops_the_turn_and_leaves_the_keys_in_the_composer() {
    let working = session("Working", 1, true);
    let (mut rt, mut replies) = reading(&[&working]);
    press(&mut rt, "composer-button");
    assert!(interrupted(&mut replies), "Stop stops at one press");
    assert!(in_composer(&rt), "and leaves the keys where they were");
}

#[test]
fn esc_never_clears_a_draft_nor_does_any_key() {
    for working in [false, true] {
        let snapshot = session("Kept", 1, working);
        let (mut rt, _) = reading(&[&snapshot]);
        typed(&mut rt, "keep this");
        for _ in 0..3 {
            tap(&mut rt, Key::Escape);
        }
        // The TUI's Ctrl+C, which clears its draft, is copy in a window.
        chord(&mut rt, Key::Command('c'), PRIMARY);
        assert_eq!(draft(&rt), "keep this", "working: {working}");
        assert_eq!(text_of(&rt, "composer"), "keep this");
        assert!(
            in_composer(&rt),
            "working: {working}: the keys stay in the field"
        );
    }
}

#[test]
fn up_at_the_very_start_recalls_the_prompt_before_and_down_at_the_very_end_the_one_after() {
    let mut idle = session("History", 1, false);
    let (mut rt, mut replies) = reading(&[&idle]);
    for words in ["first", "second"] {
        typed(&mut rt, words);
        tap(&mut rt, Key::Enter);
        let request = admitted(&mut replies).remove(0);
        delivered(&mut rt, &mut idle, request);
    }

    typed(&mut rt, "now");
    tap(&mut rt, Key::Up);
    assert_eq!(
        text_of(&rt, "composer"),
        "now",
        "↑ from the draft's end takes the caret to its start, as the editor's own"
    );
    assert_eq!(rt.state.composer.focus, 0);
    tap(&mut rt, Key::Up);
    assert_eq!(
        text_of(&rt, "composer"),
        "second",
        "↑ at the very start recalls"
    );
    assert_eq!(
        draft(&rt),
        "second",
        "the model hands the recalled draft over"
    );
    assert_eq!(rt.state.composer.focus, 0, "its caret at the start");
    tap(&mut rt, Key::Up);
    assert_eq!(text_of(&rt, "composer"), "first");
    tap(&mut rt, Key::Down);
    assert_eq!(
        text_of(&rt, "composer"),
        "first",
        "↓ short of the end takes the caret to it"
    );
    tap(&mut rt, Key::Down);
    assert_eq!(
        text_of(&rt, "composer"),
        "second",
        "↓ at the very end goes on"
    );
    assert_eq!(rt.state.composer.focus, "second".len());
    tap(&mut rt, Key::Down);
    assert_eq!(
        text_of(&rt, "composer"),
        "now",
        "and past the latest, what was being written"
    );
    assert!(in_composer(&rt));
    assert!(admitted(&mut replies).is_empty());
}

#[test]
fn the_keys_stay_in_the_composer_as_its_view_is_replaced_and_after_any_press() {
    let first = session("First", 3, false);
    let second = session("Second", 3, true);
    let (mut rt, _) = reading(&[&first, &second]);
    assert!(in_composer(&rt));

    // The keys put on the button, the Session in view replaced puts them in its composer again.
    tap(&mut rt, Key::Tab);
    assert!(!in_composer(&rt));
    open(&mut rt, &second);
    assert!(in_composer(&rt), "the Session in view replaced");

    let row = rt
        .state
        .model
        .transcript_rows()
        .unwrap()
        .rows()
        .first()
        .copied()
        .unwrap()
        .key
        .to_string();
    press(&mut rt, &row);
    assert!(in_composer(&rt), "a press on a Transcript row");

    press(&mut rt, "composer-button");
    assert!(in_composer(&rt), "a press on the composer's button");

    press(&mut rt, "aside-toggle");
    assert!(in_composer(&rt), "a press on a button of the band");

    open(&mut rt, &first);
    // Opening another Session puts the keys back in its composer whatever the row does, so the row pressed is the
    // open Session's own, which opens nothing.
    press(&mut rt, &crate::sessions::key_of(&reference(&first)));
    assert!(in_composer(&rt), "a press on a Sidebar row");
}

#[test]
fn latest_in_an_idle_session_keeps_the_draft_and_its_caret() {
    let idle = session("Idle", 30, false);
    let (mut rt, _) = reading(&[&idle]);
    typed(&mut rt, "still writing");
    rt.update(|w, _| w.composer.set_caret(5));
    tap(&mut rt, Key::PageUp);
    frames(&mut rt, 30);
    assert!(find(&rt, crate::transcript::WORKING_INDICATOR).is_none());
    press(&mut rt, LATEST);
    frames(&mut rt, 30);
    assert!(find(&rt, LATEST).is_none());
    assert_eq!(draft(&rt), "still writing");
    assert_eq!(rt.state.composer.focus, 5);
    assert!(in_composer(&rt));
}

#[test]
fn page_up_and_down_page_the_transcript_and_the_follow_chord_follows_from_the_drafts_end() {
    for platform in Platform::ALL {
        let name = platform.name();
        let long = session("Long", 30, true);
        let (mut rt, _) = reading(&[&long]);
        rt.update(move |window, _| window.platform = platform);
        settle(&mut rt);
        let viewport = crate::transcript::viewport_key(&reference(&long));
        let at_foot = |rt: &Runtime<Window>| rt.scroll_at_bottom(&viewport) == Some(true);
        assert!(at_foot(&rt), "{name}: the Transcript opens at its foot");

        tap(&mut rt, Key::PageUp);
        frames(&mut rt, 30);
        assert!(!at_foot(&rt), "{name}: PageUp pages it back");
        assert!(in_composer(&rt), "{name}: from the composer");
        tap(&mut rt, Key::PageDown);
        frames(&mut rt, 30);
        assert!(at_foot(&rt), "{name}: PageDown pages it on");

        tap(&mut rt, Key::PageUp);
        tap(&mut rt, Key::PageUp);
        frames(&mut rt, 30);
        let follow = match platform {
            Platform::Mac => (Key::Down, PRIMARY),
            Platform::Windows | Platform::Linux => (Key::End, CTRL),
        };
        typed(&mut rt, "words");
        rt.update(|window, _| window.composer.set_caret(0));
        rt.frame(0.0);
        chord(&mut rt, follow.0.clone(), follow.1);
        frames(&mut rt, 60);
        assert!(
            !at_foot(&rt),
            "{name}: short of the draft's end the chord does not follow"
        );
        rt.update(|window, _| window.composer.set_caret(window.composer.text.len()));
        rt.frame(0.0);
        chord(&mut rt, follow.0.clone(), follow.1);
        frames(&mut rt, 60);
        assert!(at_foot(&rt), "{name}: at its end it follows the latest");
        assert_eq!(draft(&rt), "words");
    }
}

#[test]
fn a_refusal_is_said_on_the_composer_line_a_polite_status_region() {
    let idle = session("Refused", 1, false);
    let (mut rt, mut replies) = reading(&[&idle]);
    let region = |rt: &Runtime<Window>| {
        rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("composer-status"))
            .map(|(_, node)| (node.live(), node.role()))
    };
    assert_eq!(
        region(&rt),
        Some((
            Some(rune::rune_a11y::Live::Polite),
            rune::rune_a11y::Role::Status
        )),
        "the composer line stands as a polite status region before it says anything"
    );
    assert!(find(&rt, "composer-line").is_none());

    tap(&mut rt, Key::Enter);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Prompt must contain non-whitespace text"
    );
    assert!(
        element(&rt, "composer-line").rect[1] < element(&rt, "composer-box").rect[1],
        "over the composer"
    );

    typed(&mut rt, "go");
    tap(&mut rt, Key::Enter);
    assert!(
        find(&rt, "composer-line").is_none(),
        "a Prompt sent clears it"
    );
    let prompt = admitted(&mut replies).remove(0).prompt;
    hand(
        &mut rt,
        RuntimeEvent::PromptAdmissionFailed {
            session: reference(&idle),
            prompt_id: prompt.id,
            error: "the Session is busy".to_owned(),
        },
    );
    let said = text_of(&rt, "composer-line");
    assert!(said.contains("the Session is busy"), "{said:?}");
    assert_eq!(
        region(&rt).map(|(live, _)| live),
        Some(Some(rune::rune_a11y::Live::Polite))
    );
}

#[test]
fn tab_leaves_the_field_for_the_composers_button() {
    let idle = session("Tab", 1, false);
    let (mut rt, _) = reading(&[&idle]);
    typed(&mut rt, "a draft");
    tap(&mut rt, Key::Tab);
    assert!(!in_composer(&rt), "Tab leaves the field");
    assert!(element(&rt, "composer-button").focused, "for its button");
    assert_eq!(draft(&rt), "a draft", "and writes nothing into the draft");
}

#[test]
fn the_box_grows_with_its_draft_and_the_button_stands_at_its_right() {
    let idle = session("Grows", 1, false);
    let (mut rt, _) = reading(&[&idle]);
    let one = element(&rt, "composer-box").rect[3];
    typed(&mut rt, "one");
    for line in ["two", "three"] {
        chord(&mut rt, Key::Enter, SHIFT);
        typed(&mut rt, line);
    }
    settle(&mut rt);
    let three = element(&rt, "composer-box").rect;
    assert!(three[3] > one, "{one} then {three:?}");
    let button = element(&rt, "composer-button").rect;
    let field = element(&rt, "composer").rect;
    assert!(
        (three[0] + three[2]) - (button[0] + button[2]) < 20.0,
        "the button at the box's right: {button:?} in {three:?}"
    );
    assert!(button[1] >= field[1] + field[3] - 0.5, "under the field");
}

/// Whether the reader is told the composer's button is disabled.
fn button_disabled(rt: &Runtime<Window>) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("composer-button"))
        .is_some_and(|(_, node)| node.is_disabled())
}

#[test]
fn a_session_on_its_way_or_failed_to_open_takes_a_draft_behind_a_disabled_send() {
    let first = session("First", 1, false);
    let second = session("Second", 1, false);
    let (mut rt, mut replies) = reading(&[&first, &second]);
    assert!(
        !button_disabled(&rt),
        "Send stands enabled in a Session open"
    );

    // On its way: its row pressed, its attach not yet answered.
    press(&mut rt, &crate::sessions::key_of(&reference(&second)));
    assert!(rt.state.model.open().is_loading());
    assert!(in_composer(&rt), "the keys are in its composer");
    typed(&mut rt, "while it opens");
    assert_eq!(draft(&rt), "while it opens", "which takes a draft");
    assert_eq!(button(&rt).0, SEND);
    assert!(button_disabled(&rt), "behind a disabled Send");
    tap(&mut rt, Key::Enter);
    press(&mut rt, "composer-button");
    assert!(
        in_composer(&rt),
        "a press on the disabled Send leaves the keys in the composer"
    );
    assert!(admitted(&mut replies).is_empty(), "Return sends nothing");
    assert_eq!(draft(&rt), "while it opens", "and the draft stands");

    // Failed to open.
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: reference(&second),
            failure: shaman_client_model::session::AttachFailure {
                error: "the Session could not be read".to_owned(),
                session_not_found: false,
                remote_unreachable: false,
            },
        },
    );
    assert!(find(&rt, "opening-error").is_some());
    assert!(
        in_composer(&rt),
        "the keys stay in the composer as the pane says so"
    );
    assert_eq!(text_of(&rt, "composer"), "while it opens");
    typed(&mut rt, " still");
    assert_eq!(draft(&rt), "while it opens still");
    assert!(button_disabled(&rt));
    tap(&mut rt, Key::Enter);
    assert!(admitted(&mut replies).is_empty(), "nothing is sent to it");
    assert!(
        element(&rt, "opening-error").rect[1] < element(&rt, "composer-box").rect[1],
        "the composer stands under what the pane says"
    );
}

#[test]
fn an_armed_interrupt_lapses_on_the_frame_clock_and_esc_then_arms_it_again() {
    let working = session("Working", 1, true);
    let (mut rt, mut replies) = reading(&[&working]);
    tap(&mut rt, Key::Escape);
    assert_eq!(button(&rt).1.as_deref(), Some(STOP_ARMED));

    rt.frame(4.0);
    assert_eq!(
        button(&rt).1.as_deref(),
        Some(STOP_ARMED),
        "it stands within the model's time"
    );
    rt.frame(1.5);
    rt.frame(0.0);
    assert!(!rt.state.model.interrupt_armed(), "and lapses past it");
    assert_eq!(button(&rt).1.as_deref(), Some(STOP_KEY));

    tap(&mut rt, Key::Escape);
    assert!(!interrupted(&mut replies), "Esc after the lapse arms again");
    assert_eq!(button(&rt).1.as_deref(), Some(STOP_ARMED));
    tap(&mut rt, Key::Escape);
    assert!(interrupted(&mut replies), "and a second stops");
}

#[test]
fn a_held_esc_arms_the_interrupt_once_and_stops_nothing() {
    let working = session("Working", 1, true);
    let (mut rt, mut replies) = reading(&[&working]);
    tap(&mut rt, Key::Escape);
    for _ in 0..5 {
        rt.repeat_key(KeyEvent::from(Key::Escape));
        rt.frame(0.0);
    }
    assert!(!interrupted(&mut replies), "the repeats stop nothing");
    assert!(rt.state.model.interrupt_armed(), "and leave it armed");
}

#[test]
fn an_armed_interrupt_is_said_on_the_composer_line_whatever_is_typed() {
    let working = session("Working", 1, true);
    let (mut rt, _) = reading(&[&working]);
    typed(&mut rt, "a steer");
    tap(&mut rt, Key::Escape);
    assert_eq!(
        button(&rt).0,
        STEER,
        "the button stands for what Return does"
    );
    assert_eq!(text_of(&rt, "composer-line"), "esc again to interrupt");
    assert_eq!(draft(&rt), "a steer");
    tap(&mut rt, Key::Left);
    assert!(
        find(&rt, "composer-line").is_none(),
        "disarmed, it says nothing"
    );
}

#[test]
fn the_button_steers_only_where_a_turn_is_at_work() {
    // Working for a Prompt it has not delivered: something to stop, and no Turn to steer.
    let mut waiting = session("Waiting", 1, false);
    waiting.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let (mut rt, _) = reading(&[&waiting]);
    assert_eq!(button(&rt).0, STOP);
    typed(&mut rt, "next");
    assert_eq!(button(&rt).0, SEND);
}

#[test]
fn the_copy_chord_copies_the_latest_selection_the_transcripts_or_the_fields() {
    let idle = session("Copied", 1, false);
    let (mut rt, _, recorded) = reading_recorded(&[&idle]);
    let row = rt
        .state
        .model
        .transcript_rows()
        .unwrap()
        .rows()
        .first()
        .copied()
        .unwrap()
        .key
        .to_string();
    let said = text_of(&rt, &crate::transcript::text_key(&row));
    rt.update(|_, tx| tx.select_text(crate::transcript::text_key(&row), 0..8));
    rt.frame(0.0);
    assert!(in_composer(&rt), "the keys rest in the composer");

    chord(&mut rt, Key::Command('c'), PRIMARY);
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        [said[..8].to_owned()],
        "the copy chord copies the Transcript's selection"
    );

    // The Transcript reports its selection a frame after it is made.
    rt.frame(0.0);
    // A selection made in the field after the Transcript's is the latest, and the field's to copy.
    typed(&mut rt, "mine");
    rt.update(|window, _| window.composer.set_selection(0, 4));
    rt.frame(0.0);
    rt.copy_request = None;
    chord(&mut rt, Key::Command('c'), PRIMARY);
    assert_eq!(
        recorded.copied.borrow().len(),
        1,
        "a selection in the field is the field's to copy"
    );
    let copied = rt
        .copy_request
        .take()
        .map(|write| write.content().text().to_owned());
    assert_eq!(copied.as_deref(), Some("mine"));

    // One made in the Transcript after it is the latest again: it collapses the field's, and is what is copied.
    rt.update(|_, tx| tx.select_text(crate::transcript::text_key(&row), 0..5));
    // Rune tells the Transcript of the change in the frame after the selection lands.
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(
        (rt.state.composer.anchor, rt.state.composer.focus),
        (4, 4),
        "the field's selection collapses where its caret stood"
    );
    chord(&mut rt, Key::Command('c'), PRIMARY);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(&said[..5]),
        "the Transcript's is copied"
    );
    assert_eq!(draft(&rt), "mine", "and the draft stands");
}
