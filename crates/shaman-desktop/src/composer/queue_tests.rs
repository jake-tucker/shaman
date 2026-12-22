//! Headless Rune tests for queued Prompt cards, refused steers, returned Prompts, pointer actions, keyboard
//! navigation (`Shift+Tab`, `"Queued prompts"`, list keys, `Return`, `E`, `⌘D` / `Ctrl+D`, `Esc`), and pre-B3 Remotes.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::{
    commands::SemanticCommandId,
    entrance::ClientTransition,
    events::{ManagedEvent, SessionEvent},
    keys::ComposerMode,
};
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AdmitPromptRequest, ApprovalOutcome, ApprovalPosture, ApprovalPostureApplication,
    ApprovalSubject, ClaudePermissionMode, Decision, Origin, PeerCapability, PeerGrant,
    PeerGrantPreset, PostureCeiling, Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus,
    PromptWithdrawal, SessionApprovalPosture, SessionChange, SessionReference, SessionRevision,
    SessionSnapshot, SessionUpdate, TurnId, TurnStatus,
};

use super::queue::{
    CANCEL, EDIT, QUEUED_PROMPTS_KEY, STEER_NOW, WAITING_FOR_TURN, card_cancel_key, card_edit_key,
    card_key, card_status_key, card_steer_key,
};
use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{
    a11y_node, a11y_states, asked, element, find, hand, land, opened, pose, press, rect, running,
    server, text_of,
};
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};
const SHIFT: Mods = Mods {
    shift: true,
    ..BARE
};
const CTRL: Mods = Mods { ctrl: true, ..BARE };

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => CTRL,
    }
}

fn working_session(title: &str) -> (SessionSnapshot, TurnId) {
    let mut snapshot = fixtures::snapshot(&fixtures::session(), title);
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    (snapshot, turn_id)
}

fn queued_prompt(text: &str, order: u64) -> Prompt {
    Prompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}

fn refused_steer(text: &str, order: u64, turn_id: TurnId) -> Prompt {
    Prompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Steer,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: Some(turn_id),
    }
}

fn reference(snapshot: &SessionSnapshot) -> SessionReference {
    SessionReference::new(Origin::Local, snapshot.session.id)
}

fn open_session(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies) {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for Sessions");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, &snapshot.title)],
        },
    );
    press(&mut rt, &crate::sessions::key_of(&reference(snapshot)));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference(snapshot),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies)
}

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn hover_card(rt: &mut Runtime<Window>, id: PromptId) {
    let (x, y) = rt
        .find(&card_key(id))
        .expect("queued prompt card should be drawn");
    rt.pointer_move(x, y);
    rt.frame(0.0);
}

fn in_composer(rt: &Runtime<Window>) -> bool {
    element(rt, "composer").focused
}

fn in_queue(rt: &Runtime<Window>) -> bool {
    element(rt, QUEUED_PROMPTS_KEY).focused
}

fn transitions(replies: &mut Replies) -> Vec<ClientTransition> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(transition) => Some(transition),
            _ => None,
        })
        .collect()
}

fn admitted(replies: &mut Replies) -> Vec<AdmitPromptRequest> {
    transitions(replies)
        .into_iter()
        .filter_map(|transition| match transition {
            ClientTransition::AdmitPrompt { request, .. } => Some(request),
            _ => None,
        })
        .collect()
}

fn updates(rt: &mut Runtime<Window>, snapshot: &mut SessionSnapshot, changes: Vec<SessionChange>) {
    snapshot.revision = SessionRevision(snapshot.revision.0 + 1);
    hand(
        rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: snapshot.session.id,
            revision: snapshot.revision,
            changes,
        })),
    );
}

