//! Headless tests for composer Slash Command and Skill completions, atomic
//! Skill Invocation pills, TUI-only command answers, `/exit`, availability
//! refusals, short-window clamping, and accessibility (spec E4, E10, E11, E16).

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::{SemanticCommandId, tui_command_unavailable_message};
use shaman_client_model::completion::{COMPLETION_ROWS, command_matches_for_on};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AdmitPromptRequest, ClientKind, ExecutionDirectory, MessageStatus, Origin, PromptDelivery,
    ProviderId, SessionReference, SessionSnapshot, SkillCatalog, SkillCatalogCapabilities,
    SkillCatalogRequest, SkillCatalogStatus, SkillDescriptor, SkillId, TurnStatus,
};

use super::completion::{
    COMPLETION_LIST_KEY, COMPLETION_MESSAGE_KEY, COMPLETION_PANEL_KEY, command_row_key,
    skill_row_key,
};
use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{asked, element, find, hand, opened, press, rect, running, text_of};
use crate::window::{BAND, Window};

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
const CMD: Mods = Mods { cmd: true, ..BARE };

fn session(title: &str, turns: usize, working: bool) -> SessionSnapshot {
    let mut snapshot = fixtures::snapshot(&fixtures::session(), title);
    snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: ProviderId::new("codex"),
        model: shaman_protocol::ModelId::new("gpt-5.4"),
        options: Default::default(),
    });
    fixtures::conversation(&mut snapshot, turns);
    if !working {
        snapshot.turns.last_mut().unwrap().status = TurnStatus::Completed;
        snapshot.messages.last_mut().unwrap().status = MessageStatus::Completed;
        snapshot.session.status = shaman_protocol::SessionStatus::Idle;
    }
    snapshot
}

fn reference(snapshot: &SessionSnapshot) -> SessionReference {
    SessionReference::new(Origin::Local, snapshot.session.id)
}

fn open_session(
    snapshot: &SessionSnapshot,
    platform: Platform,
) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let crate::testing::Opened {
        mut rt, recorded, ..
    } = opened();
    rt.update(move |window, _| window.platform = platform);
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for sessions");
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
    (rt, replies, recorded)
}

fn on_landing(platform: Platform) -> (Runtime<Window>, Replies, crate::os::Recorded) {
    let crate::testing::Opened {
        mut rt, recorded, ..
    } = opened();
    rt.update(move |window, _| {
        window.platform = platform;
        window.composer.focused = true;
    });
    let mut replies = running(&mut rt);
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies, recorded)
}

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(0.5);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn tap(rt: &mut Runtime<Window>, key: Key) {
    send_key(rt, key, BARE);
}

fn typed(rt: &mut Runtime<Window>, words: &str) {
    tap(rt, Key::Text(words.to_owned()));
}

fn draft(rt: &Runtime<Window>) -> String {
    let key = rt.state.model.draft_in_view();
    rt.state.model.drafts().text(&key).to_owned()
}

fn admitted(replies: &mut Replies) -> Vec<AdmitPromptRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request),
            _ => None,
        })
        .collect()
}

fn interrupted(replies: &mut Replies) -> bool {
    asked(replies)
        .iter()
        .any(|ask| matches!(ask, Ask::Model(ClientTransition::InterruptSession { .. })))
}

fn skill(name: &str, description: &str, scope: Option<&str>) -> SkillDescriptor {
    SkillDescriptor {
        id: SkillId::new(format!("skill:{name}")),
        name: name.to_owned(),
        description: description.to_owned(),
        scope: scope.map(str::to_owned),
    }
}

fn deliver_skills(
    rt: &mut Runtime<Window>,
    skills: Vec<SkillDescriptor>,
    max_distinct_invocations: Option<u32>,
) {
    let request = rt
        .state
        .skill_catalog_request()
        .expect("open session has a skill catalog request");
    let catalog = SkillCatalog {
        provider: request.provider.clone(),
        execution_directory: request.execution_directory.clone(),
        skills,
        capabilities: SkillCatalogCapabilities {
            max_distinct_invocations,
            supported_deliveries: Vec::new(),
        },
        status: SkillCatalogStatus::Fresh { warning: None },
    };
    hand(rt, RuntimeEvent::SkillsListed { request, catalog });
    rt.frame(0.0);
}

fn completion_option_keys(rt: &Runtime<Window>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|el| !el.exiting && el.role == "option")
        .filter_map(|el| el.key)
        .filter(|key| key.starts_with("composer-completion-"))
        .collect()
}

/// The option rows standing whole inside the listbox, top to bottom.
fn options_in_view(rt: &Runtime<Window>) -> Vec<String> {
    completion_option_keys(rt)
        .into_iter()
        .filter(|key| {
            let row = element(rt, key);
            row.visible[3] + 0.5 >= row.rect[3]
        })
        .collect()
}

/// The last row of the list every slash command stands in.
fn last_command(platform: Platform) -> String {
    command_row_key(
        *command_matches_for_on(
            ClientKind::Desktop,
            crate::chords::chord_platform(platform),
            "",
        )
        .last()
        .expect("the desktop app offers slash commands"),
    )
}

fn active_descendant(rt: &Runtime<Window>) -> Option<String> {
    let tree = rt.accessibility_tree();
    let composer = tree
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("composer"))
        .map(|(_, node)| node)?;
    let target = composer.active_descendant()?;
    tree.nodes
        .iter()
        .find(|(id, _)| *id == target)
        .and_then(|(_, node)| node.author_id().map(str::to_owned))
}

#[test]
fn slash_completions_show_ten_rows_and_keep_transcript_field_reading_and_button_still() {
    let idle = session("Completions", 3, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    let viewport = crate::transcript::viewport_key(&reference(&idle));

    let transcript_before = rect(&rt, &viewport);
    let box_before = rect(&rt, "composer-box");
    let field_before = rect(&rt, "composer");
    let reading_before = rect(&rt, "composer-agent-reading");
    let button_before = rect(&rt, "composer-button");
    assert_eq!(
        element(&rt, "composer-box").radius,
        10.0,
        "composer-box keeps rounded top corners while completion is shut"
    );

    typed(&mut rt, "/");
    // Advance slightly so entrance fade is active; nothing on screen may move in any frame.
    rt.frame(1.0 / 60.0);

    let panel_el = element(&rt, COMPLETION_PANEL_KEY);
    assert!(
        panel_el.opacity < 1.0,
        "completion list fades in where it stands (opacity={} on first frame)",
        panel_el.opacity
    );
    settle(&mut rt);
    assert!(
        (element(&rt, COMPLETION_PANEL_KEY).opacity - 1.0).abs() < 0.01,
        "completion list reaches full opacity once settled"
    );
    assert!(
        element(&rt, "composer-box").radius < 0.01,
        "composer-box squares its top corners while completion is open"
    );

    let panel = rect(&rt, COMPLETION_PANEL_KEY);
    let box_open = rect(&rt, "composer-box");
    assert!(
        (panel.x - box_open.x).abs() < 0.5 && (panel.w - box_open.w).abs() < 0.5,
        "completion list must match composer-box width: panel={panel:?} box={box_open:?}"
    );
    assert!(
        ((panel.y + panel.h) - box_open.y).abs() < 0.5,
        "completion list must stand flush on top of composer-box: panel={panel:?} box={box_open:?}"
    );
    assert_eq!(rect(&rt, &viewport), transcript_before, "Transcript moved");
    assert_eq!(box_open, box_before, "composer-box moved");
    assert_eq!(rect(&rt, "composer"), field_before, "composer field moved");
    assert_eq!(
        rect(&rt, "composer-agent-reading"),
        reading_before,
        "agent reading moved"
    );
    assert_eq!(
        rect(&rt, "composer-button"),
        button_before,
        "composer button moved"
    );

    let options = completion_option_keys(&rt);
    assert_eq!(options_in_view(&rt), options[..COMPLETION_ROWS]);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(options[0].as_str()),
        "composer exposes active_descendant pointing to the selected option"
    );

    // Narrowing with letters keeps the list live; whitespace closes it.
    typed(&mut rt, "mod");
    let narrowed = completion_option_keys(&rt);
    assert_eq!(
        narrowed.first().map(String::as_str),
        Some(command_row_key(SemanticCommandId::ModelList).as_str())
    );
    typed(&mut rt, " ");
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "whitespace ends the single-word slash trigger"
    );
    settle(&mut rt);
    assert_eq!(
        element(&rt, "composer-box").radius,
        10.0,
        "composer-box restores rounded top corners once completion shuts"
    );
    assert_eq!(rect(&rt, &viewport), transcript_before);
}

#[test]
fn completion_list_clamps_below_band_and_scrolls_in_a_short_window() {
    let idle = session("Short", 3, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    rt.set_viewport((1280.0, 300.0), 2.0);
    settle(&mut rt);

    typed(&mut rt, "/");
    settle(&mut rt);

    let panel = rect(&rt, COMPLETION_PANEL_KEY);
    let box_rect = rect(&rt, "composer-box");
    assert!(
        panel.y >= BAND,
        "short window must clamp completion list below the band ({BAND}): panel={panel:?}"
    );
    assert!(
        ((panel.y + panel.h) - box_rect.y).abs() < 0.5,
        "panel stays flush above composer-box in short window: panel={panel:?} box={box_rect:?}"
    );
    assert!(
        (panel.w - box_rect.w).abs() < 0.5,
        "panel keeps composer-box width in short window"
    );

    // Stepping down moves selection through the clamped list.
    let first = active_descendant(&rt);
    for _ in 0..7 {
        tap(&mut rt, Key::Down);
    }
    let eighth = active_descendant(&rt);
    assert_ne!(
        first, eighth,
        "arrow keys step through items in short window"
    );
    assert!(rect(&rt, COMPLETION_PANEL_KEY).y >= BAND);
}

#[test]
fn navigation_uses_arrows_everywhere_ctrl_n_p_on_mac_alone_and_esc_stays_shut_in_token() {
    for platform in Platform::ALL {
        let name = platform.name();
        let working = session("Keys", 2, true);
        let (mut rt, mut replies, _) = open_session(&working, platform);

        typed(&mut rt, "/");
        let options = completion_option_keys(&rt);
        assert_eq!(active_descendant(&rt).as_deref(), Some(options[0].as_str()));

        tap(&mut rt, Key::Down);
        assert_eq!(
            active_descendant(&rt).as_deref(),
            Some(options[1].as_str()),
            "{name}: Down moves next"
        );
        tap(&mut rt, Key::Up);
        assert_eq!(
            active_descendant(&rt).as_deref(),
            Some(options[0].as_str()),
            "{name}: Up moves previous"
        );
        tap(&mut rt, Key::Up);
        assert_eq!(
            active_descendant(&rt).as_deref(),
            Some(last_command(platform).as_str()),
            "{name}: Up wraps to last"
        );

        // Esc shuts the list without clearing the draft or arming an interrupt on a working Turn.
        tap(&mut rt, Key::Escape);
        assert!(
            find(&rt, COMPLETION_PANEL_KEY).is_none(),
            "{name}: Esc shuts completion list"
        );
        assert_eq!(draft(&rt), "/", "{name}: Esc keeps draft");
        assert!(
            !rt.state.model.interrupt_armed(),
            "{name}: Esc closing completion does not arm interrupt"
        );
        assert!(!interrupted(&mut replies), "{name}: nothing interrupted");

        // Staying inside the dismissed token keeps the list shut.
        typed(&mut rt, "mo");
        assert!(
            find(&rt, COMPLETION_PANEL_KEY).is_none(),
            "{name}: typing further in the same token keeps list shut"
        );
        tap(&mut rt, Key::Left);
        tap(&mut rt, Key::Right);
        assert!(
            find(&rt, COMPLETION_PANEL_KEY).is_none(),
            "{name}: moving caret within the same token keeps list shut"
        );

        // Deleting back past `/` leaves the token; typing `/` reopens completions.
        for _ in 0..3 {
            tap(&mut rt, Key::Backspace);
        }
        assert_eq!(draft(&rt), "");
        typed(&mut rt, "/");
        assert!(
            find(&rt, COMPLETION_PANEL_KEY).is_some(),
            "{name}: re-entering a new slash token opens completions again"
        );

        // Ctrl+N / Ctrl+P step the list on macOS alone; off macOS Ctrl+N begins a new Session.
        if platform == Platform::Mac {
            send_key(&mut rt, Key::Text("n".to_owned()), CTRL);
            assert_eq!(
                active_descendant(&rt).as_deref(),
                Some(options[1].as_str()),
                "Mac: Ctrl+N steps next"
            );
            send_key(&mut rt, Key::Text("p".to_owned()), CTRL);
            assert_eq!(
                active_descendant(&rt).as_deref(),
                Some(options[0].as_str()),
                "Mac: Ctrl+P steps previous"
            );
        } else {
            send_key(&mut rt, Key::Command('n'), CTRL);
            assert!(
                rt.state.model.open().route().is_none(),
                "{name}: Ctrl+N begins a new Session off macOS"
            );
        }
    }
}

#[test]
fn tab_takes_completion_when_open_and_leaves_field_otherwise() {
    let idle = session("TabComp", 1, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);

    typed(&mut rt, "/asid");
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(command_row_key(SemanticCommandId::AsideToggle).as_str())
    );
    let aside_before = rt.state.panes.aside.is_open();
    tap(&mut rt, Key::Tab);
    assert_ne!(
        rt.state.panes.aside.is_open(),
        aside_before,
        "Tab takes the selected slash command and runs it"
    );
    assert_eq!(draft(&rt), "", "draft cleared after running command");
    assert!(element(&rt, "composer").focused, "focus stays in composer");

    // With no completion list open, Tab leaves the field for the button.
    tap(&mut rt, Key::Tab);
    assert!(!element(&rt, "composer").focused);
    assert!(element(&rt, "composer-button").focused);
}

