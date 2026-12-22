use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::entrance::{ClientEvent, ClientTransition, ReaderAct};
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ApprovalPosture, ClaudePermissionMode, PeerCapability, PeerGrant, PeerGrantPreset,
    PostureCeiling, Remote,
};

use super::*;
use crate::fixtures;
use crate::run::Ask;
use crate::testing::{
    Opened, Opening, a11y_node, a11y_states, asked, element, find, hand, land, opened, pose, press,
    running, said_by, server, text_of,
};

const READ_ONLY: &str = "Read-only access on studio — ask its owner to allow operating sessions";

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

fn posed(scene: &str) -> Runtime<Window> {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, scene);
    settled(&mut rt);
    rt
}

/// A window whose run has begun, with `scene` posed over it, so what it asks can be read.
fn asking(scene: &str) -> (Opened, Replies) {
    let mut opened = opened();
    let mut replies = running(&mut opened.rt);
    pose(&mut opened.rt, scene);
    settled(&mut opened.rt);
    let _ = asked(&mut replies);
    (opened, replies)
}

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// This machine's Server says what "studio" now grants.
fn grants(rt: &mut Runtime<Window>, grant: PeerGrant) {
    tells(rt, vec![fixtures::granting("studio", grant)]);
}

fn tells(rt: &mut Runtime<Window>, remotes: Vec<Remote>) {
    land(rt, server(ManagedEvent::Remotes(remotes)));
    settled(rt);
}

fn paused() -> PeerGrant {
    PeerGrant::new([], PostureCeiling::Routine)
}

fn disabled(rt: &mut Runtime<Window>, key: &str) -> bool {
    let tree = rt.accessibility_json();
    let node = a11y_node(&tree, key).unwrap_or_else(|| panic!("{key} is in the tree"));
    a11y_states(node).contains(&"disabled")
}

/// What a screen reader is told of the element keyed `key` after its name.
fn described(rt: &mut Runtime<Window>, key: &str) -> String {
    let tree = rt.accessibility_json();
    a11y_node(&tree, key)
        .and_then(|node| node.get("description"))
        .and_then(|description| description.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused && !element.exiting)
        .and_then(|element| element.key)
}

fn runtime(replies: &mut Replies) -> Vec<RuntimeRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(request) => Some(request),
            _ => None,
        })
        .collect()
}

#[test]
fn a_session_that_may_only_be_read_stands_with_a_line_in_its_composers_place() {
    let mut rt = posed("access-read-only");
    assert_eq!(text_of(&rt, BAR_TEXT_KEY), READ_ONLY);
    assert_eq!(text_of(&rt, TAG_KEY), "read-only");
    for gone in ["composer", "composer-button", "composer-agent-reading"] {
        assert!(find(&rt, gone).is_none(), "{gone}");
    }
    // What would change the Session is not offered in the band, nor in its row's menu.
    assert_ne!(element(&rt, "band-title").role, "button");
    assert!(disabled(&mut rt, "new-session"));
    let session = rt.state.model.open().reference().cloned().unwrap();
    rt.update(move |window, _| {
        window.open_row_menu(session, rune::PointerPress { x: 40.0, y: 150.0 });
    });
    settled(&mut rt);
    for item in ["settle", "rename", "icon", "delete"] {
        assert!(disabled(&mut rt, &format!("row-menu-{item}")), "{item}");
    }
    assert!(!disabled(&mut rt, "row-menu-open"));
}

/// The draft is neither sent nor lost: it waits, and is there once the Session may be operated again.
#[test]
fn the_draft_comes_back_with_the_composer_and_the_keys_with_it() {
    let (Opened { mut rt, .. }, _) = asking("access-read-only");
    assert_eq!(focused(&rt).as_deref(), Some(BAR_KEY));
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    assert!(find(&rt, BAR_KEY).is_none());
    assert_eq!(rt.state.composer.text, "Then run it on the build box");
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert_eq!(text_of(&rt, BAR_TEXT_KEY), READ_ONLY);
    assert_eq!(rt.state.composer.text, "Then run it on the build box");
}

