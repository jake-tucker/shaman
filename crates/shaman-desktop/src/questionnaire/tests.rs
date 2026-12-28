//! Headless tests for the Questionnaire panel, stepping (`Return` / `Shift+Return`), single/multi choice,
//! written answers, secret Questions, chords (`⌘O`/`Ctrl+O` before Switch workspace, `⌘D`/`Ctrl+D`, `PageUp`/`PageDown`,
//! `Esc`), `Tab` order, Unreachable Remote holding, Transcript row rendering, and `"Question"` accessibility group
//! (issue #874).

use std::time::Duration;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::keys::KeySurface;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent};
use shaman_protocol::{
    Activity, ActivityId, Answer, ApprovalSubject, Author, GroupPosture, Origin, Question,
    QuestionAnswer, QuestionChoice, Questionnaire, QuestionnaireId, QuestionnaireOutcome,
    QuestionnaireSubmission, Remote, RemoteStatus, SessionId, SessionReference, SessionRevision,
    SessionSnapshot, SessionTimestamp, TurnId,
};

use super::*;
use crate::approval::{APPROVAL_PANEL_KEY, APPROVAL_WAY_BACK_KEY};
use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, pose, press, running, said_by, settings_as,
    text_of,
};
use crate::transcript::{line_key, opened_key, text_key};
use crate::window::Window;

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

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn send_text(rt: &mut Runtime<Window>, s: &str) {
    for ch in s.chars() {
        send_key(rt, Key::Text(ch.to_string()), BARE);
    }
}

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn a11y_node(rt: &Runtime<Window>, key: &str) -> rune::rune_json::Value {
    fn walk<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if node.get("key").and_then(|v| v.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(|v| v.as_array())
            .and_then(|children| children.iter().find_map(|child| walk(child, key)))
    }
    let tree = rt.accessibility_json();
    walk(&tree, key)
        .unwrap_or_else(|| panic!("no accessibility node keyed {key:?} in:\n{tree:#}"))
        .clone()
}

fn a11y_is_checked(rt: &Runtime<Window>, key: &str) -> bool {
    a11y_node(rt, key)
        .get("states")
        .and_then(|v| v.as_array())
        .is_some_and(|states| states.iter().any(|s| s.as_str() == Some("checked")))
}

fn all_rendered_text(rt: &Runtime<Window>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn settle_frames(rt: &mut Runtime<Window>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn submitted_questionnaires(
    replies: &mut Replies<crate::run::Desktop>,
) -> Vec<(QuestionnaireId, QuestionnaireSubmission)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::SubmitQuestionnaire { id, submission, .. }) => {
                Some((id, submission))
            }
            _ => None,
        })
        .collect()
}

fn choice(id: &str, label: &str, description: Option<&str>, recommended: bool) -> QuestionChoice {
    QuestionChoice {
        id: id.to_owned(),
        label: label.to_owned(),
        description: description.map(str::to_owned),
        recommended,
    }
}

fn single_choice_q(id: &str, text: &str, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: Some("Environment".to_owned()),
        text: text.to_owned(),
        choices: vec![
            choice("local", "Local", Some("On this machine"), true),
            choice("staging", "Staging", Some("Shared preview"), false),
            choice("prod", "Production", None, false),
        ],
        multiple: false,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required,
    }
}

fn multi_choice_q(id: &str, text: &str, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: Some("Checks".to_owned()),
        text: text.to_owned(),
        choices: vec![
            choice("fmt", "Format", None, false),
            choice("clippy", "Clippy", None, true),
            choice("test", "Tests", None, false),
        ],
        multiple: true,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required,
    }
}

fn freeform_q(id: &str, text: &str, secret: bool, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: None,
        text: text.to_owned(),
        choices: Vec::new(),
        multiple: false,
        freeform: true,
        combine_freeform: false,
        secret,
        required,
    }
}