#[test]
fn skill_invocation_is_one_atomic_unit_with_step_backspace_selection_undo_submit_and_recall() {
    let mut idle = session("Skills", 1, false);
    let (mut rt, mut replies, _) = open_session(&idle, Platform::Mac);
    // Include two same-named `review` skills with distinct scopes so plain `$review`
    // would be ambiguous under `resolve_skills` inference, proving Undo restores
    // the explicit pill binding rather than falling back to name inference.
    let user_review = SkillDescriptor {
        id: SkillId::new("skill:review-user"),
        name: "review".to_owned(),
        description: "Personal review checklist".to_owned(),
        scope: Some("user".to_owned()),
    };
    deliver_skills(
        &mut rt,
        vec![
            skill("review", "Inspect the diff for bugs", Some("repo")),
            user_review,
            skill("release", "Prepare release notes", None),
            skill("lint", "Run linters", None),
        ],
        None,
    );

    // `$` mid-word or `$5` must not open Skill completions.
    typed(&mut rt, "cost a$5 ");
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());
    for _ in 0.."cost a$5 ".len() {
        tap(&mut rt, Key::Backspace);
    }

    // `$re` opens Skill completions ranked by TUI rules: both `review` scopes, `release`, `lint`.
    typed(&mut rt, "Check $re");
    let options = completion_option_keys(&rt);
    assert_eq!(
        options,
        vec![
            skill_row_key(&SkillId::new("skill:review")),
            skill_row_key(&SkillId::new("skill:review-user")),
            skill_row_key(&SkillId::new("skill:release")),
            skill_row_key(&SkillId::new("skill:lint")),
        ]
    );

    // Taking `$review` with Return replaces `$re` with one pill + trailing space.
    tap(&mut rt, Key::Enter);
    assert_eq!(draft(&rt), "Check $review ");
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());
    let pills: Vec<_> = rt
        .state
        .composer
        .pills()
        .map(|(r, id)| (r, id.to_owned()))
        .collect();
    assert_eq!(pills.len(), 1, "one Skill Invocation pill inserted");
    assert_eq!(pills[0].0, 6..13);
    assert_eq!(rt.state.composer.focus, 14);

    // Delete the trailing space: caret now stands right after `$review` pill (byte 13),
    // and completion must NOT spuriously reopen over the already-bound pill.
    tap(&mut rt, Key::Backspace);
    assert_eq!(draft(&rt), "Check $review");
    assert_eq!(rt.state.composer.focus, 13);
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "caret at end of bound Skill pill does not reopen completion"
    );

    // Caret steps over the entire `$review` unit in one Left / Right press.
    tap(&mut rt, Key::Left);
    assert_eq!(
        rt.state.composer.focus, 6,
        "Left steps cleanly over $review from 13 to 6"
    );
    tap(&mut rt, Key::Right);
    assert_eq!(
        rt.state.composer.focus, 13,
        "Right steps cleanly over $review from 6 to 13"
    );

    // A selection that touches the pill covers the entire pill.
    send_key(&mut rt, Key::Left, SHIFT);
    assert_eq!(
        rt.state.composer.range(),
        (6, 13),
        "Shift+Left from pill end selects the whole pill"
    );
    // Collapse back to end and check programmatic partial selection snaps to cover it.
    rt.update(|w, _| w.composer.set_selection(9, 13));
    rt.frame(0.0);
    assert_eq!(
        rt.state.composer.range(),
        (6, 13),
        "selection touching inside pill grows to cover the whole pill"
    );

    // Backspace from the pill's right edge takes the whole pill in one press.
    rt.update(|w, _| w.composer.set_caret(13));
    rt.frame(0.0);
    tap(&mut rt, Key::Backspace);
    assert_eq!(draft(&rt), "Check ", "Backspace removed $review whole");
    assert_eq!(rt.state.composer.pills().count(), 0);
    assert!(
        rt.state
            .model
            .drafts()
            .get(&rt.state.model.draft_in_view())
            .unwrap()
            .bindings()
            .iter()
            .next()
            .is_none(),
        "Draft binding dropped with the pill"
    );

    // Undo brings `$review` back both as a Rune pill AND as an explicit (non-inferred)
    // Draft SkillInvocation for `skill:review` (repo), avoiding ambiguity with `skill:review-user`.
    send_key(&mut rt, Key::Command('z'), CMD);
    assert_eq!(draft(&rt), "Check $review", "Undo restored $review text");
    let restored_pills: Vec<_> = rt.state.composer.pills().map(|(r, _)| r).collect();
    assert_eq!(restored_pills, vec![6..13], "Undo restored Rune pill");
    {
        let key = rt.state.model.draft_in_view();
        let current_draft = rt.state.model.drafts().get(&key).unwrap();
        assert_eq!(
            current_draft.skill_issue(),
            None,
            "restored explicit binding is unambiguous even with two `review` skills"
        );
        let restored_skills: Vec<_> = current_draft
            .bindings()
            .recognized_in(current_draft.text())
            .filter_map(|binding| match &binding.kind {
                shaman_client_model::text_binding::BindingKind::Skill(bound) => Some(bound),
                _ => None,
            })
            .collect();
        assert_eq!(restored_skills.len(), 1);
        assert!(
            !restored_skills[0].is_inferred(),
            "Undo restored an explicit binding, not name inference"
        );
        assert_eq!(restored_skills[0].skill_id(), &SkillId::new("skill:review"));
        assert_eq!(restored_skills[0].scope(), Some("repo"));
    }

    // Submitting sends the Prompt with SkillInvocation carried on the wire.
    typed(&mut rt, " now");
    tap(&mut rt, Key::Enter);
    let sent = admitted(&mut replies);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].prompt.text, "Check $review now");
    assert_eq!(sent[0].prompt.skill_invocations.len(), 1);
    assert_eq!(sent[0].prompt.skill_invocations[0].name, "review");
    assert_eq!(
        sent[0].prompt.skill_invocations[0].skill_id,
        SkillId::new("skill:review")
    );
    assert_eq!(
        sent[0].prompt.skill_invocations[0].scope.as_deref(),
        Some("repo")
    );
    assert_eq!(sent[0].prompt.skill_invocations[0].span.range(), 6..13);

    // After delivery, recalling the Prompt from history restores `$review` as a pill unit.
    let prompt = sent[0].prompt.clone();
    hand(
        &mut rt,
        RuntimeEvent::PromptAdmitted {
            session: reference(&idle),
            prompt_id: prompt.id,
        },
    );
    idle.revision = shaman_protocol::SessionRevision(idle.revision.0 + 1);
    idle.prompts.push(shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text,
        references: prompt.references,
        skill_invocations: prompt.skill_invocations,
        attachments: Vec::new(),
        delivery: PromptDelivery::Steer,
        admission_order: shaman_protocol::PromptOrder(1),
        status: shaman_protocol::PromptStatus::Delivered,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
            idle.clone(),
        )),
    );
    tap(&mut rt, Key::Up);
    assert_eq!(draft(&rt), "Check $review now");
    let recalled_pills: Vec<_> = rt.state.composer.pills().map(|(r, _)| r).collect();
    assert_eq!(
        recalled_pills,
        vec![6..13],
        "recalling Prompt from history restores Skill Invocation as an atomic pill"
    );
}

#[test]
fn terminal_only_commands_are_omitted_from_completions_and_answered_with_draft_kept() {
    let cases = [(
        "/themes",
        SemanticCommandId::ThemeList,
        "/themes isn't in the desktop app yet. Run `shaman` in a terminal and use /themes there.",
    )];

    let idle = session("TuiCommands", 1, false);
    let (mut rt, mut replies, _) = open_session(&idle, Platform::Mac);

    // None of these appears in `/` completions.
    typed(&mut rt, "/");
    let initial = completion_option_keys(&rt);
    for (_, id, _) in &cases {
        assert!(
            !initial.contains(&command_row_key(*id)),
            "{id:?} must be omitted from `/` completions"
        );
    }
    // `/metrics` is now offered on desktop and appears when filtering by prefix.
    typed(&mut rt, "me");
    let metrics_offered = completion_option_keys(&rt);
    assert!(
        metrics_offered.contains(&command_row_key(SemanticCommandId::MetricsShow)),
        "MetricsShow must appear in desktop `/me` completions"
    );
    tap(&mut rt, Key::Backspace);
    tap(&mut rt, Key::Backspace);
    tap(&mut rt, Key::Backspace);

    // Typed in full, none appears in completions and each is answered on the composer line with the draft kept.
    for (written, id, expected) in cases {
        assert_eq!(
            tui_command_unavailable_message(id).as_deref(),
            Some(expected)
        );
        typed(&mut rt, written);
        let offered = completion_option_keys(&rt);
        assert!(
            !offered.contains(&command_row_key(id)),
            "{written} must not appear in completions"
        );
        tap(&mut rt, Key::Enter);
        assert_eq!(
            text_of(&rt, "composer-line"),
            expected,
            "{written} composer line wording"
        );
        assert_eq!(draft(&rt), written, "{written}: draft must be kept");
        assert!(
            admitted(&mut replies).is_empty(),
            "{written} must never send as a Prompt"
        );
        for _ in 0..written.len() {
            tap(&mut rt, Key::Backspace);
        }
    }
}