#[test]
fn an_approval_in_a_read_only_session_is_a_row_to_read_and_calls_nobody() {
    let (
        Opened {
            mut rt, recorded, ..
        },
        mut replies,
    ) = asking("access-read-only");
    let approval = rt
        .state
        .model
        .open()
        .snapshot()
        .unwrap()
        .activities
        .iter()
        .find(|activity| matches!(activity, shaman_protocol::Activity::Approval { .. }))
        .map(shaman_protocol::Activity::id)
        .unwrap();
    assert!(
        rt.state.model.open_approval().is_none(),
        "none is presented"
    );
    assert!(find(&rt, crate::approval::APPROVAL_WAY_BACK_KEY).is_none());
    let row = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.key)
        .find(|key| key.contains(&approval.to_string()))
        .expect("the Transcript draws it");
    assert!(said_by(&rt, &row).unwrap().contains("cargo nextest run"));
    press(&mut rt, &row);
    settled(&mut rt);
    assert!(rt.state.model.open_approval().is_none(), "nor opened");
    assert!(text_of(&rt, BAR_TEXT_KEY).starts_with("Read-only"));
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::SubmitDecision { .. })))
    );
    assert!(recorded.notifications.standing().is_empty());

    // Allowed again, it is asked of the reader as any is.
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    assert!(rt.state.model.open_approval().is_some());
}

#[test]
fn a_command_not_allowed_is_refused_with_why() {
    let mut rt = posed("access-read-only-landing");
    for (command, why) in [
        (
            shaman_client_model::commands::SemanticCommandId::MetricsShow,
            "Usage metrics are not allowed on studio",
        ),
        (
            shaman_client_model::commands::SemanticCommandId::WorkspaceBrowse,
            "Directory browsing is not allowed on studio",
        ),
    ] {
        rt.update(move |window, tx| {
            window.run_command(command, tx);
        });
        settled(&mut rt);
        assert_eq!(text_of(&rt, "composer-line"), why);
    }
    assert!(!rt.state.metrics.is_open());
    assert!(!rt.state.model.directory_browser().is_open());
    assert!(disabled(&mut rt, crate::metrics::METRICS_BUTTON_KEY));
    // What the line in the composer's place says already is not said twice.
    rt.update(|window, tx| {
        window.run_command(
            shaman_client_model::commands::SemanticCommandId::ModelList,
            tx,
        );
    });
    settled(&mut rt);
    assert_eq!(text_of(&rt, BAR_TEXT_KEY), READ_ONLY);
    assert!(find(&rt, "composer-line").is_none());
}

#[test]
fn a_paused_remote_keeps_its_open_transcript_and_one_row_for_its_sessions() {
    let (Opened { mut rt, .. }, _) = asking("access-paused");
    assert_eq!(
        text_of(&rt, BAR_TEXT_KEY),
        "Access to studio is paused, so this session is no longer kept up to date here"
    );
    assert_eq!(text_of(&rt, TAG_KEY), "paused");
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("And the window?")),
        "what was read stays"
    );
    for (remote, marker) in [
        ("studio", "[access paused]"),
        ("desk", "[sessions not allowed]"),
    ] {
        let key = crate::sessions::withheld_key(remote);
        assert_eq!(text_of(&rt, &format!("{key}-name")), remote);
        assert_eq!(text_of(&rt, &format!("{key}-marker")), marker);
        assert_ne!(element(&rt, &key).role, "button");
        assert!(find(&rt, &crate::sessions::unreachable_retry_key(remote)).is_none());
    }
    assert!(find(&rt, "sessions-error").is_none());

    // Resumed, its rows are asked for afresh and the line goes, with nothing said.
    tells(
        &mut rt,
        vec![
            fixtures::granting("studio", PeerGrantPreset::Full.grant()),
            fixtures::granting("desk", PeerGrantPreset::Full.grant()),
        ],
    );
    assert!(find(&rt, BAR_KEY).is_none());
    assert!(find(&rt, TAG_KEY).is_none());
    assert!(find(&rt, &crate::sessions::withheld_key("studio")).is_none());
    assert!(find(&rt, "composer-line").is_none());
}