#[test]
fn queued_cards_stand_over_the_composer_and_reveal_steer_edit_and_cancel_under_the_pointer() {
    let (mut snapshot, _) = working_session("Queue cards");
    let first = queued_prompt("First queued prompt", 1);
    let second = queued_prompt("Second queued prompt", 2);
    snapshot.prompts.push(first.clone());
    snapshot.prompts.push(second.clone());

    let (mut rt, _) = open_session(&snapshot);

    let list = element(&rt, QUEUED_PROMPTS_KEY);
    assert_eq!(list.role, "list");
    assert_eq!(list.label.as_deref(), Some("Queued prompts"));
    let first_rect = rect(&rt, &card_key(first.id));
    let second_rect = rect(&rt, &card_key(second.id));
    let composer_rect = rect(&rt, "composer-box");
    assert!(first_rect.bottom() <= second_rect.y + 0.5);
    assert!(second_rect.bottom() <= composer_rect.y);

    // Before the pointer rests over a card, its action buttons stay hidden.
    assert!(find(&rt, &card_steer_key(first.id)).is_none());
    assert!(find(&rt, &card_edit_key(first.id)).is_none());
    assert!(find(&rt, &card_cancel_key(first.id)).is_none());

    // Hovering the first card reveals Steer now, Edit, and the cancel cross on it alone.
    hover_card(&mut rt, first.id);
    let steer = element(&rt, &card_steer_key(first.id));
    let edit = element(&rt, &card_edit_key(first.id));
    let cancel = element(&rt, &card_cancel_key(first.id));
    assert_eq!(
        (steer.role, steer.label.as_deref()),
        ("button", Some(STEER_NOW))
    );
    assert_eq!((edit.role, edit.label.as_deref()), ("button", Some(EDIT)));
    assert_eq!(
        (cancel.role, cancel.label.as_deref()),
        ("button", Some(CANCEL))
    );
    assert!(find(&rt, &card_steer_key(second.id)).is_none());

    // Moving the pointer off the card hides the buttons again.
    rt.pointer_move(composer_rect.x + 8.0, composer_rect.y + 8.0);
    rt.frame(0.0);
    assert!(find(&rt, &card_steer_key(first.id)).is_none());
}

#[test]
fn steer_now_promotes_and_a_refusal_leaves_the_card_and_says_why_on_the_composer_line() {
    let (mut snapshot, _) = working_session("Promote");
    let first = queued_prompt("Promote me", 1);
    snapshot.prompts.push(first.clone());
    let session_ref = reference(&snapshot);

    let (mut rt, mut replies) = open_session(&snapshot);
    assert!(in_composer(&rt));

    hover_card(&mut rt, first.id);
    press(&mut rt, &card_steer_key(first.id));
    let sent = transitions(&mut replies);
    assert!(
        sent.contains(&ClientTransition::PromotePrompt {
            session: session_ref.clone(),
            prompt_id: first.id,
        }),
        "Steer now asks the Server to promote: {sent:?}"
    );
    assert!(
        in_composer(&rt),
        "pressing Steer now leaves focus in the composer"
    );

    // Server refuses the promotion: card stays as it was and composer line explains why.
    let reason = "A compaction is running and takes no steer; the prompt stays queued";
    hand(
        &mut rt,
        RuntimeEvent::SessionOperationFailed {
            asked_from: Some(session_ref),
            error: reason.to_owned(),
        },
    );
    assert!(
        find(&rt, &card_key(first.id)).is_some(),
        "card stays in the queue"
    );
    assert_eq!(text_of(&rt, "composer-line"), reason);
}

#[test]
fn edit_cancels_the_queued_prompt_puts_it_in_the_composer_and_saves_prior_draft_in_history() {
    let (mut snapshot, _) = working_session("Edit");
    let queued = queued_prompt("Queued follow-up", 1);
    snapshot.prompts.push(queued.clone());
    let session_ref = reference(&snapshot);

    let (mut rt, mut replies) = open_session(&snapshot);
    send_key(&mut rt, Key::Text("In-progress draft".to_owned()), BARE);
    assert_eq!(text_of(&rt, "composer"), "In-progress draft");

    hover_card(&mut rt, queued.id);
    press(&mut rt, &card_edit_key(queued.id));
    let sent = transitions(&mut replies);
    assert!(
        sent.contains(&ClientTransition::CancelPrompt {
            session: session_ref,
            prompt_id: queued.id,
        }),
        "Edit asks the Server to cancel the queued Prompt: {sent:?}"
    );
    // Until the Server confirms cancellation, the reader's draft stays untouched.
    assert_eq!(text_of(&rt, "composer"), "In-progress draft");

    // Once the Server confirms cancellation, the Prompt moves into the composer and the prior draft goes to history.
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: queued.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(text_of(&rt, "composer"), "Queued follow-up");
    assert!(in_composer(&rt));

    // Whatever was being typed is in Prompt history and recalled with ↑ at the start of the draft.
    rt.update(|window, _| window.composer.set_caret(0));
    rt.frame(0.0);
    send_key(&mut rt, Key::Up, BARE);
    assert_eq!(text_of(&rt, "composer"), "In-progress draft");
}