fn open_session_with_platform(
    snapshot: &SessionSnapshot,
    platform: Platform,
) -> (
    Runtime<Window>,
    Replies<crate::run::Desktop>,
    SessionReference,
) {
    let Opened { mut rt, .. } = crate::testing::Opening::new().open();
    let mut replies = running(&mut rt);
    rt.update(move |w, _| {
        w.platform = platform;
    });
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    let _ = asked(&mut replies);

    let reference = SessionReference::new(Origin::Local, snapshot.session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    let _ = asked(&mut replies);

    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    rt.frame(0.0);
    (rt, replies, reference)
}

fn open_session(
    snapshot: &SessionSnapshot,
) -> (
    Runtime<Window>,
    Replies<crate::run::Desktop>,
    SessionReference,
) {
    open_session_with_platform(snapshot, Platform::Mac)
}

fn snapshot_with_questionnaire(
    questions: Vec<Question>,
) -> (SessionSnapshot, TurnId, QuestionnaireId, ActivityId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Questionnaire session");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    let (qid, act_id) = fixtures::pending_questionnaire(&mut snapshot, turn_id, questions);
    (snapshot, turn_id, qid, act_id)
}

#[test]
fn single_multi_freeform_steps_back_and_submit_with_arming_guard() {
    let (mut snapshot, _turn, qid, _act_id) = snapshot_with_questionnaire(vec![
        single_choice_q("env", "Which environment?", true),
        multi_choice_q("checks", "Which checks should run?", true),
        freeform_q("note", "Release note", false, false),
    ]);
    let (mut rt, mut replies, session) = open_session(&snapshot);

    // Self-presented Questionnaire replaces composer with arming guard active.
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert!(find(&rt, "composer").is_none());
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 1 of 3");
    assert!(rt.state.intervention_is_arming());

    // During the arming guard, Return and Space are swallowed.
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 1 of 3");
    assert!(submitted_questionnaires(&mut replies).is_empty());

    // Advance past the 250 ms arming delay.
    rt.frame(0.3);
    assert!(!rt.state.intervention_is_arming());

    // Required Q1 cannot advance without a choice -> shows validation error.
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 1 of 3");
    assert_eq!(
        text_of(&rt, QUESTIONNAIRE_ERROR_KEY),
        "Question 1 requires a supported answer"
    );

    // ↓ (and ⌃N / ⌃P on Mac) move among choices, Space selects "Staging".
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Command('p'), Mods { ctrl: true, ..BARE });
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(find(&rt, QUESTIONNAIRE_ERROR_KEY).is_none());

    // Return advances to Q2 (multi-select).
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 3");

    // Multi-select lets several be chosen ("Format" and "Clippy").
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    let fmt_a11y = a11y_node(&rt, &choice_key(0));
    assert_eq!(
        fmt_a11y.get("role").and_then(|v| v.as_str()),
        Some("check-box")
    );
    assert!(a11y_is_checked(&rt, &choice_key(0)));
    assert!(a11y_is_checked(&rt, &choice_key(1)));

    // Return advances to Q3 (freeform-only, which auto-focuses the freeform input).
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 3 of 3");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(QUESTIONNAIRE_FREEFORM_KEY)
    );

    // Type a written answer containing a space (Space types into the field!).
    send_text(&mut rt, "ship it");
    assert_eq!(rt.state.questionnaire_input.text, "ship it");

    // Shift+Return goes back to Q2 keeping both Q2's choices and Q3's draft.
    send_key(&mut rt, Key::Enter, SHIFT);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 3");
    assert!(a11y_is_checked(&rt, &choice_key(0)));
    assert!(a11y_is_checked(&rt, &choice_key(1)));

    // Return returns to Q3 with written draft preserved, then Return on last Question sends answers.
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 3 of 3");
    assert_eq!(rt.state.questionnaire_input.text, "ship it");

    send_key(&mut rt, Key::Enter, BARE);
    let submitted = submitted_questionnaires(&mut replies);
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].0, qid);
    assert_eq!(
        submitted[0].1,
        QuestionnaireSubmission::Answer {
            answer: Answer {
                questions: vec![
                    QuestionAnswer::Selected {
                        choices: vec!["staging".to_owned()],
                    },
                    QuestionAnswer::Selected {
                        choices: vec!["fmt".to_owned(), "clippy".to_owned()],
                    },
                    QuestionAnswer::Freeform {
                        text: "ship it".to_owned(),
                    },
                ],
            },
        }
    );

    // Reconcile Answered snapshot -> panel closes and composer returns.
    snapshot.revision = SessionRevision(snapshot.revision.0 + 1);
    if let Some(Activity::Questionnaire {
        outcome, answer, ..
    }) = snapshot.activities.iter_mut().find(
        |a| matches!(a, Activity::Questionnaire { questionnaire, .. } if questionnaire.id == qid),
    ) {
        *outcome = QuestionnaireOutcome::Answered;
        *answer = Some(Answer {
            questions: vec![
                QuestionAnswer::Selected {
                    choices: vec!["staging".to_owned()],
                },
                QuestionAnswer::Selected {
                    choices: vec!["fmt".to_owned(), "clippy".to_owned()],
                },
                QuestionAnswer::Freeform {
                    text: "ship it".to_owned(),
                },
            ],
        });
    }
    hand(
        &mut rt,
        RuntimeEvent::QuestionnaireSubmissionReconciled {
            session,
            id: qid,
            snapshot: Some(Box::new(snapshot)),
            error: None,
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
}

#[test]
fn written_answer_and_secret_question_match_tui_and_never_echo_secrets() {
    let (snapshot, _turn, qid, _act_id) = snapshot_with_questionnaire(vec![
        Question {
            id: "exclusive".to_owned(),
            title: Some("Target".to_owned()),
            text: "Pick a branch or write another".to_owned(),
            choices: vec![
                choice("main", "main", None, false),
                choice("dev", "dev", None, false),
            ],
            multiple: false,
            freeform: true,
            combine_freeform: false,
            secret: false,
            required: true,
        },
        Question {
            id: "secret_choice".to_owned(),
            title: Some("Secret choice".to_owned()),
            text: "Choose your secret key slot".to_owned(),
            choices: vec![
                choice("slot_a", "Slot A", None, false),
                choice("slot_b", "Slot B", None, false),
            ],
            multiple: false,
            freeform: false,
            combine_freeform: false,
            secret: true,
            required: true,
        },
        freeform_q("api_key", "Enter API token", true, true),
    ]);
    let (mut rt, mut replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Q1 (exclusive choices + freeform): selecting a choice then typing clears the choice.
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(a11y_is_checked(&rt, &choice_key(0)));
    press(&mut rt, QUESTIONNAIRE_FREEFORM_KEY);
    send_text(&mut rt, "release/1.0");
    assert!(!a11y_is_checked(&rt, &choice_key(0)));
    send_key(&mut rt, Key::Enter, BARE);

    // Q2 (secret choice): selecting a choice does NOT mark it checked in UI/a11y and shows masked selection.
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 3");
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(
        !a11y_is_checked(&rt, &choice_key(1)),
        "secret choice must not reveal selection in a11y"
    );
    assert_eq!(
        text_of(&rt, QUESTIONNAIRE_SECRET_SELECTION_KEY),
        "Selection: ••••••••"
    );
    send_key(&mut rt, Key::Enter, BARE);

    // Q3 (secret freeform): input is secure, plaintext never appears in rendered text or a11y JSON.
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 3 of 3");
    assert!(rt.state.questionnaire_input.is_secure());
    send_text(&mut rt, "sk-live-secret-999");
    let rendered = all_rendered_text(&rt);
    let a11y_json = rt.accessibility_json().to_string();
    assert!(
        !rendered.contains("sk-live-secret-999"),
        "secret text must never appear in rendered elements"
    );
    assert!(
        !a11y_json.contains("sk-live-secret-999"),
        "secret text must never appear in accessibility tree"
    );

    // Return submits the real secret values to the Server.
    send_key(&mut rt, Key::Enter, BARE);
    let submitted = submitted_questionnaires(&mut replies);
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].0, qid);
    assert_eq!(
        submitted[0].1,
        QuestionnaireSubmission::Answer {
            answer: Answer {
                questions: vec![
                    QuestionAnswer::Freeform {
                        text: "release/1.0".to_owned(),
                    },
                    QuestionAnswer::Selected {
                        choices: vec!["slot_b".to_owned()],
                    },
                    QuestionAnswer::Freeform {
                        text: "sk-live-secret-999".to_owned(),
                    },
                ],
            },
        }
    );
}