#[test]
fn looking_into_a_paused_remote_says_why_there_is_nothing_and_asks_it_nothing() {
    let (Opened { mut rt, .. }, mut replies) = asking("landing");
    grants(&mut rt, paused());
    let _ = asked(&mut replies);
    rt.update(|window, _| window.turn_outlook(Origin::Remote("studio".to_owned())));
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, BAR_TEXT_KEY),
        "Access to studio is paused. Its owner can resume it there."
    );
    let resolves = |request: &RuntimeRequest| {
        matches!(
            request,
            RuntimeRequest::ResolveWorkspace { outlook, .. } if outlook.remote_name().is_some()
        )
    };
    let lists = |request: &RuntimeRequest| {
        matches!(
            request,
            RuntimeRequest::ListSessions(request) if request.outlook().remote_name().is_some()
        )
    };
    let asked_of_it = runtime(&mut replies);
    assert!(
        !asked_of_it.iter().any(|it| resolves(it) || lists(it)),
        "{asked_of_it:?}"
    );

    grants(&mut rt, PeerGrantPreset::Operate.grant());
    let asked_of_it = runtime(&mut replies);
    assert!(asked_of_it.iter().any(resolves), "{asked_of_it:?}");
    assert!(asked_of_it.iter().any(lists), "{asked_of_it:?}");
    assert!(find(&rt, "composer").is_some());
}

#[test]
fn a_session_past_the_limit_sends_nothing_and_is_lowered_by_one_press() {
    let (Opened { mut rt, .. }, mut replies) = asking("access-above-ceiling");
    assert_eq!(
        text_of(&rt, ABOVE_TEXT_KEY),
        "This session's approval posture (Allow everything) exceeds your routine limit on studio. \
         Lower it to send prompts."
    );
    assert_eq!(
        text_of(&rt, LOWER_KEY),
        "Lower this session to Accept edits"
    );
    assert!(element(&rt, ABOVE_KEY).rect[1] < element(&rt, "composer-box").rect[1]);
    assert!(disabled(&mut rt, "composer-button"));
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settled(&mut rt);
    assert_eq!(rt.state.composer.text, "Then run it on the build box");
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::AdmitPrompt { .. })))
    );

    press(&mut rt, LOWER_KEY);
    settled(&mut rt);
    let lowered = runtime(&mut replies);
    assert!(
        lowered.iter().any(|request| matches!(
            request,
            RuntimeRequest::UpdateApprovalPosture { request, .. }
                if request.posture
                    == Some(ApprovalPosture::Claude {
                        permission_mode: ClaudePermissionMode::AcceptEdits,
                    })
        )),
        "{lowered:?}"
    );
    press(&mut rt, LOWER_KEY);
    assert_eq!(runtime(&mut replies).len(), 0, "it is being asked already");

    press(&mut rt, CHOOSE_KEY);
    settled(&mut rt);
    assert!(rt.state.model.model_picker().is_open());
}