#[test]
fn failed_or_raced_edit_leaves_draft_history_and_card_intact() {
    // 1. Server refuses CancelPrompt (e.g. PromptNotPending / unreachable Remote): draft, history, and card stay,
    // and double-clicking Edit sends no duplicate CancelPrompt.
    let (mut snapshot, _) = working_session("Edit refused");
    let queued = queued_prompt("Already starting", 1);
    let second = queued_prompt("Still waiting", 2);
    snapshot.prompts.push(queued.clone());
    snapshot.prompts.push(second.clone());
    let session_ref = reference(&snapshot);

    let (mut rt, mut replies) = open_session(&snapshot);
    send_key(&mut rt, Key::Text("Keep this draft".to_owned()), BARE);

    hover_card(&mut rt, queued.id);
    press(&mut rt, &card_edit_key(queued.id));
    assert!(
        transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
            session: session_ref.clone(),
            prompt_id: queued.id,
        })
    );
    // Double-clicking Edit while the cancel is still in flight sends no second CancelPrompt.
    press(&mut rt, &card_edit_key(queued.id));
    assert!(
        transitions(&mut replies).is_empty(),
        "double-clicking Edit sends no second CancelPrompt"
    );
    assert_eq!(text_of(&rt, "composer"), "Keep this draft");

    // Start a concurrent Edit on `second`, then land an unrelated SessionOperationFailed (e.g. PromotePrompt refusal).
    hover_card(&mut rt, second.id);
    press(&mut rt, &card_edit_key(second.id));
    assert!(
        transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
            session: session_ref.clone(),
            prompt_id: second.id,
        })
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionOperationFailed {
            asked_from: Some(session_ref.clone()),
            error: "Promote refused".to_owned(),
        },
    );

    // Now `queued`'s CancelPrompt fails: only `queued` is dropped; draft, history, and card stay intact.
    let reason = "Prompt is no longer pending";
    hand(
        &mut rt,
        RuntimeEvent::PromptCancelFailed {
            session: session_ref,
            prompt_id: queued.id,
            error: reason.to_owned(),
        },
    );
    assert_eq!(text_of(&rt, "composer"), "Keep this draft");
    assert_eq!(text_of(&rt, "composer-line"), reason);
    assert!(
        find(&rt, &card_key(queued.id)).is_some(),
        "card stays in the queue on refused cancel"
    );
    // Nothing was pushed into Prompt history.
    rt.update(|window, _| window.composer.set_caret(0));
    rt.frame(0.0);
    send_key(&mut rt, Key::Up, BARE);
    assert_eq!(text_of(&rt, "composer"), "Keep this draft");

    // Meanwhile `second`'s awaited edit survived both the generic failure and `queued`'s PromptCancelFailed.
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: second.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(text_of(&rt, "composer"), "Still waiting");

    // 2. Prompt is delivered before CancelPrompt takes effect: draft and history stay untouched.
    let (mut snapshot2, _) = working_session("Edit raced with delivery");
    let queued2 = queued_prompt("Delivered first", 1);
    snapshot2.prompts.push(queued2.clone());
    let session_ref2 = reference(&snapshot2);

    let (mut rt2, mut replies2) = open_session(&snapshot2);
    send_key(&mut rt2, Key::Text("Draft stays".to_owned()), BARE);

    hover_card(&mut rt2, queued2.id);
    press(&mut rt2, &card_edit_key(queued2.id));
    assert!(
        transitions(&mut replies2).contains(&ClientTransition::CancelPrompt {
            session: session_ref2,
            prompt_id: queued2.id,
        })
    );
    updates(
        &mut rt2,
        &mut snapshot2,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: queued2.id,
            status: PromptStatus::Delivered,
        }],
    );
    assert_eq!(text_of(&rt2, "composer"), "Draft stays");
    rt2.update(|window, _| window.composer.set_caret(0));
    rt2.frame(0.0);
    send_key(&mut rt2, Key::Up, BARE);
    assert_eq!(text_of(&rt2, "composer"), "Draft stays");
}