#[test]
fn primary_o_omits_question_before_switch_workspace_on_all_platforms() {
    for platform in Platform::ALL {
        let (snapshot, _turn, qid, _act_id) = snapshot_with_questionnaire(vec![
            single_choice_q("opt", "Optional environment?", false),
            single_choice_q("req", "Required environment?", true),
        ]);
        let (mut rt, mut replies, _session) = open_session_with_platform(&snapshot, platform);
        rt.frame(0.3);

        // Select a choice on optional Q1, then press ⌘O / Ctrl+O -> omits Q1 and does NOT open Workspace Picker!
        send_key(&mut rt, Key::Text(" ".into()), BARE);
        assert!(a11y_is_checked(&rt, &choice_key(0)));
        send_key(&mut rt, Key::Command('o'), primary_mods(platform));
        assert!(
            !rt.state.model.workspace_picker().is_open(),
            "⌘O / Ctrl+O must omit Question before Switch workspace on {platform:?}"
        );
        assert!(
            !a11y_is_checked(&rt, &choice_key(0)),
            "optional Question selection cleared by ⌘O / Ctrl+O on {platform:?}"
        );

        // Advance to required Q2 -> ⌘O / Ctrl+O still does NOT open Workspace Picker.
        send_key(&mut rt, Key::Enter, BARE);
        assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 2");
        send_key(&mut rt, Key::Text(" ".into()), BARE);
        send_key(&mut rt, Key::Command('o'), primary_mods(platform));
        assert!(
            !rt.state.model.workspace_picker().is_open(),
            "⌘O / Ctrl+O on required Question must still take chord before Switch workspace on {platform:?}"
        );
        assert!(
            a11y_is_checked(&rt, &choice_key(0)),
            "required Question cannot be omitted"
        );

        // Submit -> Q1 was Omitted, Q2 was Selected("local").
        send_key(&mut rt, Key::Enter, BARE);
        let submitted = submitted_questionnaires(&mut replies);
        assert_eq!(submitted.len(), 1);
        assert_eq!(submitted[0].0, qid);
        assert_eq!(
            submitted[0].1,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![
                        QuestionAnswer::Omitted,
                        QuestionAnswer::Selected {
                            choices: vec!["local".to_owned()],
                        },
                    ],
                },
            }
        );
    }
}