#[test]
fn the_picker_keeps_what_is_past_the_limit_in_view_disabled_with_why() {
    let mut rt = posed("access-model-picker-mode");
    let row = |index: usize, part: &str| format!("model-picker-posture-row-0-{index}{part}");
    // Claude's five modes, as its Setting lists them: "Allow everything" is the fourth.
    assert_eq!(text_of(&rt, &row(3, "-words")), "Allow everything");
    assert_eq!(
        text_of(&rt, &row(3, "-meaning")),
        "Capped at routine by studio"
    );
    assert!(disabled(&mut rt, &row(3, "")));
    assert_eq!(
        described(&mut rt, &row(3, "")),
        "Capped at routine by studio"
    );
    assert!(!disabled(&mut rt, &row(1, "")));
    assert_eq!(
        text_of(&rt, "model-picker-posture-follow-why"),
        "Capped at routine by studio"
    );
    assert!(disabled(&mut rt, "model-picker-posture-follow"));
    assert_eq!(
        text_of(&rt, "model-picker-option-0-why"),
        "Requires unrestricted access on studio"
    );
    for choice in 0..3 {
        assert!(disabled(
            &mut rt,
            &format!("model-picker-option-0-{choice}")
        ));
    }
    assert!(!disabled(&mut rt, "model-picker-option-1-0"));

    press(&mut rt, &row(1, ""));
    settled(&mut rt);
    let applied = rt
        .state
        .model
        .model_picker()
        .clone()
        .apply()
        .and_then(|applied| applied.posture)
        .and_then(|request| request.posture);
    assert_eq!(
        applied,
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        })
    );
}

#[test]
fn the_landing_reads_the_posture_its_limit_leaves() {
    let rt = posed("access-landing-capped");
    assert_eq!(
        text_of(&rt, "composer-agent-posture"),
        "Ask each time (capped)"
    );
    assert_eq!(text_of(&rt, TAG_KEY), "ask limit");
}

/// Its Server is not to be asked what stands at a directory, so the Workspace chosen is stood in as it was listed.
#[test]
fn where_browsing_is_not_allowed_a_listed_workspace_is_begun_in_without_asking() {
    let (Opened { mut rt, .. }, mut replies) = asking("access-no-browsing");
    assert_eq!(
        text_of(&rt, "workspace-picker-browse-why"),
        "Directory browsing is not allowed on studio"
    );
    assert!(disabled(&mut rt, "workspace-picker-browse"));
    press(&mut rt, "workspace-picker-browse");
    settled(&mut rt);
    assert!(!rt.state.model.directory_browser().is_open());

    press(&mut rt, "workspace-picker-row-1");
    settled(&mut rt);
    assert!(!rt.state.model.workspace_picker().is_open());
    assert!(
        !runtime(&mut replies)
            .iter()
            .any(|request| matches!(request, RuntimeRequest::ResolveWorkspace { .. }))
    );
    assert!(
        rt.state
            .model
            .landing()
            .remembers(&Origin::Remote("studio".to_owned()))
    );
    assert!(find(&rt, "reading-workspace").is_some());
}

#[test]
fn a_landing_that_stands_nowhere_there_says_to_choose_a_workspace() {
    let (Opened { mut rt, .. }, mut replies) = asking("landing");
    grants(
        &mut rt,
        PeerGrant::new(
            [
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            PostureCeiling::Unrestricted,
        ),
    );
    rt.update(|window, _| window.turn_outlook(Origin::Remote("studio".to_owned())));
    settled(&mut rt);
    assert!(!runtime(&mut replies).iter().any(|request| matches!(
        request,
        RuntimeRequest::ResolveWorkspace {
            surface: WorkspaceResolutionSurface::Outlook,
            ..
        }
    )));
    assert_eq!(
        text_of(&rt, "reading-choose-workspace-text"),
        "Choose a workspace to start a session"
    );
    // Sent all the same, it says the same.
    rt.update(|window, _| {
        window.composer.text = "Begin there".to_owned();
        window.composed();
        window.submit(shaman_protocol::PromptDelivery::Queue);
    });
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        text_of(&rt, "reading-choose-workspace-text")
    );
    assert_eq!(rt.state.composer.text, "Begin there");
    press(&mut rt, "reading-choose-workspace");
    settled(&mut rt);
    assert!(rt.state.model.workspace_picker().is_open());
}