#[test]
fn returning_edit_does_not_steal_focus_from_sidebar_search() {
    let (mut snapshot, _) = working_session("Sidebar focus guard");
    let queued = queued_prompt("Queued prompt", 1);
    snapshot.prompts.push(queued.clone());
    let session_ref = reference(&snapshot);

    let (mut rt, mut replies) = open_session(&snapshot);
    hover_card(&mut rt, queued.id);
    press(&mut rt, &card_edit_key(queued.id));
    assert!(
        transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
            session: session_ref,
            prompt_id: queued.id,
        })
    );

    // Reader focuses the Sidebar search box while CancelPrompt is in flight.
    press(&mut rt, "sidebar-search");
    rt.frame(0.0);
    assert!(rt.state.sidebar.search.focused);
    assert!(!in_composer(&rt));

    // When the edit confirmation lands, the draft updates without stealing focus from Sidebar search.
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: queued.id,
            status: PromptStatus::Cancelled,
        }],
    );
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "composer"), "Queued prompt");
    assert!(
        rt.state.sidebar.search.focused && !in_composer(&rt),
        "returning edit must not steal focus from the Sidebar search box"
    );
}

#[test]
fn a_steer_just_sent_stands_at_the_transcript_foot_and_when_refused_moves_to_first_card_without_steer_now()
 {
    let (mut snapshot, turn_id) = working_session("Steer lifecycle");
    let queued = queued_prompt("Queued after", 1);
    snapshot.prompts.push(queued.clone());
    let session_ref = reference(&snapshot);

    let (mut rt, mut replies) = open_session(&snapshot);

    // Send a steer while the Turn is working: it stands at the Transcript's foot as the Message it will become.
    send_key(&mut rt, Key::Text("Change direction".to_owned()), BARE);
    send_key(&mut rt, Key::Enter, BARE);
    let sent = admitted(&mut replies).remove(0);
    assert_eq!(sent.delivery, PromptDelivery::Steer);
    let steer_id = sent.prompt.id;

    let foot_row = rt
        .state
        .model
        .transcript_rows()
        .and_then(|rows| rows.rows().last().map(|row| row.key.to_string()))
        .expect("Transcript has a foot row");
    assert_eq!(
        crate::testing::said_by(&rt, &crate::transcript::text_key(&foot_row)).as_deref(),
        Some("Change direction"),
        "a steer just sent stands at the Transcript's foot"
    );
    assert!(
        find(&rt, &card_key(steer_id)).is_none(),
        "not in the queue yet"
    );

    // Server admits the steer; still at the Transcript's foot until refused.
    hand(
        &mut rt,
        RuntimeEvent::PromptAdmitted {
            session: session_ref.clone(),
            prompt_id: steer_id,
        },
    );
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptAdded {
            prompt: Prompt {
                id: steer_id,
                text: "Change direction".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                delivery: PromptDelivery::Steer,
                admission_order: PromptOrder(2),
                status: PromptStatus::Pending,
                withdrawal: None,
                author: None,
                taken: None,
                refused_in: None,
            },
        }],
    );
    assert!(find(&rt, &card_key(steer_id)).is_none());

    // Provider refuses the steer: it leaves the Transcript's foot for a card FIRST among the cards.
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptRefused {
            prompt_id: steer_id,
            turn_id,
        }],
    );
    assert!(
        rt.state
            .model
            .pending_prompts(snapshot.session.id)
            .is_empty(),
        "refused steer leaves the Transcript's foot"
    );
    let refused_rect = rect(&rt, &card_key(steer_id));
    let queued_rect = rect(&rt, &card_key(queued.id));
    assert!(
        refused_rect.bottom() <= queued_rect.y + 0.5,
        "refused steer stands first among the cards: refused={refused_rect:?}, queued={queued_rect:?}"
    );
    assert_eq!(text_of(&rt, &card_status_key(steer_id)), WAITING_FOR_TURN);

    // Under the pointer: offers Edit and a cross, and NO Steer now.
    hover_card(&mut rt, steer_id);
    assert!(
        find(&rt, &card_steer_key(steer_id)).is_none(),
        "no Steer now on a refused steer"
    );
    assert!(find(&rt, &card_edit_key(steer_id)).is_some());
    assert!(find(&rt, &card_cancel_key(steer_id)).is_some());

    // Pressing the cross cancels the refused steer.
    press(&mut rt, &card_cancel_key(steer_id));
    assert!(
        transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
            session: session_ref,
            prompt_id: steer_id,
        })
    );
}