#[test]
fn slash_exit_quits_the_app_and_leaves_the_server_running() {
    let idle = session("Exit", 1, false);
    let (mut rt, mut replies, recorded) = open_session(&idle, Platform::Mac);

    typed(&mut rt, "/ex");
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(command_row_key(SemanticCommandId::ApplicationExit).as_str())
    );
    tap(&mut rt, Key::Enter);
    assert_eq!(*recorded.quits.borrow(), 1, "/exit quits the app");
    assert!(admitted(&mut replies).is_empty(), "sends no Prompt");

    // Also when typed in full after dismissing completions.
    typed(&mut rt, "/exit");
    tap(&mut rt, Key::Escape);
    tap(&mut rt, Key::Enter);
    assert_eq!(
        *recorded.quits.borrow(),
        2,
        "typed-in-full /exit quits the app"
    );
}

#[test]
fn unavailable_listed_slash_commands_are_refused_with_the_availability_sentence() {
    // On the Landing: `/compact` and `/settle` cannot act.
    let (mut rt, mut replies, _) = on_landing(Platform::Mac);
    typed(&mut rt, "/compact");
    tap(&mut rt, Key::Enter);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Open a session to compact its context"
    );
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "completion shuts on refusal so the composer line is visible"
    );
    assert!(admitted(&mut replies).is_empty());

    // In an open Session: `/worktree` and `/questions` cannot act.
    let idle = session("Open", 1, false);
    let (mut rt, mut replies, _) = open_session(&idle, Platform::Mac);
    typed(&mut rt, "/worktree");
    tap(&mut rt, Key::Enter);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Start a new session before choosing a worktree"
    );
    assert!(admitted(&mut replies).is_empty());

    for _ in 0.."/worktree".len() {
        tap(&mut rt, Key::Backspace);
    }
    typed(&mut rt, "/questions");
    tap(&mut rt, Key::Enter);
    assert_eq!(text_of(&rt, "composer-line"), "No questionnaire is pending");
    assert!(admitted(&mut replies).is_empty());
}

#[test]
fn skill_completions_offer_every_match_and_respect_provider_cap_loading_and_a11y_roles() {
    let idle = session("Caps", 1, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);

    // Before the Skill Catalog arrives: shows loading message.
    typed(&mut rt, "$");
    assert_eq!(text_of(&rt, COMPLETION_MESSAGE_KEY), "Loading skills…");

    // Load 12 skills with max_distinct_invocations = 1.
    let many: Vec<_> = (0..12)
        .map(|i| skill(&format!("skill-{i:02}"), "A skill", None))
        .collect();
    deliver_skills(&mut rt, many, Some(1));
    assert!(find(&rt, COMPLETION_MESSAGE_KEY).is_none());
    let options = completion_option_keys(&rt);
    assert_eq!(options_in_view(&rt), options[..COMPLETION_ROWS]);

    // Keying down past the rows in view reaches the rest, and only the last wraps.
    for _ in 0..11 {
        tap(&mut rt, Key::Down);
    }
    settle(&mut rt);
    let last = skill_row_key(&SkillId::new("skill:skill-11"));
    assert_eq!(active_descendant(&rt).as_deref(), Some(last.as_str()));
    assert_eq!(options_in_view(&rt).last(), Some(&last));
    tap(&mut rt, Key::Down);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(options[0].as_str()),
        "past the last Skill the list wraps to its first"
    );

    // Accessibility: listbox role on list, option role on rows.
    let tree = rt.accessibility_tree();
    let listbox = tree
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(COMPLETION_LIST_KEY))
        .map(|(_, node)| node.role());
    assert_eq!(listbox, Some(rune::accesskit::Role::ListBox));

    // Take `skill-00`, then type `$skill`: `skill-00` stays offered, others are disabled (at limit).
    tap(&mut rt, Key::Enter);
    typed(&mut rt, "$skill");
    let disabled_node = rt
        .accessibility_tree()
        .nodes
        .into_iter()
        .find(|(_, node)| node.author_id() == Some("composer-completion-skill-skill:skill-01"))
        .map(|(_, node)| node.is_disabled());
    assert_eq!(
        disabled_node,
        Some(true),
        "skills past provider distinct limit are marked aria_disabled"
    );

    // Failed catalog listing shows unavailable status.
    let request = rt
        .state
        .skill_catalog_request()
        .unwrap_or_else(|| SkillCatalogRequest {
            provider: ProviderId::new("codex"),
            execution_directory: ExecutionDirectory {
                path: fixtures::workspace(),
            },
        });
    hand(
        &mut rt,
        RuntimeEvent::SkillListingFailed {
            request,
            error: "provider offline".to_owned(),
        },
    );
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, COMPLETION_MESSAGE_KEY),
        "Skills unavailable · provider offline"
    );
}

#[test]
fn skill_dismissal_stays_shut_in_token_and_pointer_click_takes_completion() {
    let idle = session("SkillDismiss", 1, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    deliver_skills(
        &mut rt,
        vec![
            skill("review", "Inspect diff", Some("repo")),
            skill("lint", "Run linters", None),
        ],
        None,
    );

    typed(&mut rt, "Use $re");
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_some());

    // Esc shuts; staying inside `$re` / `$rev` keeps it shut.
    tap(&mut rt, Key::Escape);
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());
    typed(&mut rt, "v");
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "typing inside dismissed skill token keeps list shut"
    );
    tap(&mut rt, Key::Left);
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "moving caret inside dismissed skill token keeps list shut"
    );

    // Stepping past `$` leaves the token; stepping back in reopens the list.
    for _ in 0..3 {
        tap(&mut rt, Key::Left);
    }
    assert_eq!(rt.state.composer.focus, 4, "caret stands before `$`");
    tap(&mut rt, Key::Right);
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_some(),
        "re-entering the skill token after leaving it opens the list again"
    );

    // Pressing a Skill row with the pointer inserts the Skill Invocation pill and keeps composer focus.
    settle(&mut rt);
    press(&mut rt, &skill_row_key(&SkillId::new("skill:lint")));
    assert!(
        draft(&rt).contains("$lint "),
        "pointer press inserts chosen Skill: {:?}",
        draft(&rt)
    );
    assert!(element(&rt, "composer").focused);
}

#[test]
fn completion_and_skill_pill_scenes_draw_their_surfaces() {
    let mut rt = crate::testing::Opening::new().open().rt;
    crate::testing::pose(&mut rt, "composer-completions-commands");
    assert_eq!(options_in_view(&rt).len(), COMPLETION_ROWS);

    crate::testing::pose(&mut rt, "composer-completions-skills");
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_some());
    assert!(find(&rt, &skill_row_key(&SkillId::new("skill:review"))).is_some());

    crate::testing::pose(&mut rt, "composer-skill-pill");
    assert_eq!(rt.state.composer.pills().count(), 1);
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());
}

#[test]
fn escape_dismisses_intervention_that_arrived_while_completion_was_open() {
    let mut working = session("InterventionEsc", 1, true);
    let turn_id = working.turns.last().unwrap().id;
    let (mut rt, _, _) = open_session(&working, Platform::Mac);

    // Open Slash Command completion in the composer.
    typed(&mut rt, "/as");
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_some(),
        "completion list stands open before Intervention arrives"
    );

    // An Approval arrives and replaces the composer on screen.
    let _ = fixtures::pending_approval(
        &mut working,
        turn_id,
        shaman_protocol::ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        Some("Run tests"),
    );
    working.revision = shaman_protocol::SessionRevision(working.revision.0 + 1);
    hand(
        &mut rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
            working.clone(),
        )),
    );
    rt.frame(0.0);
    assert!(
        find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_some(),
        "Approval replaced the composer"
    );
    assert!(
        find(&rt, "composer").is_none(),
        "composer is unmounted while Approval stands"
    );

    // Pressing Esc once must dismiss the standing Approval (not be silently
    // swallowed by the unmounted completion list).
    tap(&mut rt, Key::Escape);
    assert!(
        find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_none(),
        "single Esc dismisses the standing Approval"
    );
    assert!(
        find(&rt, "composer").is_some(),
        "composer returns after dismissing the Approval"
    );
}

#[test]
fn recalling_prompt_forward_from_history_does_not_open_completion_or_hijack_down() {
    let mut idle = session("RecallSkill", 1, false);
    let (mut rt, mut replies, _) = open_session(&idle, Platform::Mac);
    deliver_skills(
        &mut rt,
        vec![
            skill("review", "Inspect diff", Some("repo")),
            skill("release", "Prepare release notes", None),
        ],
        None,
    );

    // Submit two Prompts so both enter the session's Prompt history, with the
    // second one ending in `$re`.
    for (order, text) in [(1, "first prompt"), (2, "check $re")] {
        typed(&mut rt, text);
        if find(&rt, COMPLETION_PANEL_KEY).is_some() {
            tap(&mut rt, Key::Escape);
        }
        tap(&mut rt, Key::Enter);
        let sent = admitted(&mut replies);
        assert_eq!(sent.len(), 1);
        let prompt = sent[0].prompt.clone();
        hand(
            &mut rt,
            RuntimeEvent::PromptAdmitted {
                session: reference(&idle),
                prompt_id: prompt.id,
            },
        );
        idle.revision = shaman_protocol::SessionRevision(idle.revision.0 + 1);
        idle.prompts.push(shaman_protocol::Prompt {
            id: prompt.id,
            text: prompt.text,
            references: prompt.references,
            skill_invocations: prompt.skill_invocations,
            attachments: Vec::new(),
            delivery: PromptDelivery::Steer,
            admission_order: shaman_protocol::PromptOrder(order),
            status: shaman_protocol::PromptStatus::Delivered,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        hand(
            &mut rt,
            RuntimeEvent::Session(shaman_client_model::events::SessionEvent::snapshot(
                idle.clone(),
            )),
        );
        rt.frame(0.0);
    }

    // Recall back twice to "first prompt" (caret at 0), move caret to end, then recall forward.
    tap(&mut rt, Key::Up);
    assert_eq!(draft(&rt), "check $re");
    tap(&mut rt, Key::Up);
    assert_eq!(draft(&rt), "first prompt");

    // Move caret to end of "first prompt" so Down recalls forward to "check $re" with caret at end.
    for _ in 0.."first prompt".len() {
        tap(&mut rt, Key::Right);
    }
    tap(&mut rt, Key::Down);
    assert_eq!(draft(&rt), "check $re");
    assert_eq!(rt.state.composer.focus, "check $re".len());
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "recalling forward to a Prompt ending in `$re` must not pop completion open"
    );

    // Next Down continues forward to the empty scratch draft rather than cycling completions.
    tap(&mut rt, Key::Down);
    assert_eq!(
        draft(&rt),
        "",
        "second Down advances history back to scratch draft instead of being hijacked by completion"
    );
}

#[test]
fn skill_refusal_dismisses_message_only_completion_and_omits_dangling_controls() {
    let idle = session("SkillRefused", 1, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    // Deliver a catalog with a warning and two same-named `review` skills so
    // `$missing` renders a message-only panel (no listbox) and `$review` is refused as ambiguous.
    let request = rt
        .state
        .skill_catalog_request()
        .expect("open session has a skill catalog request");
    let catalog = SkillCatalog {
        provider: request.provider.clone(),
        execution_directory: request.execution_directory.clone(),
        skills: vec![
            skill("review", "Inspect diff", Some("repo")),
            SkillDescriptor {
                id: SkillId::new("skill:review-user"),
                name: "review".to_owned(),
                description: "Personal review".to_owned(),
                scope: Some("user".to_owned()),
            },
        ],
        capabilities: SkillCatalogCapabilities {
            max_distinct_invocations: None,
            supported_deliveries: Vec::new(),
        },
        status: SkillCatalogStatus::Fresh {
            warning: Some("Partial skill catalog".to_owned()),
        },
    };
    hand(&mut rt, RuntimeEvent::SkillsListed { request, catalog });
    rt.frame(0.0);

    // First verify a message-only panel (`$missing` -> warning only) does NOT attach
    // a dangling `aria-controls` to the unmounted `COMPLETION_LIST_KEY`.
    typed(&mut rt, "Use $missing");
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_some());
    assert!(find(&rt, COMPLETION_LIST_KEY).is_none());
    assert!(find(&rt, COMPLETION_MESSAGE_KEY).is_some());
    {
        let tree = rt.accessibility_tree();
        let composer = tree
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("composer"))
            .map(|(_, node)| node)
            .expect("composer node in accessibility tree");
        assert!(
            composer.controls().is_empty(),
            "message-only panel must not point aria-controls at an unmounted listbox"
        );
    }

    // Clear and set up an ambiguous `$review` followed by an unmatched `$missing` so
    // the message-only panel is open when Return submits and gets SkillRefused.
    for _ in 0.."Use $missing".len() {
        tap(&mut rt, Key::Backspace);
    }
    typed(&mut rt, "Run $review $missing");
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_some(),
        "message-only panel stands open for `$missing`"
    );
    assert!(find(&rt, COMPLETION_LIST_KEY).is_none());

    // Pressing Enter submits (no candidate to accept), hits SkillRefused for ambiguous
    // `$review`, writes the refusal on `composer-line`, and dismisses the message-only panel.
    tap(&mut rt, Key::Enter);
    assert!(
        find(&rt, COMPLETION_PANEL_KEY).is_none(),
        "SkillRefused dismisses the message-only completion panel so composer-line is visible"
    );
    let refusal = text_of(&rt, "composer-line");
    assert!(
        refusal.contains("review"),
        "composer-line explains the Skill refusal: {refusal:?}"
    );
}