#[test]
fn metrics_open_as_they_are_disallowed_say_so_and_are_read_once_they_are_allowed() {
    let (Opened { mut rt, .. }, mut replies) = asking("landing");
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    rt.update(|window, _| {
        window.turn_outlook(Origin::Remote("studio".to_owned()));
        window.open_metrics();
    });
    settled(&mut rt);
    let reads = |replies: &mut Replies| {
        runtime(replies)
            .iter()
            .filter(|request| {
                matches!(
                    request,
                    RuntimeRequest::ReadUsageMetrics { .. }
                        | RuntimeRequest::ReadInsightsAndWorkspaces { .. }
                )
            })
            .count()
    };
    assert!(reads(&mut replies) > 0);
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert_eq!(
        text_of(&rt, "metrics-not-allowed-text"),
        "Usage metrics are not allowed on studio"
    );
    rt.update(|window, _| window.refresh_metrics());
    assert_eq!(reads(&mut replies), 0);
    rt.update(|window, _| window.metrics.clear_in_flight());
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    assert!(find(&rt, "metrics-not-allowed").is_none());
    assert!(reads(&mut replies) > 0);
}

#[test]
fn each_remote_the_selector_offers_says_what_it_lets_this_side_do() {
    let rt = posed("access-scope-menu");
    for (remote, says) in [
        ("studio", "studio, Operate · routine"),
        ("desk", "desk, Full"),
        ("build-box", "build-box, Paused"),
        ("attic", "attic"),
    ] {
        let tree = rt.accessibility_json();
        let node = a11y_node(&tree, &format!("scope-remote-{remote}")).unwrap();
        assert_eq!(node["name"].as_str(), Some(says));
    }
}

#[test]
fn a_remote_that_limits_nothing_is_quiet() {
    for grant in [Some(PeerGrantPreset::Full.grant()), None] {
        let mut rt = posed("band-remote");
        let remote = match grant {
            Some(grant) => fixtures::granting("studio", grant),
            None => fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
        };
        tells(&mut rt, vec![remote]);
        assert!(find(&rt, "band-remote").is_some());
        assert!(find(&rt, TAG_KEY).is_none());
        assert!(find(&rt, "composer").is_some());
    }
}

#[test]
fn a_subagent_held_to_a_limit_says_so_and_by_whom() {
    let rt = posed("access-subagent-capped");
    let key = crate::subagent::SUBAGENT_BAR_POSTURE_KEY;
    assert_eq!(text_of(&rt, key), "Accept edits (capped)");
    let tree = rt.accessibility_json();
    let label = a11y_node(&tree, key).unwrap()["name"].as_str().unwrap();
    assert!(
        label.contains("Capped by studio's posture limit"),
        "{label}"
    );
}

#[test]
fn a_subagent_whose_remote_pauses_this_side_keeps_its_transcript_and_offers_no_stop() {
    let mut rt = posed("subagent-remote-open");
    let stop = crate::subagent::SUBAGENT_BAR_STOP_KEY;
    assert!(!disabled(&mut rt, stop));
    let remotes = rt
        .state
        .model
        .remotes()
        .listed()
        .iter()
        .map(|remote| Remote {
            capabilities: Some(Vec::new()),
            posture_ceiling: Some(PostureCeiling::Routine),
            ..remote.clone()
        })
        .collect();
    tells(&mut rt, remotes);
    assert!(text_of(&rt, STALE_KEY).contains("no longer kept up to date here"));
    assert!(disabled(&mut rt, stop));
    assert!(rt.state.model.open().snapshot().is_some());
    assert!(
        find(&rt, &crate::sessions::withheld_key("studio")).is_some(),
        "the Sidebar says why it lists none of studio's"
    );
}

#[test]
fn a_session_a_remote_refuses_to_begin_offers_no_way_to_ask_again() {
    let rt = posed("access-forbidden-beginning");
    assert_eq!(
        text_of(&rt, "provisional-error"),
        "Error: Could not create session: That approval posture is past what this server allows \
         you."
    );
    for gone in ["provisional-retry", "provisional-retry-hint"] {
        assert!(find(&rt, gone).is_none(), "{gone}");
    }
    assert_eq!(rt.state.composer.text, crate::scenes::TITLES[0]);
    assert_eq!(text_of(&rt, "composer-button"), "Send");
}