#[test]
fn returned_steers_restore_into_composer_or_history_and_say_why_once_on_the_composer_line() {
    for (status, expected_reason) in [
        (TurnStatus::Failed, "the turn failed first"),
        (TurnStatus::Interrupted, "the turn was stopped first"),
    ] {
        // Empty composer -> steer returns into composer, composer line explains why without mentioning history.
        let (mut snapshot, turn_id) = working_session("Returned steer");
        let session_ref = reference(&snapshot);
        let (mut rt, mut replies) = open_session(&snapshot);

        send_key(&mut rt, Key::Text("Steer back".to_owned()), BARE);
        send_key(&mut rt, Key::Enter, BARE);
        let steer_id = admitted(&mut replies).remove(0).prompt.id;
        hand(
            &mut rt,
            RuntimeEvent::PromptAdmitted {
                session: session_ref.clone(),
                prompt_id: steer_id,
            },
        );
        updates(
            &mut rt,
            &mut snapshot,
            vec![SessionChange::PromptAdded {
                prompt: Prompt {
                    id: steer_id,
                    text: "Steer back".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    delivery: PromptDelivery::Steer,
                    admission_order: PromptOrder(1),
                    status: PromptStatus::Pending,
                    withdrawal: None,
                    author: None,
                    taken: None,
                    refused_in: None,
                },
            }],
        );
        updates(
            &mut rt,
            &mut snapshot,
            vec![
                SessionChange::PromptWithdrawn {
                    prompt_id: steer_id,
                    withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
                },
                SessionChange::TurnStatusChanged {
                    turn_id,
                    status,
                    settled_at: None,
                },
            ],
        );

        assert_eq!(text_of(&rt, "composer"), "Steer back");
        let line = text_of(&rt, "composer-line");
        assert!(
            line.contains("was not sent") && line.contains(expected_reason),
            "{status:?}: {line}"
        );
        assert!(!line.contains("history"), "{status:?}: {line}");

        // Non-empty composer -> steer goes to Prompt history and composer line says it is in history.
        let (mut snapshot2, turn_id2) = working_session("Returned to history");
        let session_ref2 = reference(&snapshot2);
        let (mut rt2, mut replies2) = open_session(&snapshot2);
        send_key(&mut rt2, Key::Text("Steer to history".to_owned()), BARE);
        send_key(&mut rt2, Key::Enter, BARE);
        let steer_id2 = admitted(&mut replies2).remove(0).prompt.id;
        hand(
            &mut rt2,
            RuntimeEvent::PromptAdmitted {
                session: session_ref2,
                prompt_id: steer_id2,
            },
        );
        updates(
            &mut rt2,
            &mut snapshot2,
            vec![SessionChange::PromptAdded {
                prompt: Prompt {
                    id: steer_id2,
                    text: "Steer to history".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    delivery: PromptDelivery::Steer,
                    admission_order: PromptOrder(1),
                    status: PromptStatus::Pending,
                    withdrawal: None,
                    author: None,
                    taken: None,
                    refused_in: None,
                },
            }],
        );
        send_key(&mut rt2, Key::Text("Already typing".to_owned()), BARE);
        updates(
            &mut rt2,
            &mut snapshot2,
            vec![
                SessionChange::PromptWithdrawn {
                    prompt_id: steer_id2,
                    withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id: turn_id2 },
                },
                SessionChange::TurnStatusChanged {
                    turn_id: turn_id2,
                    status,
                    settled_at: None,
                },
            ],
        );

        assert_eq!(text_of(&rt2, "composer"), "Already typing");
        let line2 = text_of(&rt2, "composer-line");
        assert!(
            line2.contains("was not sent")
                && line2.contains(expected_reason)
                && line2.contains("prompt history"),
            "{status:?}: {line2}"
        );
        rt2.update(|window, _| window.composer.set_caret(0));
        rt2.frame(0.0);
        send_key(&mut rt2, Key::Up, BARE);
        assert_eq!(text_of(&rt2, "composer"), "Steer to history");
    }
}