#[test]
fn stationary_pointer_over_another_option_does_not_steal_top_completion_on_enter() {
    let idle = session("StationaryPointer", 2, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    deliver_skills(
        &mut rt,
        vec![
            skill("wayfinder", "Navigate routes", None),
            skill("wayfinder-plan", "Plan routes", None),
            skill("wayfinder-review", "Review routes", None),
        ],
        None,
    );

    // Measure where the second Skill option stands, then close the list and park
    // the pointer there before typing `$way` again.
    typed(&mut rt, "$way");
    settle(&mut rt);
    let skill_options = completion_option_keys(&rt);
    assert_eq!(skill_options.len(), 3);
    let second_skill = skill_options[1].clone();
    let (second_x, second_y) = rt
        .find(&second_skill)
        .expect("second skill option has geometry");

    for _ in 0.."$way".len() {
        tap(&mut rt, Key::Backspace);
    }
    settle(&mut rt);
    assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());

    // Park the pointer over where the second option will appear, then type `$way`
    // without moving the pointer.
    rt.pointer_move(second_x, second_y);
    settle(&mut rt);

    typed(&mut rt, "$way");
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(skill_options[0].as_str()),
        "stationary pointer over another skill must leave the top skill selected"
    );

    tap(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(
        draft(&rt),
        "$wayfinder ",
        "pressing Enter accepts the top skill rather than the row under a stationary pointer"
    );

    // Same for Slash Commands: park the pointer where the second command stands,
    // clear, then type `/` without moving the pointer.
    for _ in 0..rt.state.composer.text.len() {
        tap(&mut rt, Key::Backspace);
    }
    typed(&mut rt, "/");
    settle(&mut rt);
    let cmd_options = completion_option_keys(&rt);
    assert!(cmd_options.len() >= 2);
    let second_cmd = cmd_options[1].clone();
    let (cmd_x, cmd_y) = rt
        .find(&second_cmd)
        .expect("second command option has geometry");
    tap(&mut rt, Key::Backspace);
    settle(&mut rt);

    rt.pointer_move(cmd_x, cmd_y);
    settle(&mut rt);

    typed(&mut rt, "/");
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(cmd_options[0].as_str()),
        "stationary pointer over another slash command must leave the top command selected"
    );

    // Once the user actually moves the pointer over that row, it selects that row.
    rt.pointer_move(cmd_x + 2.0, cmd_y);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(second_cmd.as_str()),
        "moving the pointer selects the command row under the cursor"
    );
}

#[test]
fn filtering_completion_under_stationary_pointer_resets_to_top_until_pointer_moves() {
    let idle = session("FilterPointer", 2, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    deliver_skills(
        &mut rt,
        vec![
            skill("alpha", "First alphabetically", None),
            skill("beta", "Second alphabetically", None),
            skill("wayfinder", "Navigate routes", None),
            skill("wayfinder-plan", "Plan routes", None),
        ],
        None,
    );

    // Open `$` and actively move the pointer onto the second row (`$beta`).
    typed(&mut rt, "$");
    settle(&mut rt);
    let initial_options = completion_option_keys(&rt);
    assert_eq!(initial_options.len(), 4);
    let (row1_x, row1_y) = rt
        .find(&initial_options[1])
        .expect("second option has geometry");
    rt.pointer_move(row1_x, row1_y);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(initial_options[1].as_str()),
        "moving pointer selects the hovered skill"
    );

    // Now type `way` without moving the pointer. The list narrows to 2 options
    // (`$wayfinder` and `$wayfinder-plan`); the second row sits where the
    // stationary cursor already rests, yet `$wayfinder` must stay selected.
    typed(&mut rt, "way");
    settle(&mut rt);
    let filtered = completion_option_keys(&rt);
    assert_eq!(
        filtered,
        vec![
            skill_row_key(&SkillId::new("skill:wayfinder")),
            skill_row_key(&SkillId::new("skill:wayfinder-plan")),
        ]
    );
    let (second_x, second_y) = rt
        .find(&filtered[1])
        .expect("second filtered option has geometry");
    // Ensure the stationary pointer really sits inside the second filtered row
    // if the list height stayed anchored at the bottom; otherwise park over it
    // directly before typing the final character `f`.
    rt.pointer_move(second_x, second_y);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(filtered[1].as_str()),
        "moving pointer onto second filtered option selects it"
    );

    // Refine `$way` -> `$wayf` while the pointer stays stationary on row 1.
    typed(&mut rt, "f");
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(filtered[0].as_str()),
        "refining query resets selection to the top match despite stationary pointer on row 1"
    );

    // Moving the pointer within row 1 now selects row 1.
    rt.pointer_move(second_x + 2.0, second_y);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(filtered[1].as_str()),
        "moving the pointer selects the row under the cursor"
    );

    tap(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(draft(&rt), "$wayfinder-plan ");
}

#[test]
fn short_window_keyboard_navigation_reveals_selection_while_pointer_move_does_not_scroll() {
    let idle = session("ShortScroll", 3, false);
    let (mut rt, _, _) = open_session(&idle, Platform::Mac);
    // Size the window so the completion listbox is shorter than 10 rows and clips a row at the edge.
    rt.set_viewport((1280.0, 265.0), 2.0);
    settle(&mut rt);

    typed(&mut rt, "/");
    settle(&mut rt);
    let options = completion_option_keys(&rt);
    let list_rect = rect(&rt, COMPLETION_LIST_KEY);

    // Up wraps to the last option and reveals it inside the listbox viewport.
    tap(&mut rt, Key::Up);
    settle(&mut rt);
    let last_key = last_command(Platform::Mac);
    assert_eq!(active_descendant(&rt).as_deref(), Some(last_key.as_str()));
    let last_el = element(&rt, &last_key);
    assert!(
        last_el.visible[3] > 0.0,
        "wrapped last option must be scrolled into view: visible={:?} list={list_rect:?}",
        last_el.visible
    );

    // Stepping Down wraps back to the first option and reveals it.
    tap(&mut rt, Key::Down);
    settle(&mut rt);
    assert_eq!(active_descendant(&rt).as_deref(), Some(options[0].as_str()));

    // Find a mounted row that is partly clipped by the listbox viewport and
    // verify moving the pointer onto its visible portion selects it without
    // shifting its rect.
    let row = rt
        .elements()
        .into_iter()
        .find(|el| {
            !el.exiting
                && el.role == "option"
                && el
                    .key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("composer-completion-cmd-"))
                && el.visible[3] > 1.0
                && el.visible[3] + 0.5 < el.rect[3]
        })
        .expect("short viewport clips at least one visible option row");
    let row_key = row.key.clone().expect("clipped option key");
    let before = row.rect;
    let px = row.visible[0] + 10.0;
    let py = row.visible[1] + (row.visible[3] * 0.5);
    rt.pointer_move(px, py);
    settle(&mut rt);
    assert_eq!(
        active_descendant(&rt).as_deref(),
        Some(row_key.as_str()),
        "pointer move selects the partly-clipped row"
    );
    let after = element(&rt, &row_key).rect;
    assert_eq!(
        before, after,
        "moving the pointer over a partly-clipped row must not auto-scroll it"
    );
}

#[test]
fn reference_suggestions_require_explicit_selection_and_enter_can_still_send_shorthand() {
    use shaman_client_model::pull_request_work::{WorkAnswer, WorkRequest};

    for choice in ["send", "down", "tab", "click", "escape"] {
        let mut idle = session("Reference suggestions", 1, false);
        let workspace = fixtures::workspace();
        let repo = fixtures::in_a_repository(&workspace, &workspace, "main");
        idle.session.workspace = repo.workspace;
        idle.session.checkout = repo.checkout;
        let (mut rt, mut replies, _) = open_session(&idle, Platform::Mac);
        let query = if choice == "send" { "#128" } else { "#" };
        typed(&mut rt, &format!("Compare {query}"));
        let ask = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::Work(ask))
                    if matches!(&ask.request, WorkRequest::References(request) if request.token == query) =>
                {
                    Some(ask)
                }
                _ => None,
            })
            .expect("look up references in this workspace");
        let world =
            fixtures::pr::World::new(shaman_protocol::SessionTimestamp(crate::testing::NOW));
        hand(
            &mut rt,
            RuntimeEvent::Work(Box::new(WorkAnswer {
                id: ask.id,
                result: world.answer(&ask).unwrap(),
            })),
        );
        settle(&mut rt);
        let keys = completion_option_keys(&rt);
        assert_eq!(keys.len(), if query == "#128" { 1 } else { 2 });
        assert_eq!(active_descendant(&rt), Some(keys[0].clone()));
        assert!(element(&rt, &keys[0]).label.unwrap().contains("Issue #128"));
        match choice {
            "down" => {
                tap(&mut rt, Key::Down);
                tap(&mut rt, Key::Enter);
            }
            "tab" => tap(&mut rt, Key::Tab),
            "click" => press(&mut rt, &keys[1]),
            "escape" => {
                tap(&mut rt, Key::Escape);
                typed(&mut rt, "128");
                assert!(find(&rt, COMPLETION_PANEL_KEY).is_none());
            }
            _ => {}
        }
        tap(&mut rt, Key::Enter);
        let requests = admitted(&mut replies);
        let prompt = &requests[0].prompt;
        match choice {
            "send" | "escape" => {
                assert!(prompt.references.is_empty());
                assert_eq!(prompt.text, "Compare #128");
            }
            _ => {
                assert_eq!(prompt.references.len(), 1);
                assert_eq!(
                    prompt.references[0].target.pull_request_ref().is_some(),
                    choice != "tab"
                );
                assert_eq!(
                    prompt.text,
                    if choice == "tab" {
                        "Compare #128 "
                    } else {
                        "Compare #142 "
                    }
                );
            }
        }
    }
}