/// What a Server refuses for something this build does not know is said as it said it (ADR-0078), the Prompt back in the
/// composer.
#[test]
fn a_prompt_refused_for_something_unknown_comes_back_with_the_servers_own_words() {
    let (Opened { mut rt, .. }, mut replies) = asking("band-remote");
    tells(
        &mut rt,
        vec![fixtures::granting("studio", PeerGrantPreset::Full.grant())],
    );
    rt.update(|window, _| {
        window.composer.text = "carry on".to_owned();
        window.composed();
        window.submit(shaman_protocol::PromptDelivery::Queue);
    });
    let admitted = asked(&mut replies);
    let (session, prompt_id) = admitted
        .iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { session, request }) => {
                Some((session.clone(), request.prompt.id))
            }
            _ => None,
        })
        .expect("the Prompt is sent");
    assert_eq!(rt.state.composer.text, "");
    hand(
        &mut rt,
        RuntimeEvent::PromptAdmissionFailed {
            session,
            prompt_id,
            error: "Prompts are not taken out of hours on that server.".to_owned(),
        },
    );
    settled(&mut rt);
    assert_eq!(rt.state.composer.text, "carry on");
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Prompts are not taken out of hours on that server."
    );
}

#[test]
fn a_dialog_that_would_change_a_session_goes_as_its_remote_stops_allowing_it() {
    let (Opened { mut rt, .. }, _) = asking("band-remote");
    tells(
        &mut rt,
        vec![fixtures::granting("studio", PeerGrantPreset::Full.grant())],
    );
    rt.update(|window, _| {
        window.open_rename_dialog_for_open_session(None);
    });
    settled(&mut rt);
    assert!(rt.state.dialogs.is_open());
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert!(!rt.state.dialogs.is_open());
    rt.update(|window, _| {
        window.open_rename_dialog_for_open_session(None);
    });
    assert!(!rt.state.dialogs.is_open(), "nor is another opened");
}

/// The Description editor goes as the other dialogs do, but for what its reader wrote: that stays to be copied, not to
/// be saved until it may be.
#[test]
fn a_description_being_written_outlasts_its_remote_allowing_it_and_an_untouched_one_does_not() {
    const FIELD: &str = "workspace-description-input";
    let (Opened { mut rt, .. }, mut replies) = asking("workspace-picker-remote");
    let platform = rt.state.platform;
    let saves = |replies: &mut Replies| {
        runtime(replies)
            .iter()
            .filter(|request| matches!(request, RuntimeRequest::SetWorkspaceDescription { .. }))
            .count()
    };
    grants(&mut rt, PeerGrantPreset::Operate.grant());
    rt.update(|window, _| window.open_workspace_description_editor());
    settled(&mut rt);
    assert!(find(&rt, FIELD).is_some());
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert!(find(&rt, FIELD).is_none());
    assert_eq!(
        focused(&rt).as_deref(),
        Some("workspace-picker-search"),
        "on {platform:?}"
    );

    grants(&mut rt, PeerGrantPreset::Operate.grant());
    rt.update(|window, _| window.open_workspace_description_editor());
    settled(&mut rt);
    for letter in "Mine".chars() {
        rt.key(KeyEvent {
            key: Key::Text(letter.to_string()),
            mods: Mods::default(),
        });
    }
    settled(&mut rt);
    let written = rt.state.pickers.description_edit.text.clone();
    assert!(written.ends_with("Mine"), "{written}");
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert_eq!(rt.state.pickers.description_edit.text, written);
    assert_eq!(text_of(&rt, "workspace-description-status"), READ_ONLY);
    assert!(disabled(&mut rt, "workspace-description-save"));
    let save = KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    };
    rt.key(save.clone());
    settled(&mut rt);
    assert_eq!(saves(&mut replies), 0);

    grants(&mut rt, PeerGrantPreset::Operate.grant());
    assert!(!disabled(&mut rt, "workspace-description-save"));
    rt.key(save);
    settled(&mut rt);
    assert_eq!(saves(&mut replies), 1);
}