#[test]
fn primary_d_declines_questionnaire_on_all_platforms() {
    for platform in Platform::ALL {
        let (snapshot, _turn, qid, _act_id) =
            snapshot_with_questionnaire(vec![single_choice_q("env", "Which environment?", true)]);
        let (mut rt, mut replies, _session) = open_session_with_platform(&snapshot, platform);
        rt.frame(0.3);

        send_key(&mut rt, Key::Command('d'), primary_mods(platform));
        let submitted = submitted_questionnaires(&mut replies);
        assert_eq!(submitted.len(), 1, "declined on {platform:?}");
        assert_eq!(submitted[0], (qid, QuestionnaireSubmission::Decline));
    }
}

#[test]
fn page_up_and_page_down_scroll_questionnaire_body() {
    let many_choices: Vec<QuestionChoice> = (0..18)
        .map(|i| {
            choice(
                &format!("c{i}"),
                &format!("Choice number {i}"),
                Some("A detailed description line explaining this choice clearly"),
                i == 0,
            )
        })
        .collect();
    let (snapshot, _turn, _qid, _act_id) = snapshot_with_questionnaire(vec![Question {
        id: "long".to_owned(),
        title: Some("Long question".to_owned()),
        text: "Pick one of the many choices below:".to_owned(),
        choices: many_choices,
        multiple: false,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required: true,
    }]);
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    let initial_y = element(&rt, &choice_key(0)).rect[1];
    send_key(&mut rt, Key::PageDown, BARE);
    settle_frames(&mut rt);
    let after_down_y = element(&rt, &choice_key(0)).rect[1];
    assert!(
        after_down_y < initial_y,
        "PageDown must scroll Questionnaire body downward (initial_y={initial_y}, after_down_y={after_down_y})"
    );
    send_key(&mut rt, Key::PageUp, BARE);
    settle_frames(&mut rt);
    let after_up_y = element(&rt, &choice_key(0)).rect[1];
    assert!(
        after_up_y > after_down_y,
        "PageUp must scroll Questionnaire body back up (after_down_y={after_down_y}, after_up_y={after_up_y})"
    );
}