#[test]
fn model_mention_from_a_late_catalog_is_atomic_and_stays_plain_in_the_prompt() {
    let (mut rt, mut replies, _) = open_session(&session("Mentions", 1, false), Platform::Mac);
    typed(&mut rt, "Ask &claude/son");
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: Origin::Local,
            event: shaman_client_model::events::ManagedEvent::ModelCatalog(
                fixtures::sample_model_catalog(),
            ),
        },
    );
    settle(&mut rt);
    let rows = completion_option_keys(&rt);
    assert_eq!(rows.len(), 1);
    let icon = shaman_icons::provider_glyph("claude").unwrap();
    assert!(text_of(&rt, &rows[0]).starts_with(icon));
    tap(&mut rt, Key::Tab);
    assert_eq!(draft(&rt), "Ask model:claude/claude-sonnet-4-6 ");
    assert!(admitted(&mut replies).is_empty());
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|w, _| w.composer.set_selection(4, w.composer.text.len() - 1));
    rt.frame(0.0);
    send_key(&mut rt, Key::Command('c'), CMD);
    assert_eq!(
        clipboard.content().unwrap().text(),
        "model:claude/claude-sonnet-4-6"
    );
    rt.update(|w, _| w.composer.set_caret(w.composer.text.len()));
    rt.frame(0.0);
    tap(&mut rt, Key::Backspace);
    tap(&mut rt, Key::Left);
    assert_eq!(rt.state.composer.focus, 4);
    tap(&mut rt, Key::Right);
    tap(&mut rt, Key::Backspace);
    assert_eq!(draft(&rt), "Ask ");
    typed(&mut rt, "model:other/org/opus, `model:a/b`");
    {
        let mut pills = rt.state.composer.pills();
        assert_eq!(pills.next().map(|(span, _)| span), Some(4..24));
        assert!(pills.next().is_none());
    }
    tap(&mut rt, Key::Enter);
    let sent = admitted(&mut replies);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].prompt.text, "Ask model:other/org/opus, `model:a/b`");
    assert!(sent[0].prompt.skill_invocations.is_empty());
}

#[test]
fn model_mentions_in_replies_mark_prose_but_leave_code_alone() {
    let mut rt = opened().rt;
    crate::testing::pose(&mut rt, "composer-model-mentions");
    settle(&mut rt);
    assert!(!completion_option_keys(&rt).is_empty());
    assert_eq!(rt.state.composer.pills().count(), 1);
    let glyph = shaman_icons::provider_glyph("codex").unwrap();
    let label = format!("{glyph} Codex · GPT-5.4");
    assert_eq!(
        text_of(&rt, "composer"),
        format!("Compare {label} with &claude")
    );
    let marks = rt
        .elements()
        .into_iter()
        .filter(|el| !el.exiting && el.role == "mark")
        .collect::<Vec<_>>();
    assert_eq!(marks.len(), 1);
    // Rune isolates the direction of the model name in Markdown.
    assert_eq!(
        marks[0]
            .text
            .as_deref()
            .unwrap()
            .replace(['\u{2066}', '\u{2069}'], ""),
        label
    );
}

#[test]
fn model_mention_dismissal_leaves_shorthand_literal_and_click_inserts_only_one_reference() {
    let (mut rt, mut replies, _) = open_session(&session("Mentions", 1, false), Platform::Mac);
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: Origin::Local,
            event: shaman_client_model::events::ManagedEvent::ModelCatalog(
                fixtures::sample_model_catalog(),
            ),
        },
    );
    typed(&mut rt, "Use &cla");
    assert!(!completion_option_keys(&rt).is_empty());
    tap(&mut rt, Key::Escape);
    typed(&mut rt, "ude");
    assert!(completion_option_keys(&rt).is_empty());
    typed(&mut rt, " or &sonnet");
    settle(&mut rt);
    let keys = completion_option_keys(&rt);
    assert_eq!(keys.len(), 1);
    press(&mut rt, &keys[0]);
    assert_eq!(draft(&rt), "Use &claude or model:claude/claude-sonnet-4-6 ");
    assert!(element(&rt, "composer").focused);
    assert!(admitted(&mut replies).is_empty());
}

#[test]
fn remote_commands_open_local_controls_without_sending_a_prompt() {
    for (slash, command) in [
        ("/connect", SemanticCommandId::ConnectOpen),
        ("/peers", SemanticCommandId::PeersOpen),
    ] {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Mac);
        typed(&mut rt, slash);
        assert!(completion_option_keys(&rt).contains(&command_row_key(command)));
        tap(&mut rt, Key::Enter);
        assert!(draft(&rt).is_empty());
        if command == SemanticCommandId::ConnectOpen {
            assert!(rt.state.choosing_machine_in_the_sidebar());
        } else {
            assert!(rt.state.settings.is_open());
            assert_eq!(
                rt.state.settings.group,
                shaman_protocol::settings::SettingGroup::RemoteAccess
            );
        }
        let asks = asked(&mut replies);
        if command == SemanticCommandId::ConnectOpen {
            assert!(asks.is_empty(), "{asks:?}");
        } else {
            assert!(
                matches!(
                    asks.as_slice(),
                    [Ask::Own(
                        crate::run::OwnRequest::ReadPassiveServingDiagnostics { .. }
                    )]
                ),
                "{asks:?}"
            );
        }
    }
}

#[test]
fn inline_invites_are_discarded_before_dispatch_and_recall() {
    let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Mac);
    typed(&mut rt, "/pair malformed-private-value");
    tap(&mut rt, Key::Enter);
    assert!(draft(&rt).is_empty());
    assert!(text_of(&rt, "invite-error").contains("Paste again"));
    tap(&mut rt, Key::Escape);
    assert!(rt.state.model.invite_review().is_none());
    tap(&mut rt, Key::Up);
    assert!(!draft(&rt).contains("malformed-private-value"));
    assert!(asked(&mut replies).is_empty());
}

#[test]
fn managing_access_keeps_the_selected_draft_and_its_private_bindings() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let (mut rt, _replies, _) = open_session(&session("Writing", 2, false), platform);
        typed(&mut rt, "unsent ");
        let key = rt.state.model.draft_in_view();
        rt.update(|w, _| {
            let current = w.model.draft_in_view();
            let draft = w.model.drafts_mut().draft_mut(current);
            let at = draft
                .insert_skill(7..7, &skill("review", "Review changes", Some("repo")))
                .unwrap();
            let at = draft.insert_paste(at..at, &"line\n".repeat(200)).unwrap();
            draft
                .insert_attachment(at..at, shaman_protocol::AttachmentId::of_bytes(b"image"))
                .unwrap();
            w.show_draft();
            w.composer.set_selection(0, 6);
        });
        let before = rt.state.model.drafts().get(&key).unwrap();
        let bindings = before.bindings().clone();
        let expanded = before.expanded_text();
        rt.update(|w, tx| {
            assert!(w.run_command(SemanticCommandId::RemoteAccessOpen, tx));
        });
        rt.frame(0.0);
        assert!(rt.state.settings.is_open());
        tap(&mut rt, Key::Escape);
        assert!(!rt.state.settings.is_open());
        let after = rt.state.model.drafts().get(&key).unwrap();
        assert_eq!(after.bindings(), &bindings);
        assert_eq!(after.expanded_text(), expanded);
        assert_eq!(rt.state.composer.selected(), "unsent");
    }
}

#[test]
fn offline_invite_scenes_copy_only_the_pin_and_dismiss() {
    let (mut rt, _, recorded) = open_session(&session("Studio", 1, false), Platform::Windows);
    let memory = rune::clipboard::memory();
    rt.use_clipboard(&memory);
    crate::testing::pose(&mut rt, "invite-entry");
    assert!(find(&rt, "invite-retry").is_some());
    assert!(find(&rt, "invite-error").is_none());
    tap(&mut rt, Key::Escape);
    crate::testing::pose(&mut rt, "invite-error");
    assert!(text_of(&rt, "invite-error").contains("Paste again"));
    crate::testing::press(&mut rt, "invite-retry");
    rt.paste(crate::invite::example());
    settle(&mut rt);
    assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
    tap(&mut rt, Key::Escape);
    crate::testing::pose(&mut rt, "invite-review");
    assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
    crate::testing::press(&mut rt, "invite-connect.fingerprint.copy-0");
    assert_eq!(recorded.copied.borrow().last(), Some(&"42".repeat(32)));
    crate::testing::press(&mut rt, "invite-connect.address.move-down-0");
    assert!(text_of(&rt, "invite-way-0").contains("relay.example.org"));
    press(&mut rt, "invite-connect.address.restore-0");
    assert!(text_of(&rt, "invite-way-0").contains("10.1.2.3:7777"));
    tap(&mut rt, Key::Escape);
    assert!(rt.state.model.invite_review().is_none());
}
#[test]
fn pairing_recovery_distinguishes_unknown_delivery_from_a_failed_save() {
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-uncertain");
        assert!(text_of(&rt, "invite-result").contains("fresh invite"));
        assert!(!rt.state.model.pairing().needs_save());
        let close = find(&rt, "invite-connect.close-0").unwrap();
        assert_eq!(close.role, "button");
        assert_eq!(close.label.as_deref(), Some("Close"));
        crate::testing::pose(&mut rt, "invite-retry-saving");
        assert!(text_of(&rt, "invite-save-warning").contains("restarting"));
        for (key, label) in [
            ("invite-connect.confirm-0", "Retry saving"),
            ("invite-connect.close-0", "Close"),
        ] {
            let control = find(&rt, key).unwrap();
            assert_eq!(control.role, "button");
            assert_eq!(control.label.as_deref(), Some(label));
        }
        press(&mut rt, "invite-connect.confirm-0");
        assert!(rt.state.model.pairing().busy());
    }
}