#[test]
fn shift_tab_and_queued_prompts_command_drive_the_queue_list_on_every_platform() {
    for platform in Platform::ALL {
        let name = platform.name();
        let (mut snapshot, turn_id) = working_session("Keyboard queue");
        let refused = refused_steer("Refused first", 2, turn_id);
        let first_queued = queued_prompt("Queued second", 1);
        let second_queued = queued_prompt("Queued third", 3);
        snapshot.prompts.push(first_queued.clone());
        snapshot.prompts.push(refused.clone());
        snapshot.prompts.push(second_queued.clone());
        let session_ref = reference(&snapshot);

        let (mut rt, mut replies) = open_session(&snapshot);
        rt.update(move |window, _| window.platform = platform);
        // Works even with Full Keyboard Access off on macOS, since the list owns its keys.
        rt.set_full_keyboard_access(platform != Platform::Mac);
        rt.frame(0.0);
        assert!(in_composer(&rt), "{name}: starts in composer");

        // Shift+Tab from the draft lands directly on the queued Prompts list (one Tab stop).
        send_key(&mut rt, Key::Tab, SHIFT);
        assert!(in_queue(&rt), "{name}: Shift+Tab lands on queued-prompts");
        assert!(!in_composer(&rt), "{name}: leaves composer");
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: refused.id
            },
            "{name}: selects first card (the refused steer)"
        );

        // Return on a refused steer promotes nothing and stays in the list.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            asked(&mut replies).is_empty(),
            "{name}: refused steer cannot be promoted"
        );
        assert!(in_queue(&rt), "{name}: stays in queue on inert Return");

        // ↑ / ↓ move through the list.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: first_queued.id
            },
            "{name}: Down moves to second card"
        );
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: second_queued.id
            },
            "{name}: Down moves to third card"
        );
        send_key(&mut rt, Key::Up, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: first_queued.id
            },
            "{name}: Up moves back to second card"
        );

        // On macOS alone, ⌃N / ⌃P move too.
        if platform == Platform::Mac {
            send_key(&mut rt, Key::Text("n".to_owned()), CTRL);
            assert_eq!(
                rt.state.model.composer_mode(),
                ComposerMode::QueuedPrompts {
                    selected: second_queued.id
                },
                "Mac: Ctrl+N moves down"
            );
            send_key(&mut rt, Key::Text("p".to_owned()), CTRL);
            assert_eq!(
                rt.state.model.composer_mode(),
                ComposerMode::QueuedPrompts {
                    selected: first_queued.id
                },
                "Mac: Ctrl+P moves up"
            );
        }

        // Esc returns focus to the draft.
        send_key(&mut rt, Key::Escape, BARE);
        assert!(in_composer(&rt), "{name}: Esc returns to the draft");
        assert_eq!(rt.state.model.composer_mode(), ComposerMode::Draft);

        // "Queued prompts" command lands on the queue list too.
        rt.update(|window, tx| {
            assert!(window.run_command(SemanticCommandId::QueuedPromptsOpen, tx));
        });
        rt.frame(0.0);
        assert!(
            in_queue(&rt),
            "{name}: QueuedPromptsOpen focuses queued-prompts"
        );
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: refused.id
            }
        );

        // Move to normal queued card and press Return -> Steer now (PromotePrompt) + return to draft.
        send_key(&mut rt, Key::Down, BARE);
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            transitions(&mut replies).contains(&ClientTransition::PromotePrompt {
                session: session_ref.clone(),
                prompt_id: first_queued.id,
            }),
            "{name}: Return steers now"
        );
        assert!(
            in_composer(&rt),
            "{name}: focus returns to draft after Return"
        );

        // Enter queue again, move to second_queued, press E -> Edit (CancelPrompt, restored once confirmed).
        send_key(&mut rt, Key::Text("Existing draft".to_owned()), BARE);
        send_key(&mut rt, Key::Tab, SHIFT);
        send_key(&mut rt, Key::Down, BARE);
        send_key(&mut rt, Key::Down, BARE);
        send_key(&mut rt, Key::Text("e".to_owned()), BARE);
        assert!(
            transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
                session: session_ref.clone(),
                prompt_id: second_queued.id,
            }),
            "{name}: E cancels for edit"
        );
        assert_eq!(
            text_of(&rt, "composer"),
            "Existing draft",
            "{name}: draft stays untouched until cancellation lands"
        );
        updates(
            &mut rt,
            &mut snapshot,
            vec![SessionChange::PromptStatusChanged {
                prompt_id: second_queued.id,
                status: PromptStatus::Cancelled,
            }],
        );
        assert_eq!(text_of(&rt, "composer"), "Queued third");
        assert!(in_composer(&rt), "{name}: focus returns to draft after E");

        // Enter queue again and press ⌘D (Mac) / Ctrl+D (Windows & Linux) -> cancels selected.
        send_key(&mut rt, Key::Tab, SHIFT);
        send_key(&mut rt, Key::Command('d'), primary_mods(platform));
        assert!(
            transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
                session: session_ref,
                prompt_id: refused.id,
            }),
            "{name}: mod+d cancels selected prompt"
        );
        assert!(
            in_composer(&rt),
            "{name}: focus returns to draft after cancel"
        );
    }
}