#[test]
fn esc_dismisses_keeping_draft_and_way_back_or_primary_i_reopens() {
    let (snapshot, _turn, qid, _act_id) =
        snapshot_with_questionnaire(vec![freeform_q("note", "Any notes?", false, false)]);
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    send_text(&mut rt, "draft answer");
    assert_eq!(rt.state.questionnaire_input.text, "draft answer");

    // Esc dismisses -> composer returns, way-back pill appears, focus returns to composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
    assert!(find(&rt, QUESTIONNAIRE_WAY_BACK_KEY).is_some());
    assert!(
        said_by(&rt, QUESTIONNAIRE_WAY_BACK_KEY)
            .as_deref()
            .is_some_and(|s| s.contains("Questionnaire pending"))
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

    // Pressing way-back reopens with staged draft intact and no arming guard.
    press(&mut rt, QUESTIONNAIRE_WAY_BACK_KEY);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert!(!rt.state.intervention_is_arming());
    assert_eq!(rt.state.model.questionnaire_panel().id(), Some(qid));
    assert_eq!(rt.state.questionnaire_input.text, "draft answer");

    // Dismiss again -> ⌘O now opens Workspace Picker, and ⌘I reopens Questionnaire.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    send_key(&mut rt, Key::Command('i'), primary_mods(Platform::Mac));
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert_eq!(rt.state.questionnaire_input.text, "draft answer");
}

#[test]
fn tab_stays_runes_and_traverses_controls_in_order() {
    let (snapshot, _turn, _qid, _act_id) = snapshot_with_questionnaire(vec![
        single_choice_q("first", "First question", false),
        Question {
            id: "second".to_owned(),
            title: Some("Second".to_owned()),
            text: "Optional second question with choices and text".to_owned(),
            choices: vec![
                choice("a", "Alpha", None, false),
                choice("b", "Beta", None, false),
            ],
            multiple: true,
            freeform: true,
            combine_freeform: true,
            secret: false,
            required: false,
        },
    ]);
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Advance to Q2 so Back, Omit, Decline, choices, freeform, Dismiss, and Send are all present.
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 2");
    assert_eq!(focused_key(&rt).as_deref(), Some(QUESTIONNAIRE_PANEL_KEY));

    let expected_order = [
        QUESTIONNAIRE_DISMISS_KEY.to_owned(),
        choice_key(0),
        choice_key(1),
        QUESTIONNAIRE_FREEFORM_KEY.to_owned(),
        QUESTIONNAIRE_DECLINE_KEY.to_owned(),
        QUESTIONNAIRE_OMIT_KEY.to_owned(),
        QUESTIONNAIRE_BACK_KEY.to_owned(),
        QUESTIONNAIRE_NEXT_KEY.to_owned(),
    ];

    for expected in &expected_order {
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(expected.as_str()),
            "Tab should focus {expected}"
        );
        // Tab never advances or submits the Question.
        assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 2 of 2");
    }

    // Shift+Tab walks back in exact reverse order.
    for expected in expected_order.iter().rev().skip(1) {
        send_key(&mut rt, Key::Tab, SHIFT);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(expected.as_str()),
            "Shift+Tab should return focus to {expected}"
        );
    }
}

#[test]
fn accessibility_group_is_named_question_with_subject_description() {
    let (snapshot, _turn, _qid, _act_id) = snapshot_with_questionnaire(vec![single_choice_q(
        "env",
        "Which environment should I deploy to?",
        true,
    )]);
    let (rt, _replies, _session) = open_session(&snapshot);

    let group = a11y_node(&rt, QUESTIONNAIRE_PANEL_KEY);
    assert_eq!(group.get("role").and_then(|v| v.as_str()), Some("group"));
    assert_eq!(
        group.get("name").and_then(|v| v.as_str()),
        Some("Question"),
        "Questionnaire panel must be a named group 'Question' for a screen reader"
    );
    let desc = group
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        desc.contains("Which environment should I deploy to?"),
        "group description should name what is asked, got: {desc:?}"
    );

    let radio = a11y_node(&rt, &choice_key(0));
    assert_eq!(
        radio.get("role").and_then(|v| v.as_str()),
        Some("radio-button")
    );
    assert_eq!(
        radio.get("name").and_then(|v| v.as_str()),
        Some("Local (recommended)")
    );
}