#[test]
fn pairing_success_offers_an_explicit_switch_or_done() {
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-offer-available");
        let origin = rt.state.model.landing_origin().clone();
        let session_key = rt.state.model.draft_in_view();
        rt.update(|w, _| {
            let key = w.model.draft_in_view();
            w.model
                .drafts_mut()
                .draft_mut(key)
                .replace(0..0, "Unsent work");
            w.show_draft();
        });
        rt.frame(0.);
        let before = draft(&rt);
        assert!(before.contains("Unsent work"));
        press(&mut rt, "invite-connect.pair-back.act-0");
        assert!(rt.state.model.offer_selected());
        rt.update(|w, _| {
            let command = w.model.pair_draft().unwrap();
            w.model.show_pairing_progress();
            let remote =
                fixtures::granting("studio", shaman_protocol::PeerGrantPreset::Observe.grant());
            w.model.finish_pairing(
                command.reference(),
                Ok(&shaman_protocol::InviteCompletion::Saved(remote)),
            );
        });
        rt.frame(0.0);
        for (key, label) in [
            ("invite-landing.move-0", "Begin on studio"),
            ("invite-connect.close-0", "Done"),
        ] {
            let control = find(&rt, key).unwrap();
            assert_eq!(control.role, "button");
            assert_eq!(control.label.as_deref(), Some(label));
        }
        assert!(text_of(&rt, "invite-result-detail-0").contains("Waiting for an answer"));
        press(&mut rt, "invite-connect.close-0");
        assert_eq!(draft(&rt), before);
        assert_eq!(rt.state.model.draft_in_view(), session_key);
        assert_eq!(rt.state.model.landing_origin(), &origin);
        assert!(rt.state.model.invite_review().is_none());
    }
}
#[test]
fn verified_offer_starts_unchecked_and_clears_on_setup() {
    use shaman_client_model::{entrance::ClientEvent, events::ManagedEvent};
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-offer-available");
        let key = "invite-connect.pair-back.act-0";
        let control = find(&rt, key).unwrap();
        assert_eq!(control.role, "checkbox");
        assert!(control.label.unwrap().starts_with("Offer to let "));
        assert!(!rt.state.model.offer_selected());
        press(&mut rt, key);
        assert!(rt.state.model.offer_selected());
        rt.update(|window, _| {
            let _ = window.model.apply(ClientEvent::Lifecycle {
                event: Box::new(ManagedEvent::ServingListener(
                    shaman_protocol::ListenerState::Off,
                    false,
                )),
                moment: std::time::Instant::now(),
            });
        });
        rt.frame(0.);
        assert!(find(&rt, "invite-offer-changed").is_some());
        assert!(find(&rt, "invite-connect.confirm-0").is_none());
        let setup = find(&rt, "invite-serve.open-0").unwrap();
        assert_eq!(setup.role, "button");
        assert_eq!(setup.label.as_deref(), Some("Review serving"));
        press(&mut rt, "invite-serve.open-0");
        assert!(rt.state.settings.is_open());
        tap(&mut rt, Key::Escape);
        assert!(find(&rt, "invite-connect.confirm-0").is_some());
        assert!(!rt.state.model.offer_selected());
        assert!(rt.state.model.verified_invite().is_some());
    }
}
#[test]
fn wsl_offer_remedy_is_only_available_on_windows() {
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-offer-no-way");
        let key = "invite-wsl.open-0";
        if platform == Platform::Windows {
            let control = element(&rt, key);
            assert_eq!(control.role, "button");
            assert_eq!(control.label.as_deref(), Some("Review WSL setup"));
            press(&mut rt, key);
            assert!(rt.state.model.wsl().is_open());
            tap(&mut rt, Key::Escape);
            assert!(find(&rt, "invite-dialog").is_some());
        } else {
            assert!(find(&rt, key).is_none());
        }
    }
}
#[test]
fn offer_remedies_return_to_review_and_disconnect_clears_setup() {
    for platform in Platform::ALL {
        for (key, label) in [
            ("invite-settings.row.open-0", "Review listener"),
            ("invite-relay.open-0", "Review relay login and serving"),
        ] {
            let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
            crate::testing::pose(&mut rt, "invite-offer-no-way");
            let control = element(&rt, key);
            assert_eq!(control.role, "button");
            assert_eq!(control.label.as_deref(), Some(label));
            press(&mut rt, key);
            assert!(rt.state.settings.is_open());
            tap(&mut rt, Key::Escape);
            assert!(find(&rt, "invite-dialog").is_some());
            assert!(rt.state.model.verified_invite().is_some());
            assert!(!rt.state.model.offer_selected());
            press(&mut rt, key);
            assert!(rt.state.offer_setup);
            rt.update(|w, _| w.end_run());
            assert!(!rt.state.offer_setup);
            crate::testing::pose(&mut rt, "invite-verified");
            assert!(find(&rt, "invite-dialog").is_some());
        }
    }
}
#[test]
fn offer_scenes_explain_limits_and_separate_the_two_outcomes() {
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-offer-overflow");
        assert!(text_of(&rt, "invite-no-way").contains("You can still pair one way."));
        assert!(find(&rt, "invite-relay.open-0").is_none());
        crate::testing::pose(&mut rt, "invite-offer-changed");
        assert!(find(&rt, "invite-offer-changed").is_some());
        crate::testing::pose(&mut rt, "invite-offer-existing");
        assert!(find(&rt, "invite-connect.pair-back.act-0").is_none());
        assert!(find(&rt, "invite-offer-terms").is_none());
        assert!(
            !rt.state
                .model
                .verification_lines("studio")
                .join(" ")
                .contains("unchecked")
        );
        crate::testing::pose(&mut rt, "invite-offer-waiting");
        for (key, words) in [
            ("invite-result", "Paired with studio"),
            ("invite-result-detail-0", "Waiting for an answer"),
        ] {
            let node = element(&rt, key);
            assert_eq!(node.role, "text");
            assert!(node.label.unwrap().contains(words));
        }
    }
}
#[test]
fn verifying_an_invite_only_reviews_access() {
    for platform in Platform::ALL {
        let (mut rt, _, _) = open_session(&session("Studio", 1, false), platform);
        for (scene, words) in [
            ("invite-verifying", "Verifying"),
            ("invite-refused", "does not match"),
            ("invite-replacement", "Verified against this invite"),
            ("invite-verified", "Verified against this invite"),
        ] {
            crate::testing::pose(&mut rt, scene);
            assert_eq!(rt.state.platform, platform);
            assert!(text_of(&rt, "invite-access-0").contains(words));
            assert_eq!(
                rt.state.model.pair_label(),
                match scene {
                    "invite-verified" => Some("Pair"),
                    "invite-replacement" => Some("Pair again"),
                    _ => None,
                }
            );
            if let Some(label) = rt.state.model.pair_label() {
                let button = find(&rt, "invite-connect.confirm-0").unwrap();
                assert_eq!(button.role, "button");
                assert_eq!(button.label.as_deref(), Some(label));
            }
            if scene == "invite-replacement" {
                assert!(text_of(&rt, "invite-access-2").contains("Paused"));
                assert!(text_of(&rt, "invite-access-4").contains("replaces all access"));
                assert!(text_of(&rt, "invite-access-6").contains("Removed"));
            }
            if scene == "invite-verified" {
                assert!(text_of(&rt, "invite-access-3").contains("Automation limit"));
                assert!(text_of(&rt, "invite-way-0").contains("10.1.2.3"));
            }
            if scene == "invite-refused" {
                assert!(text_of(&rt, "invite-access-1").contains(&"42".repeat(32)));
                press(&mut rt, "invite-connect.confirm-0");
                assert!(rt.state.model.verification_open());
                assert!(rt.state.model.verification_error().is_none());
                crate::testing::pose(&mut rt, scene);
                press(&mut rt, "invite-pair.open-0");
                assert!(matches!(
                    rt.state.model.invite_review(),
                    Some(shaman_client_model::invite::Review::Entry)
                ));
                continue;
            }
            press(&mut rt, "invite-connect.review.back-0");
            assert!(rt.state.model.invite_review().is_some());
            assert!(!rt.state.model.verification_open());
        }
    }
}
#[test]
fn invite_pastes_preserve_work_and_make_no_requests() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
        let memory = rune::clipboard::memory();
        rt.use_clipboard(&memory);
        typed(&mut rt, "unsent");
        for input in [
            crate::invite::example(),
            format!("/pair {}{}", crate::invite::example(), " ".repeat(32768)),
            "/pair shaman-v3-secret".into(),
        ] {
            rt.paste(&input);
            settle(&mut rt);
            if input.len() > 32768 {
                assert!(text_of(&rt, "invite-error").contains("32 KiB"))
            } else if input.ends_with("secret") {
                assert!(text_of(&rt, "invite-error").contains("Update Shaman"))
            } else {
                assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
            }
            tap(&mut rt, Key::Escape);
            assert_eq!(draft(&rt), "unsent");
            assert!(asked(&mut replies).is_empty());
        }
    }
}

#[test]
fn invite_review_uses_the_matching_name_and_validates_edits_locally() {
    use crate::testing::{land, server};
    use shaman_client_model::events::ManagedEvent;
    use shaman_protocol::{PeerGrantPreset, RemoteStatus};
    let (mut rt, mut replies, _) = open_session(&session("Draft", 1, false), Platform::Windows);
    let pin = "42".repeat(32);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![
            fixtures::remote("study", &pin, RemoteStatus::Available),
            fixtures::remote("desk", "another", RemoteStatus::Available),
        ])),
    );
    land(
        &mut rt,
        server(ManagedEvent::Peers(vec![fixtures::peer(
            "office",
            &pin,
            PeerGrantPreset::Observe.grant(),
        )])),
    );
    settle(&mut rt);
    asked(&mut replies);
    let memory = rune::clipboard::memory();
    rt.use_clipboard(&memory);
    rt.paste(crate::invite::example());
    settle(&mut rt);
    assert_eq!(rt.state.invite_field.text, "study");
    assert_eq!(text_of(&rt, "invite-detail-1"), "Possible match: study");
    assert!(text_of(&rt, "invite-detail-2").contains("paired peer"));
    assert!(rt.state.model.invite_name_error().is_none());
    press(&mut rt, "invite-name");
    for value in ["everywhere", "", " studio", "studio ", "desk", "my study"] {
        rt.update(|w, _| w.invite_field.set_selection(0, w.invite_field.text.len()));
        if value.is_empty() {
            tap(&mut rt, Key::Backspace);
        } else {
            typed(&mut rt, value);
        }
        assert_eq!(rt.state.invite_field.text, value);
        assert_eq!(
            rt.state.model.invite_name_error().is_none(),
            value == "my study",
            "{value:?}"
        );
    }
    assert!(asked(&mut replies).is_empty());
}

#[test]
fn a_long_invite_keeps_the_last_way_in_the_scrollable_review() {
    use shaman_protocol::Way;
    let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Linux);
    let memory = rune::clipboard::memory();
    rt.use_clipboard(&memory);
    let invite = crate::invite::example_with_ways(
        (1..=64)
            .map(|n| Way::Direct(format!("10.1.2.{n}:7777").parse().unwrap()))
            .collect(),
    );
    rt.paste(invite);
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_into_view_in("invite-body", "invite-way-63"));
    settle(&mut rt);
    assert_eq!(text_of(&rt, "invite-way-63"), "64. 10.1.2.64:7777");
    assert!(asked(&mut replies).is_empty());
}

#[test]
fn serve_opens_local_settings_without_issuing_an_invite() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _) = open_session(&session("Studio", 1, false), platform);
        typed(&mut rt, "/serve");
        tap(&mut rt, Key::Enter);
        settle(&mut rt);
        assert!(find(&rt, &crate::settings::row_key("serving.enabled")).is_some());
        assert!(rt.state.model.invite_ways().is_none());
        assert!(!rt.state.model.issuance().pending());
    }
}

#[test]
fn pairing_searches_once_and_late_reports_leave_paste_alone() {
    use shaman_client_model::discovery::Answer;
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
        rt.use_clipboard(&rune::clipboard::memory());
        typed(&mut rt, "/pair");
        tap(&mut rt, Key::Enter);
        let asks = asked(&mut replies);
        let [Ask::Runtime(RuntimeRequest::Discover(request))] = asks.as_slice() else {
            panic!("{asks:?}")
        };
        assert!(find(&rt, "invite-retry").is_some());
        crate::testing::hand(&mut rt, RuntimeEvent::Discovery(*request, Answer::Offline));
        rt.paste(crate::invite::example());
        settle(&mut rt);
        assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
        tap(&mut rt, Key::Escape);
        crate::testing::hand(&mut rt, RuntimeEvent::Discovery(*request, Answer::Offline));
        assert!(rt.state.model.discovery.request().is_none());
        assert!(asked(&mut replies).is_empty());
    }
}

#[test]
fn discovery_scenes_keep_missing_selection_separate_from_a_namesake() {
    let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Windows);
    crate::testing::pose(&mut rt, "invite-discovery");
    let pin = "42".repeat(32);
    assert!(text_of(&rt, &format!("candidate-details-{pin}")).contains(&pin));
    assert!(find(&rt, "invite-retry").is_some());
    crate::testing::pose(&mut rt, "invite-missing");
    assert!(text_of(&rt, "discovery-missing").contains("No longer listed"));
    assert!(text_of(&rt, &format!("candidate-details-{pin}")).contains(&pin));
    // Posing a working session also asks for its ordinary session data.
    let _ = asked(&mut replies);
    let other = "43".repeat(32);
    press(&mut rt, &format!("candidate-select-{other}"));
    assert!(text_of(&rt, &format!("candidate-details-{other}")).contains(&other));
    assert!(find(&rt, "discovery-missing").is_none());
    assert!(asked(&mut replies).is_empty());
}

mod discovery {
    use super::*;
    use shaman_client_model::discovery::{Answer, ConnectRequest, LoginSnapshot};
    use shaman_protocol::{RelayMachine, RelayMachines, RelayMachinesAnswer};
    const HOME: &str = "https://home.example";
    const OFFICE: &str = "https://office.example";