#[test]
fn queued_prompts_command_when_empty_explains_on_composer_line_and_keeps_focus() {
    let (snapshot, _) = working_session("Empty queue");
    let (mut rt, _) = open_session(&snapshot);
    assert!(in_composer(&rt));

    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::QueuedPromptsOpen, tx));
    });
    rt.frame(0.0);

    assert_eq!(text_of(&rt, "composer-line"), "No prompts are queued");
    assert!(in_composer(&rt));
    assert_eq!(rt.state.model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn pre_b3_remote_shows_queued_card_on_idle_session_and_its_cross_cancels_it() {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    asked(&mut replies);

    let remote = Origin::Remote("legacy-remote".to_owned());
    let mut snapshot = fixtures::snapshot(&fixtures::session(), "Idle legacy remote");
    let stranded = queued_prompt("Left queued on older server", 1);
    snapshot.prompts.push(stranded.clone());
    let remote_ref = SessionReference::new(remote.clone(), snapshot.session.id);

    rt.update(|window, _| {
        fixtures::landing_moved(window, remote);
        fixtures::open(window, snapshot);
    });
    settle(&mut rt);
    asked(&mut replies);

    assert!(
        find(&rt, &card_key(stranded.id)).is_some(),
        "queued card on idle pre-B3 Remote is shown as reported"
    );
    hover_card(&mut rt, stranded.id);
    press(&mut rt, &card_cancel_key(stranded.id));
    assert!(
        transitions(&mut replies).contains(&ClientTransition::CancelPrompt {
            session: remote_ref,
            prompt_id: stranded.id,
        }),
        "its cross cancels the queued Prompt on that Remote"
    );
}

#[test]
fn approval_resolving_while_queue_is_focused_keeps_focus_on_queued_prompts() {
    let (mut snapshot, turn_id) = working_session("Approval and queue");
    let queued = queued_prompt("Queued over approval", 1);
    snapshot.prompts.push(queued.clone());
    let (_, activity_id) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        Some("Run tests"),
    );

    let (mut rt, _) = open_session(&snapshot);
    assert!(
        element(&rt, crate::approval::APPROVAL_PANEL_KEY).focused,
        "Approval panel holds focus on arrival"
    );
    assert!(
        rect(&rt, &card_key(queued.id)).bottom()
            <= rect(&rt, crate::approval::APPROVAL_PANEL_KEY).y,
        "queued card stands above the standing Approval panel"
    );

    // Reader opens the queued Prompts list while the Approval stands.
    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::QueuedPromptsOpen, tx));
    });
    rt.frame(0.0);
    assert!(in_queue(&rt), "focus moved to queued-prompts");

    // Another client resolves the Approval: focus stays on queued-prompts rather than jumping to the composer.
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::ApprovalSettled {
            activity_id,
            outcome: ApprovalOutcome::Decided,
            decision: Some(Decision::Accept),
        }],
    );
    rt.frame(0.0);
    assert!(
        in_queue(&rt),
        "resolving an Approval while navigating queued-prompts keeps focus on queued-prompts"
    );
    assert_eq!(
        rt.state.model.composer_mode(),
        ComposerMode::QueuedPrompts {
            selected: queued.id
        }
    );
}

#[test]
fn scenes_pose_queued_prompts_and_refused_steer_cards() {
    let mut rt = opened().rt;
    pose(&mut rt, "queued-prompts");
    let session_id = rt.state.model.open().reference().expect("open").session_id;
    let queued = rt.state.model.queued_prompts(session_id);
    assert_eq!(queued.len(), 2);
    let first_id = queued[0].id;
    assert!(find(&rt, &card_steer_key(first_id)).is_some());
    assert!(find(&rt, &card_edit_key(first_id)).is_some());
    assert!(find(&rt, &card_cancel_key(first_id)).is_some());

    pose(&mut rt, "queued-prompts-refused-steer");
    let session_id = rt.state.model.open().reference().expect("open").session_id;
    let queued = rt.state.model.queued_prompts(session_id);
    assert_eq!(queued.len(), 2);
    assert!(queued[0].refused, "refused steer stands first");
    assert!(!queued[1].refused);
    let refused_id = queued[0].id;
    assert_eq!(text_of(&rt, &card_status_key(refused_id)), WAITING_FOR_TURN);
    assert!(find(&rt, &card_steer_key(refused_id)).is_none());
    assert!(find(&rt, &card_edit_key(refused_id)).is_some());
    assert!(find(&rt, &card_cancel_key(refused_id)).is_some());
}