#[test]
fn transcript_row_shows_asked_and_answered_for_answered_omitted_declined_and_secret() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Transcript questionnaire rows");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);

    let q_choice = single_choice_q("env", "Which environment?", true);
    let answered_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![q_choice],
            },
            outcome: QuestionnaireOutcome::Answered,
            answer: Some(Answer {
                questions: vec![QuestionAnswer::Selected {
                    choices: vec!["staging".to_owned()],
                }],
            }),
            author: None,
            asked_at: Some(SessionTimestamp(2_000)),
            settled_at: Some(SessionTimestamp(2_100)),
        },
    );

    let q_omitted = freeform_q("notes", "Any release notes?", false, false);
    let omitted_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![q_omitted],
            },
            outcome: QuestionnaireOutcome::Answered,
            answer: Some(Answer {
                questions: vec![QuestionAnswer::Omitted],
            }),
            author: None,
            asked_at: Some(SessionTimestamp(2_200)),
            settled_at: Some(SessionTimestamp(2_300)),
        },
    );

    let q_declined = single_choice_q("region", "Which region?", true);
    let declined_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![q_declined],
            },
            outcome: QuestionnaireOutcome::Declined,
            answer: None,
            author: None,
            asked_at: Some(SessionTimestamp(2_400)),
            settled_at: Some(SessionTimestamp(2_500)),
        },
    );

    let q_secret = freeform_q("secret", "Enter deploy token", true, true);
    let secret_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![q_secret],
            },
            outcome: QuestionnaireOutcome::Answered,
            answer: Some(Answer {
                questions: vec![QuestionAnswer::SecretAnswered],
            }),
            author: None,
            asked_at: Some(SessionTimestamp(2_600)),
            settled_at: Some(SessionTimestamp(2_700)),
        },
    );

    let (mut rt, _replies, _session) = open_session(&snapshot);
    // Answered, it stands behind its Turn's fold.
    rt.update(move |window, _| window.toggle_turn(turn_id));
    rt.frame(0.0);
    let answered_key = UnitKey::Activity(answered_id).to_string();
    let omitted_key = UnitKey::Activity(omitted_id).to_string();
    let declined_key = UnitKey::Activity(declined_id).to_string();
    let secret_key = UnitKey::Activity(secret_id).to_string();

    assert_eq!(
        text_of(&rt, &text_key(&answered_key)),
        "Which environment? · Staging"
    );
    assert_eq!(
        text_of(&rt, &text_key(&omitted_key)),
        "Any release notes? · Not answered"
    );
    assert_eq!(
        text_of(&rt, &text_key(&declined_key)),
        "Which region? · Declined"
    );
    assert_eq!(
        text_of(&rt, &text_key(&secret_key)),
        "Enter deploy token · Answered (secret)"
    );

    // Clicking the settled row expands QuestionnaireDetail showing Question and Answer.
    press(&mut rt, &line_key(&answered_key));
    let opened = opened_key(&answered_key);
    assert!(find(&rt, &opened).is_some());
    let detail_text = said_by(&rt, &opened).unwrap_or_default();
    assert!(detail_text.contains("Which environment?"));
    assert!(detail_text.contains("Staging"));
}

#[test]
fn unreachable_remote_holds_questionnaire_keeping_draft_and_retakes_when_recovered() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    let _ = asked(&mut replies);

    let remote = Origin::Remote("studio".to_owned());
    hand(
        &mut rt,
        RuntimeEvent::Lifecycle(ManagedEvent::Remotes(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "fp-studio".to_owned(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }])),
    );
    rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    let _ = asked(&mut replies);

    let remote_session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&remote_session, "Remote questionnaire");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    let (qid, _) = fixtures::pending_questionnaire(
        &mut snapshot,
        turn_id,
        vec![freeform_q("branch", "Target branch?", false, true)],
    );
    let session = SessionReference::new(remote.clone(), snapshot.session.id);
    rt.update({
        let session = session.clone();
        move |w, _| w.open_session(session)
    });
    let _ = asked(&mut replies);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: session,
            snapshot: Box::new(snapshot),
        },
    );
    rt.frame(0.3);

    // Stage an answer in the Questionnaire.
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    send_text(&mut rt, "release/2.0");
    assert_eq!(rt.state.questionnaire_input.text, "release/2.0");

    // Remote becomes Unreachable -> Questionnaire leaves composer's place, composer returns.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_secs(1),
                unreachable: None,
            }),
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    assert!(find(&rt, "composer").is_some());

    // Reader can compose a draft while Remote is unreachable.
    send_text(&mut rt, "follow-up prompt");
    assert_eq!(rt.state.composer.text, "follow-up prompt");

    // Remote recovers -> Questionnaire retakes composer's place with its staged draft intact!
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: remote,
            event: ManagedEvent::RemoteRecovered,
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert_eq!(rt.state.model.questionnaire_panel().id(), Some(qid));
    assert_eq!(rt.state.questionnaire_input.text, "release/2.0");
    assert_eq!(rt.state.composer.text, "follow-up prompt");
}

#[test]
fn cycling_between_approval_and_questionnaire_preserves_staged_answers() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Mixed interventions");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    let (aid, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    let (qid, _) = fixtures::pending_questionnaire(
        &mut snapshot,
        turn_id,
        vec![freeform_q("note", "Any note?", false, false)],
    );
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Oldest (Approval) stands first; ⌘I cycles to Questionnaire.
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert_eq!(rt.state.model.approval_panel().id(), Some(aid));
    send_key(&mut rt, Key::Command('i'), primary_mods(Platform::Mac));
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert_eq!(rt.state.model.questionnaire_panel().id(), Some(qid));
    assert_eq!(text_of(&rt, QUESTIONNAIRE_COUNT_KEY), "2 of 2");

    // Type draft, cycle back to Approval, then back to Questionnaire -> draft preserved.
    send_text(&mut rt, "keep me");
    send_key(&mut rt, Key::Command('i'), primary_mods(Platform::Mac));
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    send_key(&mut rt, Key::Command('i'), primary_mods(Platform::Mac));
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert_eq!(rt.state.questionnaire_input.text, "keep me");

    // Dismissing shows the combined pending-interventions way-back naming the oldest (Approval).
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, APPROVAL_WAY_BACK_KEY).is_some());
    assert!(
        said_by(&rt, APPROVAL_WAY_BACK_KEY)
            .as_deref()
            .is_some_and(|s| s.contains("1 approval, 1 questionnaire pending")),
        "mixed way-back should name both kinds pending"
    );
}