    fn start(
        rt: &mut Runtime<Window>,
        replies: &mut Replies,
        addresses: &[&str],
    ) -> ConnectRequest {
        rt.update(|w, tx| w.run_menu_command(SemanticCommandId::PairOpen, tx));
        settle(rt);
        let asks = asked(replies);
        let [Ask::Runtime(RuntimeRequest::Discover(id))] = asks.as_slice() else {
            panic!("{asks:?}")
        };
        hand(
            rt,
            RuntimeEvent::Discovery(
                *id,
                Answer::Listing(LoginSnapshot::logged_in(
                    addresses.iter().map(|s| s.to_string()).collect(),
                )),
            ),
        );
        settle(rt);
        let calls = asked(replies);
        assert_eq!(calls.len(), addresses.len());
        for (call, address) in calls.iter().zip(addresses) {
            assert!(
                matches!(call,Ask::Runtime(RuntimeRequest::SearchRelay(ticket,a)) if ticket==id && a==address)
            );
        }
        *id
    }
    fn report(
        rt: &mut Runtime<Window>,
        id: ConnectRequest,
        address: &str,
        answer: RelayMachinesAnswer,
    ) {
        hand(
            rt,
            RuntimeEvent::Discovery(
                id,
                Answer::Report(RelayMachines {
                    address: address.into(),
                    answer,
                }),
            ),
        );
        settle(rt);
    }
    fn listed(pin: &str, name: &str) -> RelayMachinesAnswer {
        RelayMachinesAnswer::Listed {
            cut_short: false,
            machines: vec![RelayMachine {
                fingerprint: pin.into(),
                hostname: name.into(),
                waiting: true,
                remote: None,
            }],
        }
    }
    #[test]
    fn a_late_timeout_cannot_disturb_paste_or_preview() {
        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
            rt.use_clipboard(&rune::clipboard::memory());
            let id = start(&mut rt, &mut replies, &[HOME, OFFICE, "slow"]);
            let pin = "42".repeat(32);
            report(&mut rt, id, OFFICE, listed(&pin, "office"));
            report(&mut rt, id, HOME, listed(&pin, "home"));
            assert_eq!(rt.state.model.discovery.machines().count(), 1);
            assert_eq!(text_of(&rt, &format!("candidate-select-{pin}")), "home");
            assert!(element(&rt, "invite-retry").focused);
            rt.paste(crate::invite::example());
            settle(&mut rt);
            report(
                &mut rt,
                id,
                "slow",
                RelayMachinesAnswer::Unreachable {
                    message: "timeout".into(),
                },
            );
            assert_eq!(text_of(&rt, "invite-pin"), pin);
            assert!(asked(&mut replies).is_empty());
        }
    }
    #[test]
    fn empty_search_and_paste_error_keep_the_pairing_heading_until_disconnect() {
        let (mut rt, mut replies, _) =
            open_session(&session("Studio", 1, false), Platform::Windows);
        rt.use_clipboard(&rune::clipboard::memory());
        start(&mut rt, &mut replies, &[]);
        assert!(find(&rt, "invite-connect.look-again-0").is_none());
        assert!(find(&rt, "invite-relay.open-0").is_some());
        rt.paste("bad invite");
        settle(&mut rt);
        assert_eq!(text_of(&rt, "invite-title"), "Pair with a machine");
        hand(
            &mut rt,
            RuntimeEvent::Lifecycle(shaman_managed_client::ManagedEvent::Recovering(
                shaman_managed_client::RecoveryStatus {
                    attempt: 1,
                    retry_in: std::time::Duration::from_millis(5),
                    unreachable: None,
                },
            )),
        );
        settle(&mut rt);
        assert!(rt.state.model.discovery.request().is_none());
        assert!(rt.state.model.invite_review().is_none());
        assert!(find(&rt, "invite-retry").is_none());
    }
    #[test]
    fn manage_uses_the_matching_saved_record() {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Mac);
        let pin = "42".repeat(32);
        rt.update(|w, _| {
            fixtures::remotes(
                w,
                vec![
                    fixtures::remote(
                        "other",
                        &"ab".repeat(32),
                        shaman_protocol::RemoteStatus::Available,
                    ),
                    fixtures::remote(
                        "saved",
                        &"42".repeat(32),
                        shaman_protocol::RemoteStatus::Available,
                    ),
                ],
            )
        });
        settle(&mut rt);
        let _ = asked(&mut replies);
        let id = start(&mut rt, &mut replies, &[HOME]);
        report(&mut rt, id, HOME, listed(&pin, "alias"));
        press(&mut rt, &format!("candidate-select-{pin}"));
        assert!(
            text_of(&rt, &format!("candidate-details-{pin}"))
                .contains("You can access this machine")
        );
        rt.update(|_, tx| tx.scroll_into_view_in("invite-body", "invite-remote-access.open-0"));
        settle(&mut rt);
        press(&mut rt, "invite-remote-access.open-0");
        settle(&mut rt);
        assert!(rt.state.settings.is_open());
        assert!(rt.state.model.invite_review().is_none());
        assert!(element(&rt, &crate::settings::peers::part_key(&pin, "manage")).focused);
    }

    #[test]
    fn only_the_selected_fingerprint_restores_the_last_report() {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Linux);
        let id = start(&mut rt, &mut replies, &[HOME]);
        let pin = "42".repeat(32);
        let other = "43".repeat(32);
        report(&mut rt, id, HOME, listed(&pin, "studio"));
        let row = format!("candidate-select-{pin}");
        press(&mut rt, &row);
        for replacement in [&other, &pin] {
            press(&mut rt, "invite-connect.look-again-0");
            let asks = asked(&mut replies);
            let [Ask::Runtime(RuntimeRequest::Discover(ticket))] = asks.as_slice() else {
                panic!("{asks:?}")
            };
            assert!(text_of(&rt, &format!("discovery-relay-{HOME}")).contains("Refreshing"));
            hand(
                &mut rt,
                RuntimeEvent::Discovery(
                    *ticket,
                    Answer::Listing(LoginSnapshot::logged_in(vec![HOME.into()])),
                ),
            );
            let _ = asked(&mut replies);
            report(&mut rt, *ticket, HOME, listed(replacement, "studio"));
            assert_eq!(
                find(&rt, "discovery-missing").is_some(),
                replacement != &pin
            );
            let details = text_of(&rt, &format!("candidate-details-{pin}"));
            assert!(details.contains("studio") && details.contains(HOME));
        }
        let list = shaman_protocol::RelayListing {
            instance: Default::default(),
            revision: 1,
            relays: vec![shaman_protocol::Relay {
                address: HOME.into(),
                state: shaman_protocol::RelayState::LoggedIn,
                account: Some(shaman_protocol::RelayAccount {
                    provider: "git".into(),
                    username: "new".into(),
                }),
                login: None,
                serve_through: false,
                unreachable: None,
                pinned_in: None,
                login_needed_notice: None,
            }],
        };
        hand(
            &mut rt,
            RuntimeEvent::Lifecycle(shaman_managed_client::ManagedEvent::Relays(list)),
        );
        settle(&mut rt);
        assert!(find(&rt, "discovery-missing").is_some());
        let calls = asked(&mut replies);
        let [Ask::Runtime(RuntimeRequest::SearchRelay(ticket, address))] = calls.as_slice() else {
            panic!("{calls:?}")
        };
        assert_eq!(address, HOME);
        report(
            &mut rt,
            *ticket,
            HOME,
            RelayMachinesAnswer::Unreachable {
                message: "timeout".into(),
            },
        );
        assert!(text_of(&rt, &format!("discovery-relay-{HOME}")).contains("Couldn’t search"));
    }

    #[test]
    fn namesakes_remain_distinct_beside_relays_with_no_candidates() {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), Platform::Linux);
        let id = start(
            &mut rt,
            &mut replies,
            &[HOME, OFFICE, "empty", "older", "expired"],
        );
        let first = "42".repeat(32);
        let second = "43".repeat(32);
        report(&mut rt, id, OFFICE, listed(&second, "studio"));
        report(&mut rt, id, HOME, listed(&first, "studio"));
        report(
            &mut rt,
            id,
            "empty",
            RelayMachinesAnswer::Listed {
                machines: vec![],
                cut_short: false,
            },
        );
        report(&mut rt, id, "older", RelayMachinesAnswer::NotListed);
        report(&mut rt, id, "expired", RelayMachinesAnswer::LoginNeeded);
        for (address, expected) in [
            (HOME, "Unverified"),
            ("empty", "No other machines"),
            ("older", "doesn’t support discovery"),
            ("expired", "Log in to search"),
        ] {
            assert!(text_of(&rt, &format!("discovery-relay-{address}")).contains(expected));
        }
        for pin in [first, second] {
            let key = format!("candidate-select-{pin}");
            rt.update(move |_, tx| tx.scroll_into_view_in("invite-body", &key));
            settle(&mut rt);
            let label = text_of(&rt, &format!("candidate-select-{pin}"));
            assert!(
                label.contains("studio") && label.contains(&pin[..2]),
                "{label}"
            );
        }
        assert!(asked(&mut replies).is_empty());
    }
}

#[test]
fn selected_machine_paste_needs_retargeting_and_login_needs_consent() {
    use shaman_client_model::invite::VerificationAnswer;
    for platform in Platform::ALL {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
        rt.use_clipboard(&rune::clipboard::memory());
        crate::testing::pose(&mut rt, "invite-discovery");
        let _ = asked(&mut replies);
        press(&mut rt, &format!("candidate-select-{}", "ab".repeat(32)));
        let paste = find(&rt, "invite-connect.paste-selected-0").unwrap();
        assert_eq!(paste.role, "button");
        assert_eq!(
            paste.label.as_deref(),
            Some("Paste invite from this machine")
        );
        press(&mut rt, "invite-connect.paste-selected-0");
        rt.paste(crate::invite::example());
        settle(&mut rt);
        assert!(text_of(&rt, "invite-mismatch").contains(&"ab".repeat(32)));
        let confirm = "invite-connect.confirm-0";
        let button = find(&rt, confirm).unwrap();
        assert_eq!(button.role, "button");
        assert_eq!(
            button.label.as_deref(),
            Some("Continue with the invite’s machine")
        );
        press(&mut rt, confirm);
        assert_eq!(
            find(&rt, confirm).unwrap().label.as_deref(),
            Some("Verify machine")
        );
        assert!(asked(&mut replies).is_empty());
        rt.update(|w, _| {
            let mut list =
                w.model
                    .access_reading()
                    .relays
                    .clone()
                    .unwrap_or(shaman_protocol::RelayListing {
                        instance: Default::default(),
                        revision: 0,
                        relays: vec![],
                    });
            list.revision += 1;
            list.relays.clear();
            w.model.relay_listing(&list);
            let ask = w.model.verify_draft().unwrap();
            w.model
                .receive_verification(VerificationAnswer::LoginNeeded(
                    ask.id,
                    "https://relay.example.org".into(),
                ));
        });
        settle(&mut rt);
        let add = find(&rt, confirm).unwrap();
        assert_eq!(add.role, "button");
        assert_eq!(add.label.as_deref(), Some("Add and log in"));
        assert!(text_of(&rt, "invite-login").contains("saves the address"));
        assert!(asked(&mut replies).is_empty());
        press(&mut rt, "invite-connect.review.back-0");
        assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
        assert!(asked(&mut replies).is_empty());
    }
}