/// Where a Session is to Move is chosen no more once its Remote stops letting this side Move it, whichever picker asks.
#[test]
fn the_pickers_of_a_move_go_as_its_remote_stops_allowing_it() {
    let (Opened { mut rt, .. }, mut replies) = asking("band-remote");
    tells(
        &mut rt,
        vec![fixtures::granting("studio", PeerGrantPreset::Full.grant())],
    );
    let session = rt.state.model.open().reference().cloned().unwrap();
    let moving = DestinationPurpose::Move {
        session: session.clone(),
    };
    rt.update(move |window, _| {
        let _ = window.model.workspace_picker_mut().open(moving);
    });
    settled(&mut rt);
    assert!(rt.state.has_picker_open());
    grants(&mut rt, PeerGrantPreset::Observe.grant());
    assert!(!rt.state.has_picker_open());
    assert_eq!(focused(&rt).as_deref(), Some(BAR_KEY));

    let _ = asked(&mut replies);
    rt.update(move |window, _| {
        let applied = window.apply(ClientEvent::Reader(ReaderAct::MoveTo {
            session,
            destination: shaman_protocol::MoveDestination::Directory {
                path: "elsewhere".into(),
            },
        }));
        assert!(matches!(applied.transition, ClientTransition::Continue));
    });
}

/// Under a limit only a newer Shaman knows, what asks each time is surely within it, and of the rest what is said is what
/// to update.
#[test]
fn a_limit_this_build_does_not_know_says_to_update_here() {
    let mut rt = posed("access-unknown-limit");
    assert_eq!(text_of(&rt, TAG_KEY), "unknown limit");
    let says = "Update Shaman here to read this remote's posture limit";
    assert!(!disabled(&mut rt, "model-picker-posture-row-0-0"));
    for row in 1..5 {
        let row = format!("model-picker-posture-row-0-{row}");
        assert_eq!(text_of(&rt, &format!("{row}-meaning")), says);
        assert!(disabled(&mut rt, &row));
    }
    assert_eq!(text_of(&rt, "model-picker-posture-follow-why"), says);
}

#[test]
fn local_management_over_read_only_work_keeps_the_draft_and_returns_to_the_access_bar() {
    let (Opened { mut rt, .. }, _) = asking("access-read-only");
    let route = rt.state.model.open().route().cloned();
    rt.update(|w, tx| {
        w.run_menu_command(
            shaman_client_model::commands::SemanticCommandId::RemoteAccessOpen,
            tx,
        )
    });
    settled(&mut rt);
    assert!(rt.state.settings.is_open());
    rt.update(|w, tx| w.close_settings(tx));
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(BAR_KEY));
    assert_eq!(rt.state.model.open().route(), route.as_ref());
    assert_eq!(rt.state.composer.text, "Then run it on the build box");
}

#[test]
fn restricted_views_offer_a_private_paste_without_touching_the_draft() {
    for scene in ["access-read-only", "access-paused"] {
        let (Opened { mut rt, .. }, mut replies) = asking(scene);
        let draft = rt.state.composer.text.clone();
        let memory = rune::clipboard::memory();
        rt.use_clipboard(&memory);
        press(&mut rt, "access-paste-invite");
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("invite-retry"));
        rt.paste(format!("/pair {}", crate::invite::example()));
        settled(&mut rt);
        assert_eq!(text_of(&rt, "invite-pin"), "42".repeat(32));
        press(&mut rt, "invite-connect.close-0");
        settled(&mut rt);
        assert!(rt.state.model.invite_review().is_none());
        assert_eq!(rt.state.composer.text, draft);
        assert!(asked(&mut replies).is_empty());
    }
}