#[test]
fn mixed_way_back_with_questionnaire_oldest_reports_combined_interventions_and_opens_questionnaire()
{
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Mixed questionnaire-first");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    let (qid, _) = fixtures::pending_questionnaire(
        &mut snapshot,
        turn_id,
        vec![freeform_q("note", "Any note?", false, false)],
    );
    let (_aid, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Dismissing when Questionnaire is oldest uses QUESTIONNAIRE_WAY_BACK_KEY with combined wording
    // and pressing it opens the oldest Intervention (the Questionnaire).
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, APPROVAL_WAY_BACK_KEY).is_none());
    let way_back_text = said_by(&rt, QUESTIONNAIRE_WAY_BACK_KEY).unwrap_or_default();
    assert!(
        way_back_text.contains("1 approval, 1 questionnaire pending"),
        "expected both kinds named, got: {way_back_text:?}"
    );
    press(&mut rt, QUESTIONNAIRE_WAY_BACK_KEY);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert_eq!(rt.state.model.questionnaire_panel().id(), Some(qid));
}

#[test]
fn arrow_stepping_scrolls_highlighted_choice_into_view_on_long_list() {
    let many_choices: Vec<QuestionChoice> = (0..18)
        .map(|i| {
            choice(
                &format!("c{i}"),
                &format!("Choice number {i}"),
                Some("A detailed description line explaining this choice clearly"),
                i == 0,
            )
        })
        .collect();
    let (snapshot, _turn, _qid, _act_id) = snapshot_with_questionnaire(vec![Question {
        id: "long".to_owned(),
        title: Some("Long question".to_owned()),
        text: "Pick one of the many choices below:".to_owned(),
        choices: many_choices,
        multiple: false,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required: true,
    }]);
    let (mut rt, _replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Focus sits on the Questionnaire panel container; step down to choice 15.
    assert_eq!(focused_key(&rt).as_deref(), Some(QUESTIONNAIRE_PANEL_KEY));
    let body_rect = element(&rt, QUESTIONNAIRE_BODY_KEY).rect;
    let body_top = body_rect[1];
    let body_bottom = body_rect[1] + body_rect[3];
    let last_before = element(&rt, &choice_key(15)).rect;
    assert!(
        last_before[1] >= body_bottom,
        "choice 15 should start below the scrollable body viewport"
    );

    for _ in 0..15 {
        send_key(&mut rt, Key::Down, BARE);
    }
    settle_frames(&mut rt);

    let last_after = element(&rt, &choice_key(15)).rect;
    assert!(
        last_after[1] >= body_top && last_after[1] + last_after[3] <= body_bottom + 2.0,
        "choice 15 should scroll into view (body={body_top}..{body_bottom}, choice={}..{})",
        last_after[1],
        last_after[1] + last_after[3]
    );
}

#[test]
fn collapsed_sidekick_answered_questionnaire_row_names_author_below_line() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Sidekick answered questionnaire");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    let sidekick_id = SessionId::new();
    let act_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![single_choice_q("env", "Which environment?", true)],
            },
            outcome: QuestionnaireOutcome::Answered,
            answer: Some(Answer {
                questions: vec![QuestionAnswer::Selected {
                    choices: vec!["staging".to_owned()],
                }],
            }),
            author: Some(Author::Sidekick {
                session_id: sidekick_id,
                title: "Release assistant".to_owned(),
            }),
            asked_at: Some(SessionTimestamp(2_000)),
            settled_at: Some(SessionTimestamp(2_100)),
        },
    );

    let (mut rt, _replies, _session) = open_session(&snapshot);
    // Answered, it stands behind its Turn's fold.
    rt.update(move |window, _| window.toggle_turn(turn_id));
    rt.frame(0.0);
    let unit_key = UnitKey::SidekickAnswer {
        row: act_id,
        sidekick: sidekick_id,
    }
    .to_string();
    let author_el_key = format!("{unit_key}-author");

    // Visible while collapsed, and spoken in the accessibility tree.
    assert!(find(&rt, &opened_key(&unit_key)).is_none());
    assert_eq!(
        text_of(&rt, &author_el_key),
        "Answered by sidekick · Release assistant"
    );
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("Answered by sidekick · Release assistant")
    );

    // Expanding shows the Question/Answer detail without duplicating the author line.
    press(&mut rt, &line_key(&unit_key));
    let opened = opened_key(&unit_key);
    assert!(find(&rt, &opened).is_some());
    assert_eq!(
        text_of(&rt, &author_el_key),
        "Answered by sidekick · Release assistant"
    );
    let detail_text = said_by(&rt, &opened).unwrap_or_default();
    assert!(detail_text.contains("Which environment?"));
    assert!(detail_text.contains("Staging"));
    assert!(!detail_text.contains("Answered by sidekick"));
}