#[test]
fn another_window_finishing_login_can_only_repeat_verification_once() {
    use shaman_client_model::invite::VerificationAnswer;
    use shaman_protocol::{
        Relay, RelayAccount, RelayListing, RelayLogin, RelayLoginOutcome, RelayState,
    };
    for platform in Platform::ALL {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
        let address = "https://relay.example.org";
        let mut list = RelayListing {
            instance: Default::default(),
            revision: 1,
            relays: vec![Relay {
                address: address.into(),
                state: RelayState::LoginNeeded,
                account: None,
                serve_through: false,
                unreachable: None,
                pinned_in: None,
                login_needed_notice: None,
                login: Some(RelayLogin {
                    attempt: uuid::Uuid::new_v4(),
                    outcome: RelayLoginOutcome::Pending,
                    instructions: None,
                }),
            }],
        };
        let mut first = None;
        rt.update(|w, _| {
            w.model.relay_listing(&list);
            w.model.review_raw(&crate::invite::example());
            w.model.set_invite_name("office");
            w.model.move_invite_way(Some(0), 1);
            w.present_invite();
            first = w.model.verify_draft();
        });
        let first = first.unwrap();
        let _ = asked(&mut replies);
        hand(
            &mut rt,
            RuntimeEvent::InviteVerification(VerificationAnswer::LoginNeeded(
                first.id,
                address.into(),
            )),
        );
        settle(&mut rt);
        let show = find(&rt, "invite-connect.confirm-0").unwrap();
        assert_eq!(show.role, "button");
        assert_eq!(show.label.as_deref(), Some("Show login"));
        assert!(asked(&mut replies).is_empty());
        list.revision += 1;
        let account = RelayAccount {
            provider: "git".into(),
            username: "alex".into(),
        };
        list.relays[0].state = RelayState::LoggedIn;
        list.relays[0].account = Some(account.clone());
        list.relays[0].login.as_mut().unwrap().outcome = RelayLoginOutcome::Done { account };
        let done =
            || RuntimeEvent::Lifecycle(shaman_managed_client::ManagedEvent::Relays(list.clone()));
        hand(&mut rt, done());
        settle(&mut rt);
        let calls = asked(&mut replies);
        let [Ask::Runtime(RuntimeRequest::VerifyInvite(retry))] = calls.as_slice() else {
            panic!("Expected verification alone")
        };
        assert_ne!(retry.id, first.id);
        assert_eq!(retry.prepare, first.prepare);
        hand(&mut rt, done());
        hand(
            &mut rt,
            RuntimeEvent::InviteVerification(VerificationAnswer::LoginNeeded(
                first.id,
                address.into(),
            )),
        );
        settle(&mut rt);
        assert!(asked(&mut replies).is_empty());
        assert!(rt.state.model.verification_error().is_none());
        assert!(!rt.state.model.pairing().busy());
    }
}

#[test]
fn invite_continuation_scenes_offer_back_and_accessible_login_actions() {
    use shaman_client_model::relays::{BROWSER_FAILED, LOGIN_CAUTION};
    for platform in Platform::ALL {
        let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
        crate::testing::pose(&mut rt, "invite-mismatch");
        let back = "invite-connect.review.back-0";
        let button = find(&rt, back).unwrap();
        assert_eq!(button.role, "button");
        assert_eq!(button.label.as_deref(), Some("Back"));
        press(&mut rt, back);
        assert!(find(&rt, "invite-retry").is_some());
        assert!(rt.state.model.discovery.any());
        assert!(!rt.state.model.has_retarget_warning());
        crate::testing::pose(&mut rt, "invite-login");
        let _ = asked(&mut replies);
        let message = text_of(&rt, "invite-login");
        assert!(
            message.contains(LOGIN_CAUTION) && message.contains("https://relay.example.org"),
            "{message}"
        );
        for (key, label) in [
            ("relay-login-browser", "Open browser"),
            ("relay-copy-website", "Copy website"),
            ("relay-copy-code", "Copy code"),
        ] {
            let button = find(&rt, key).unwrap();
            assert_eq!(button.role, "button");
            assert_eq!(button.label.as_deref(), Some(label));
        }
        rt.update(|w, _| {
            let attempt = w.model.invite_login_display().unwrap().login.attempt;
            w.model.relay_browser_failed(attempt);
        });
        settle(&mut rt);
        let alert = find(&rt, "relay-login-browser-error").unwrap();
        assert_eq!(alert.role, "alert");
        assert_eq!(alert.label.as_deref(), Some(BROWSER_FAILED));
        press(&mut rt, back);
        assert!(!rt.state.model.verification_open());
        assert!(asked(&mut replies).is_empty());
    }
}

#[test]
fn invite_login_buttons_reveal_only_the_requested_login() {
    use shaman_client_model::{
        invite::VerificationAnswer,
        relays::{Answer, LoginAnswer, Operation, Outcome},
    };
    use shaman_protocol::RelayLoginStanding;
    for platform in Platform::ALL {
        for action in ["Add and log in", "Log in", "Show login"] {
            let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
            let (mut list, login) = crate::invite::login_fixture(&rt.state);
            let address = list.relays[0].address.clone();
            if action == "Show login" {
                list.relays[0].login = Some(login.clone())
            }
            let mut initial = list.public_progress();
            if action == "Add and log in" {
                initial.relays.clear();
            }
            rt.update(|w, _| {
                w.model.relay_listing(&initial);
                w.model.review_raw(&crate::invite::example());
                w.present_invite();
                let ask = w.model.verify_draft().unwrap();
                w.model
                    .receive_verification(VerificationAnswer::LoginNeeded(ask.id, address.clone()));
            });
            settle(&mut rt);
            let _ = asked(&mut replies);
            let confirm = "invite-connect.confirm-0";
            let button = find(&rt, confirm).unwrap();
            assert_eq!(button.role, "button");
            assert_eq!(button.label.as_deref(), Some(action));
            press(&mut rt, confirm);
            let mut next = || {
                let calls = asked(&mut replies);
                let [Ask::Runtime(RuntimeRequest::RelayEntries(request))] = calls.as_slice() else {
                    panic!("expected only relay request")
                };
                request.clone()
            };
            if action == "Add and log in" {
                let add = next();
                assert_eq!(add.operation, Operation::Add(address.clone()));
                list.revision += 1;
                hand(
                    &mut rt,
                    RuntimeEvent::RelayEntries(Answer {
                        ticket: add.ticket,
                        outcome: Outcome::Added(
                            Ok(Box::new(list.relays[0].clone())),
                            Some(list.clone()),
                        ),
                    }),
                );
                settle(&mut rt);
            }
            let begin = next();
            assert!(matches!(
                begin.operation,
                Operation::Login { afresh: false, .. }
            ));
            let result = if action == "Show login" {
                RelayLoginStanding::UnderWay {
                    login: login.clone(),
                }
            } else {
                RelayLoginStanding::Begun {
                    login: login.clone(),
                }
            };
            hand(
                &mut rt,
                RuntimeEvent::RelayEntries(Answer {
                    ticket: begin.ticket,
                    outcome: Outcome::Login(Box::new(LoginAnswer {
                        address: address.clone(),
                        problem: None,
                        refreshed: None,
                        result: Ok(result),
                    })),
                }),
            );
            settle(&mut rt);
            assert_eq!(next().operation, Operation::Follow(address, login.attempt));
            assert!(text_of(&rt, "invite-login").contains("SAMP-LE42"));
            assert!(find(&rt, "relay-login-browser").is_some());
            assert!(asked(&mut replies).is_empty());
        }
    }
}

#[test]
fn invite_login_progress_cannot_override_changed_or_expired_reviews_or_repeat_a_retry() {
    use shaman_client_model::invite::VerificationAnswer;
    use shaman_managed_client::ManagedEvent;
    use shaman_protocol::{RelayAccount, RelayLoginOutcome, RelayState, RemoteStatus};
    for platform in Platform::ALL {
        for change in ["expired", "records", "superseded", "same", "another"] {
            let (mut rt, mut replies, _) = open_session(&session("Studio", 1, false), platform);
            let (mut list, login) = crate::invite::login_fixture(&rt.state);
            list.relays[0].login = Some(login.clone());
            let first = list.relays[0].address.clone();
            let mut other = list.relays[0].clone();
            other.address = "https://another.example.org".into();
            let second = if change == "another" {
                other.address.clone()
            } else {
                first.clone()
            };
            list.relays.push(other);
            let raw = crate::invite::example_with_ways(
                list.relays
                    .iter()
                    .map(|r| shaman_protocol::Way::Relay(r.address.clone()))
                    .collect(),
            );
            let mut id = None;
            rt.update(|w, _| {
                w.model.relay_listing(&list.public_progress());
                w.model.review_raw(&raw);
                w.present_invite();
                id = Some(w.model.verify_draft().unwrap().id);
            });
            let _ = asked(&mut replies);
            let id = id.unwrap();
            hand(
                &mut rt,
                RuntimeEvent::InviteVerification(VerificationAnswer::LoginNeeded(id, first)),
            );
            match change {
                "expired" => hand(
                    &mut rt,
                    RuntimeEvent::InviteVerification(VerificationAnswer::Expired(id)),
                ),
                "records" => hand(
                    &mut rt,
                    RuntimeEvent::Lifecycle(ManagedEvent::Remotes(vec![fixtures::remote(
                        "changed",
                        &"42".repeat(32),
                        RemoteStatus::Available,
                    )])),
                ),
                "superseded" => {
                    list.relays[0].login.as_mut().unwrap().attempt = uuid::Uuid::new_v4()
                }
                _ => {}
            }
            if change == "records" {
                assert_eq!(
                    rt.state.model.verification_error(),
                    Some(shaman_client_model::invite::REVIEW_CHANGED)
                );
                // Process the remote's catalog and session listing independently
                // so the assertion below checks the late login push in isolation.
                assert!(!asked(&mut replies).iter().any(|call| matches!(
                    call,
                    Ask::Runtime(
                        RuntimeRequest::Pair(_)
                            | RuntimeRequest::VerifyInvite(_)
                            | RuntimeRequest::RelayEntries(_)
                            | RuntimeRequest::MutateSetting { .. }
                    )
                )));
            }
            let complete = |row: &mut shaman_protocol::Relay| {
                let account = RelayAccount {
                    provider: "github".into(),
                    username: "alex".into(),
                };
                row.state = RelayState::LoggedIn;
                row.account = Some(account.clone());
                row.login.as_mut().unwrap().outcome = RelayLoginOutcome::Done { account };
            };
            list.revision += 1;
            complete(&mut list.relays[0]);
            hand(
                &mut rt,
                RuntimeEvent::Lifecycle(ManagedEvent::Relays(list.public_progress())),
            );
            settle(&mut rt);
            let calls = asked(&mut replies);
            if matches!(change, "same" | "another") {
                let [Ask::Runtime(RuntimeRequest::VerifyInvite(retry))] = calls.as_slice() else {
                    panic!("expected a single verification")
                };
                assert_eq!(retry.prepare.invite.0, raw);
                let index = usize::from(change == "another");
                list.relays[index].login = Some(login);
                list.relays[index].state = RelayState::LoginNeeded;
                list.relays[index].account = None;
                list.revision += 1;
                hand(
                    &mut rt,
                    RuntimeEvent::Lifecycle(ManagedEvent::Relays(list.public_progress())),
                );
                hand(
                    &mut rt,
                    RuntimeEvent::InviteVerification(VerificationAnswer::LoginNeeded(
                        retry.id, second,
                    )),
                );
                complete(&mut list.relays[index]);
                list.revision += 1;
                hand(
                    &mut rt,
                    RuntimeEvent::Lifecycle(ManagedEvent::Relays(list.public_progress())),
                );
                settle(&mut rt);
                assert_eq!(
                    rt.state.model.verification_error(),
                    Some("Logged in. Verify the machine again.")
                );
                assert!(asked(&mut replies).is_empty());
            } else {
                assert!(calls.is_empty(), "{change}");
                assert!(rt.state.model.verification_error().is_some());
            }
            assert!(!rt.state.model.invite_login_open());
            assert!(!rt.state.model.pairing().busy());
        }
    }
}