/// On a Remote whose Sessions may only be read a queued Prompt is shown with its acts disabled, and the keys it answers
/// to ask nothing either and say why; past this side's limit it is taken back all the same, and not steered with.
#[test]
fn a_queued_prompt_is_let_alone_where_its_session_may_only_be_read() {
    let platform = Platform::Mac;
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    let studio = Origin::Remote("studio".to_owned());
    let (mut snapshot, _) = working_session("Read only");
    let queued = queued_prompt("Wait your turn", 1);
    snapshot.prompts.push(queued.clone());
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        },
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    let remote_ref = SessionReference::new(studio.clone(), snapshot.session.id);
    let grants = |rt: &mut Runtime<Window>, grant: PeerGrant| {
        land(
            rt,
            server(ManagedEvent::Remotes(vec![fixtures::granting(
                "studio", grant,
            )])),
        );
        settle(rt);
    };
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    rt.update(move |window, tx| {
        window.platform = platform;
        fixtures::landing_moved(window, studio);
        fixtures::open(window, snapshot);
        assert!(window.run_command(SemanticCommandId::QueuedPromptsOpen, tx));
    });
    settle(&mut rt);
    assert!(in_queue(&rt));
    asked(&mut replies);

    let disabled = |rt: &mut Runtime<Window>, key: &str| {
        let tree = rt.accessibility_json();
        a11y_states(a11y_node(&tree, key).expect("the act is drawn")).contains(&"disabled")
    };
    let acts = [
        (Key::Enter, BARE),
        (Key::Text("e".to_owned()), BARE),
        (Key::Text("d".to_owned()), primary_mods(platform)),
    ];
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    // The line standing in the composer's place takes the keys, and the list is the Tab stop before it still.
    send_key(&mut rt, Key::Tab, SHIFT);
    settle(&mut rt);
    assert!(in_queue(&rt));
    for key in [
        card_steer_key(queued.id),
        card_edit_key(queued.id),
        card_cancel_key(queued.id),
    ] {
        assert!(disabled(&mut rt, &key), "{key}");
    }
    for (key, mods) in acts {
        send_key(&mut rt, key.clone(), mods);
        assert_eq!(transitions(&mut replies), Vec::new(), "{key:?}");
        assert_eq!(
            rt.state.model.composer_line(),
            Some("Read-only access on studio — ask its owner to allow operating sessions"),
            "{key:?}"
        );
        assert!(in_queue(&rt), "{key:?} leaves the keys where they were");
    }

    grants(
        &mut rt,
        PeerGrant::new(PeerCapability::ALL, PostureCeiling::Ask),
    );
    // The keys went back to the composer as it came to stand again.
    hover_card(&mut rt, queued.id);
    assert!(disabled(&mut rt, &card_steer_key(queued.id)));
    assert!(!disabled(&mut rt, &card_cancel_key(queued.id)));
    press(&mut rt, &card_cancel_key(queued.id));
    assert_eq!(
        transitions(&mut replies),
        vec![ClientTransition::CancelPrompt {
            session: remote_ref,
            prompt_id: queued.id,
        }]
    );
}

#[test]
fn editing_a_queued_prompt_restores_only_the_explicit_reference_and_recall_keeps_the_plain_draft() {
    let (mut snapshot, _) = working_session("References");
    let mut queued = queued_prompt("Compare #42 and #42", 1);
    let target = shaman_protocol::ComposerReference::of_page(
        "https://github.com/other/tools/pull/42#discussion_r7",
    )
    .unwrap();
    queued.references.push(shaman_protocol::ReferenceBinding {
        span: (8..11).into(),
        target,
    });
    snapshot.prompts.push(queued.clone());
    let (mut rt, _) = open_session(&snapshot);
    send_key(&mut rt, Key::Text(queued.text.clone()), BARE);
    hover_card(&mut rt, queued.id);
    press(&mut rt, &card_edit_key(queued.id));
    updates(
        &mut rt,
        &mut snapshot,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: queued.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(
        rt.state
            .composer
            .pills()
            .map(|(r, _)| r)
            .collect::<Vec<_>>(),
        vec![8..11]
    );
    rt.update(|window, _| window.composer.set_caret(0));
    rt.frame(0.0);
    send_key(&mut rt, Key::Up, BARE);
    assert_eq!(rt.state.composer.text, "Compare #42 and #42");
    assert_eq!(rt.state.composer.pills().count(), 0);
}