#[test]
fn debug_scenes_draw_questionnaire_and_dismissed_states() {
    let mut rt = opened().rt;
    pose(&mut rt, "questionnaire");
    let panel = element(&rt, QUESTIONNAIRE_PANEL_KEY);
    assert_eq!(panel.role, "group");
    assert_eq!(panel.label.as_deref(), Some("Question"));
    assert_eq!(text_of(&rt, QUESTIONNAIRE_PROGRESS_KEY), "Question 1 of 2");
    assert!(find(&rt, &choice_key(0)).is_some());
    assert!(find(&rt, QUESTIONNAIRE_FREEFORM_KEY).is_some());

    pose(&mut rt, "questionnaire-dismissed");
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
    assert!(find(&rt, QUESTIONNAIRE_WAY_BACK_KEY).is_some());
}

#[test]
fn pending_transcript_row_click_opens_specific_questionnaire_and_combined_freeform_submits_both() {
    let (snapshot, _turn, qid, act_id) = snapshot_with_questionnaire(vec![Question {
        id: "combo".to_owned(),
        title: Some("Details".to_owned()),
        text: "Pick a target and add notes".to_owned(),
        choices: vec![
            choice("canary", "Canary", None, true),
            choice("full", "Full rollout", None, false),
        ],
        multiple: false,
        freeform: true,
        combine_freeform: true,
        secret: false,
        required: true,
    }]);
    let (mut rt, mut replies, _session) = open_session(&snapshot);
    rt.frame(0.3);

    // Dismiss the Questionnaire, then click its pending row in the Transcript to reopen with no guard.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none());
    let row_key = UnitKey::Activity(act_id).to_string();
    assert_eq!(
        text_of(&rt, &text_key(&row_key)),
        "Pick a target and add notes · Pending"
    );
    press(&mut rt, &line_key(&row_key));
    assert!(find(&rt, QUESTIONNAIRE_PANEL_KEY).is_some());
    assert!(!rt.state.intervention_is_arming());
    assert_eq!(rt.state.model.questionnaire_panel().id(), Some(qid));

    // Select choice 0 AND type additional text -> both remain active and submit as SelectedWithFreeform.
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    assert!(a11y_is_checked(&rt, &choice_key(0)));
    press(&mut rt, QUESTIONNAIRE_FREEFORM_KEY);
    send_text(&mut rt, "10% traffic first");
    assert!(a11y_is_checked(&rt, &choice_key(0)));
    send_key(&mut rt, Key::Enter, BARE);

    let submitted = submitted_questionnaires(&mut replies);
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0],
        (
            qid,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![QuestionAnswer::SelectedWithFreeform {
                        choices: vec!["canary".to_owned()],
                        text: "10% traffic first".to_owned(),
                    }],
                },
            }
        )
    );
}

#[test]
fn platform_button_key_hints_format_via_chords_on_mac_and_windows_linux() {
    let (snapshot, _turn, _qid, _act_id) = snapshot_with_questionnaire(vec![
        single_choice_q("first", "First?", false),
        single_choice_q("second", "Second?", false),
    ]);
    for platform in Platform::ALL {
        let (mut rt, _replies, _session) = open_session_with_platform(&snapshot, platform);
        rt.frame(0.3);
        let omit_hint = omit_chord_label(platform);
        let decline_hint = decline_chord_label(platform);
        assert!(
            said_by(&rt, QUESTIONNAIRE_OMIT_KEY)
                .as_deref()
                .is_some_and(|s| s.contains(&omit_hint)),
            "Omit button should display {omit_hint:?} on {platform:?}"
        );
        assert!(
            said_by(&rt, QUESTIONNAIRE_DECLINE_KEY)
                .as_deref()
                .is_some_and(|s| s.contains(&decline_hint)),
            "Decline button should display {decline_hint:?} on {platform:?}"
        );
    }
}
