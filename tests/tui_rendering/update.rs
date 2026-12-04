//! The software update as the TUI shows it (Variant B): a quiet indicator at
//! the right of each footer, `/update`'s split inspector with the release
//! notes beside what may be done, the confirmation stacked over it, the
//! overlay an apply is watched through, the handover to the new build, and a
//! rollback told once, by the one Client the Server gives its Notice to.
//!
//! Nothing about an update available or ready is ever a Notice.

use std::path::PathBuf;

use crate::tui_rendering::support::{
    application_looking_at_studio, buffer_rows, connected_application, enter_session, key,
    left_click_at, ready_health, rendered_application_buffer, text_position, type_terminal_text,
    workspace_dir,
};
use crossterm::event::KeyCode;
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        ContextFill, SessionTimestamp,
        update::{
            ApplyJournal, ApplyPhase, InstallKind, ManualGuidance, ManualReason, NewServer,
            ReleaseNoteEntry, ReleaseNotesResponse, ReleaseSummary, ReleaseTrack, RollbackNotice,
            UpdateEligibility, UpdateFailurePhase, UpdateSnapshot, UpdateState,
            VerificationSummary,
        },
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId,
        UPDATED, UpdateAnswer, UpdateAsk, UpdatedHandoff,
    },
};
use uuid::Uuid;

const TARGET: &str = "0.6.0";
const RELEASE_URL: &str = "https://github.com/jake-tucker/shaman/releases/tag/v0.6.0";

fn release() -> ReleaseSummary {
    ReleaseSummary {
        version: TARGET.to_owned(),
        tag: format!("v{TARGET}"),
        published_at: None,
        release_url: RELEASE_URL.to_owned(),
    }
}

fn snapshot(state: UpdateState) -> UpdateSnapshot {
    UpdateSnapshot {
        current_version: "0.5.3".to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: InstallKind::Bare,
        install_path: PathBuf::from("shaman"),
        eligibility: UpdateEligibility::Eligible,
        snoozed_version: None,
        state,
        rollback_notice: None,
    }
}

fn ready() -> UpdateState {
    UpdateState::Ready {
        release: release(),
        staged_at: SessionTimestamp(0),
        checks: VerificationSummary {
            manifest_signature: true,
            archive_digest: true,
            code_signature: None,
            smoke_check: true,
        },
    }
}

fn available() -> UpdateState {
    UpdateState::Available {
        release: release(),
        manual_only: None,
    }
}

fn manual() -> UpdateState {
    UpdateState::Available {
        release: release(),
        manual_only: Some(ManualGuidance {
            reason: ManualReason::ExternallyManaged,
            message: "Installed via Homebrew. Upgrade with Homebrew (e.g., brew upgrade)."
                .to_owned(),
            suggested_command: Some("brew upgrade shaman".to_owned()),
            release_url: Some(RELEASE_URL.to_owned()),
        }),
    }
}

fn failed(user_initiated: bool) -> UpdateState {
    UpdateState::Failed {
        phase: UpdateFailurePhase::Check,
        message: "GitHub Releases did not answer".to_owned(),
        retry_at: None,
        release: None,
        user_initiated,
    }
}

fn applying() -> UpdateState {
    UpdateState::Applying {
        target_version: TARGET.to_owned(),
    }
}

/// The Server pushes how its updater stands.
fn push(application: &mut Application, snapshot: UpdateSnapshot) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::UpdateStatus(
            Box::new(snapshot),
        )))
        .expect("take how the updater stands");
}

fn answer(application: &mut Application, answer: UpdateAnswer) {
    application
        .handle_event(ApplicationEvent::Update(answer))
        .expect("take what the updater answered");
}

fn notes() -> ReleaseNotesResponse {
    ReleaseNotesResponse {
        entries: vec![
            ReleaseNoteEntry {
                version: TARGET.to_owned(),
                tag: format!("v{TARGET}"),
                published_at: Some(SessionTimestamp(1_796_342_400_000)),
                markdown: "### Features\n- Automated cross-platform updates\n### Bug Fixes\n- Keep the aside steady".to_owned(),
            },
            ReleaseNoteEntry {
                version: "0.5.4".to_owned(),
                tag: "v0.5.4".to_owned(),
                published_at: None,
                markdown: "### Bug Fixes\n- Preserve the login shell across restarts".to_owned(),
            },
        ],
        release_url: RELEASE_URL.to_owned(),
        compare_url: "https://github.com/jake-tucker/shaman/compare/v0.5.3...v0.6.0".to_owned(),
        truncated: false,
    }
}

fn rows(application: &Application, width: u16, height: u16) -> Vec<String> {
    buffer_rows(&rendered_application_buffer(application, width, height))
}

fn screen(application: &Application, width: u16, height: u16) -> String {
    rows(application, width, height).join("\n")
}

fn footer(application: &Application, width: u16) -> String {
    rows(application, width, 24)
        .last()
        .cloned()
        .unwrap_or_default()
}

/// A TUI connected to this machine's Server, having asked how its updater
/// stands as it connected.
fn connected() -> (Application, crate::tui_rendering::support::WorkspaceDir) {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::Read]);
    (application, workspace)
}

/// Opens `/update` from the composer and answers the notes it asks for.
fn open_update(application: &mut Application) {
    type_terminal_text(application, "/update");
    key(application, KeyCode::Enter);
    let asks = application.take_update_asks();
    if asks.contains(&UpdateAsk::ReleaseNotes(TARGET.to_owned())) {
        answer(
            application,
            UpdateAnswer::ReleaseNotes {
                target: TARGET.to_owned(),
                notes: Ok(notes()),
            },
        );
    }
}

#[test]
fn the_landing_footer_tells_each_standing_worth_telling_beside_connected() {
    for (state, said) in [
        (ready(), "↑ v0.6.0 ready (/update)"),
        (available(), "↑ v0.6.0 (/update)"),
        (manual(), "! v0.6.0 manual (/update)"),
        (
            UpdateState::Downloading {
                release: release(),
                bytes_downloaded: 42,
                total_bytes: 100,
            },
            "v0.6.0 42%",
        ),
        (
            UpdateState::Verifying { release: release() },
            "verifying v0.6.0",
        ),
        (failed(true), "× update failed (/update)"),
    ] {
        let (mut application, _workspace) = connected();
        push(&mut application, snapshot(state.clone()));
        let footer = footer(&application, 120);
        let connected = footer.find("Connected");
        let indicator = footer.find(said);
        assert!(
            connected.is_some() && indicator.is_some() && connected < indicator,
            "{state:?}: the indicator stands beside Connected, at the edge: {footer}"
        );
        assert!(footer.trim_end().ends_with(said), "{state:?}: {footer}");
    }
}

#[test]
fn the_indicator_stays_quiet_when_there_is_nothing_to_tell_or_it_was_snoozed() {
    let quiet = [
        snapshot(UpdateState::UpToDate {
            checked_at: SessionTimestamp(0),
        }),
        snapshot(UpdateState::Checking),
        snapshot(failed(false)),
        UpdateSnapshot {
            eligibility: UpdateEligibility::DevBuild,
            ..snapshot(ready())
        },
        UpdateSnapshot {
            eligibility: UpdateEligibility::NonLastingPath,
            ..snapshot(ready())
        },
        UpdateSnapshot {
            snoozed_version: Some(TARGET.to_owned()),
            ..snapshot(ready())
        },
    ];
    for pushed in quiet {
        let (mut application, _workspace) = connected();
        push(&mut application, pushed.clone());
        let footer = footer(&application, 120);
        assert!(
            !footer.contains("/update") && !footer.contains("v0.6.0"),
            "{pushed:?}: {footer}"
        );
        assert!(footer.contains("Connected"), "{footer}");
    }
}

#[test]
fn a_narrow_landing_footer_gives_up_connected_before_the_indicator() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    let footer = footer(&application, 44);
    assert!(footer.contains("↑ v0.6.0 ready (/update)"), "{footer}");
    assert!(!footer.contains("Connected"), "{footer}");
}

#[test]
fn the_session_footer_keeps_the_indicator_beside_usage_and_gives_up_usage_first() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (_, mut session) = enter_session(&mut application, workspace.path());
    session.session.context_fill = Some(ContextFill {
        occupied_tokens: 12_000,
        capacity_tokens: Some(200_000),
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(session))
        .expect("attach the session");
    push(&mut application, snapshot(ready()));

    let wide = rows(&application, 140, 24).join("\n");
    let row = wide
        .lines()
        .find(|row| row.contains("ready (/update)"))
        .unwrap_or_else(|| panic!("the session footer carries the indicator:\n{wide}"));
    assert!(row.contains("12K"), "usage stands beside it: {row}");
    assert!(
        row.find("12K") < row.find("↑ v0.6.0"),
        "the indicator keeps the right edge: {row}"
    );

    let narrow = rows(&application, 44, 24).join("\n");
    let row = narrow
        .lines()
        .find(|row| row.contains("ready (/update)"))
        .unwrap_or_else(|| panic!("a narrow footer keeps the indicator:\n{narrow}"));
    assert!(!row.contains("12K"), "usage is given up first: {row}");
}

#[test]
fn a_click_on_the_indicator_opens_update() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    let buffer = rendered_application_buffer(&application, 120, 24);
    let at = text_position(&buffer, "↑ v0.6.0 ready");
    left_click_at(&mut application, at);
    assert!(
        screen(&application, 120, 30).contains("Software update"),
        "{}",
        screen(&application, 120, 30)
    );
}

#[test]
fn slash_update_describes_itself_as_the_updater_stands() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    type_terminal_text(&mut application, "/upd");
    let shown = screen(&application, 160, 30);
    assert!(shown.contains("Review & install Shaman v0.6.0"), "{shown}");

    push(&mut application, snapshot(manual()));
    let shown = screen(&application, 160, 30);
    assert!(shown.contains("Shaman v0.6.0 available (manual"), "{shown}");
}

#[test]
fn update_splits_its_inspector_on_a_wide_terminal() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    let shown = rows(&application, 140, 32);
    let notes = shown
        .iter()
        .find(|row| row.contains("Release notes"))
        .expect("the notes are headed");
    assert!(
        notes.contains("v0.5.3 → v0.6.0"),
        "the rail stands beside the notes: {notes}"
    );
    let shown = shown.join("\n");
    for said in [
        " Software update ",
        "[Added] Automated cross-platform updates",
        "[Fixed] Keep the aside steady",
        "v0.5.4",
        "GitHub release:",
        RELEASE_URL,
        "✓ Ed25519 manifest verified",
        "✓ SHA-256 archive digest",
        "✓ Pre-swap --version smoke test",
        "› Update & restart…",
        "Snooze v0.6.0",
        "Check for updates",
        "Copy GitHub release URL",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
}

#[test]
fn update_stacks_its_inspector_on_a_narrow_terminal() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    let shown = rows(&application, 80, 40);
    let versions = shown
        .iter()
        .position(|row| row.contains("v0.5.3 → v0.6.0"))
        .expect("the versions stand at the top");
    let notes = shown
        .iter()
        .position(|row| row.contains("Release notes"))
        .expect("the notes stand beneath");
    assert!(versions < notes, "{}", shown.join("\n"));
    assert!(
        !shown[versions].contains("Release notes"),
        "{}",
        shown.join("\n")
    );
}

#[test]
fn update_offers_what_each_standing_allows() {
    for (state, offered, not_offered) in [
        (
            available(),
            vec!["Download & stage v0.6.0", "Snooze v0.6.0"],
            vec!["Update & restart…"],
        ),
        (
            manual(),
            vec![
                "Copy upgrade command",
                "$ brew upgrade shaman",
                "Upgrade with your package manager",
            ],
            vec!["Download & stage"],
        ),
        (
            failed(true),
            vec!["Retry check now", "GitHub Releases did not answer"],
            vec!["Snooze"],
        ),
    ] {
        let (mut application, _workspace) = connected();
        push(&mut application, snapshot(state.clone()));
        open_update(&mut application);
        let shown = screen(&application, 140, 32);
        for said in offered {
            assert!(shown.contains(said), "{state:?}: {said:?} in:\n{shown}");
        }
        for said in not_offered {
            assert!(!shown.contains(said), "{state:?}: {said:?} in:\n{shown}");
        }
    }
}

#[test]
fn update_snoozes_and_checks_by_its_keys() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    key(&mut application, KeyCode::Char('s'));
    key(&mut application, KeyCode::Char('c'));
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::Snooze(TARGET.to_owned()), UpdateAsk::Check]
    );
}

#[test]
fn the_release_notes_scroll_by_the_page() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    let before = screen(&application, 140, 12);
    assert!(before.contains("[Added]"), "{before}");
    key(&mut application, KeyCode::PageDown);
    let after = screen(&application, 140, 12);
    assert!(!after.contains("[Added]"), "{after}");
    key(&mut application, KeyCode::PageUp);
    assert!(screen(&application, 140, 12).contains("[Added]"));
}

#[test]
fn the_confirmation_says_this_machine_is_updated_and_nothing_is_working() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    key(&mut application, KeyCode::Enter);
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::ReadLocalWork]
    );
    answer(&mut application, UpdateAnswer::LocalWork(Some(Vec::new())));
    let shown = screen(&application, 140, 32);
    for said in [
        " Update Shaman to v0.6.0 ",
        "This updates and restarts Shaman on this machine.",
        "session is kept.",
        "No sessions on this machine are working right now.",
        "[ Cancel (Esc) ]",
        "[ Update & restart (Enter) ]",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
}

#[test]
fn the_confirmation_names_the_working_sessions_it_interrupts() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    key(&mut application, KeyCode::Enter);
    application.take_update_asks();
    answer(
        &mut application,
        UpdateAnswer::LocalWork(Some(vec![
            "Refactor the migration lock".to_owned(),
            "Fix rename-aside retries".to_owned(),
        ])),
    );
    let shown = screen(&application, 140, 32);
    for said in [
        "2 sessions on this machine have a working turn and will be",
        "• Refactor the migration lock",
        "• Fix rename-aside retries",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
}

#[test]
fn the_confirmation_says_a_remote_outlook_is_untouched() {
    let mut application = application_looking_at_studio();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    key(&mut application, KeyCode::Enter);
    application.take_update_asks();
    answer(&mut application, UpdateAnswer::LocalWork(Some(Vec::new())));
    let shown = screen(&application, 140, 32);
    assert!(shown.contains("studio aren't affected."), "{shown}");
    // Escape leaves the confirmation for `/update`, applying nothing.
    key(&mut application, KeyCode::Esc);
    assert!(!screen(&application, 140, 32).contains("Update Shaman to v0.6.0"));
    assert!(application.take_update_asks().is_empty());
}

/// Confirms an apply from `/update`, answering what it asks.
fn confirm_apply(application: &mut Application) {
    open_update(application);
    key(application, KeyCode::Enter);
    application.take_update_asks();
    answer(application, UpdateAnswer::LocalWork(Some(Vec::new())));
    key(application, KeyCode::Enter);
}

fn journal(phase: ApplyPhase) -> ApplyJournal {
    ApplyJournal {
        from_version: "0.5.3".to_owned(),
        target_version: TARGET.to_owned(),
        phase,
        install_kind: InstallKind::Bare,
        started_at: SessionTimestamp(0),
        replacements: Vec::new(),
        db_backup_path: None,
        target_identity: None,
        new_server: NewServer::NotStarted,
    }
}

#[test]
fn an_apply_steps_through_the_helpers_journal_over_the_whole_frame() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    confirm_apply(&mut application);
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::Apply, UpdateAsk::ReadJournal]
    );
    answer(&mut application, UpdateAnswer::Applying);
    answer(
        &mut application,
        UpdateAnswer::Journal(Some(Box::new(journal(ApplyPhase::Replacing)))),
    );
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::ReadJournal]);
    let shown = screen(&application, 120, 30);
    for said in [
        " Updating Shaman to v0.6.0 ",
        "✓ Stopping the local server…",
        "✓ Snapshotting the session database…",
        "Replacing installed binaries…",
        "· Starting v0.6.0 and verifying /health…",
        "If v0.6.0 fails to start, Shaman restores v0.5.3",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
    // The overlay takes no key but leaving.
    assert_eq!(
        application.command_for_terminal_input(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE)
        )),
        None
    );
    assert_eq!(
        application.command_for_terminal_input(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                KeyCode::Char('c'),
                crossterm::event::KeyModifiers::CONTROL
            )
        )),
        Some(CommandId::InvokeSemantic(
            SemanticCommandId::ApplicationExit
        ))
    );
}

fn answers_as(application: &mut Application, build: &str) -> anyhow::Result<ApplicationTransition> {
    let mut health = ready_health(Uuid::new_v4(), 7);
    health.identity.build_identity = build.to_owned();
    application.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(health)))
}

fn server_goes(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            },
        )))
        .expect("lose this machine's server");
}

#[test]
fn the_tui_that_asked_hands_over_to_the_new_build() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    confirm_apply(&mut application);
    answer(&mut application, UpdateAnswer::Applying);
    server_goes(&mut application);
    assert!(
        !screen(&application, 120, 30).contains("Reconnecting"),
        "the apply's own overlay stands instead"
    );
    let left =
        answers_as(&mut application, "shaman@v2").expect_err("the TUI hands over to the new build");
    assert_eq!(
        left.downcast_ref::<UpdatedHandoff>(),
        Some(&UpdatedHandoff { initiated: true })
    );
    assert_eq!(left.to_string(), UPDATED);
}

#[test]
fn a_peer_tui_leaves_cleanly_once_the_server_is_another_build() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(applying()));
    assert!(screen(&application, 120, 30).contains("Updating Shaman to v0.6.0"));
    server_goes(&mut application);
    let left = answers_as(&mut application, "shaman@v2").expect_err("the peer leaves");
    assert_eq!(
        left.downcast_ref::<UpdatedHandoff>(),
        Some(&UpdatedHandoff { initiated: false })
    );
    assert_eq!(left.to_string(), "Shaman was updated. Run `shaman` again.");
}

#[test]
fn a_rollback_clears_the_overlay_and_is_told_once_given() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    confirm_apply(&mut application);
    answer(&mut application, UpdateAnswer::Applying);
    application.take_update_asks();
    server_goes(&mut application);
    answers_as(&mut application, "shaman@test").expect("the old build answers again");
    assert!(!screen(&application, 120, 30).contains("Updating Shaman"));
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::Read]);

    let notice = Uuid::from_u128(9);
    answer(
        &mut application,
        UpdateAnswer::Standing(Box::new(UpdateSnapshot {
            rollback_notice: Some(RollbackNotice {
                id: notice,
                attempted_version: TARGET.to_owned(),
                restored_version: "0.5.3".to_owned(),
                reason: "v0.6.0 never became ready".to_owned(),
                log_path: PathBuf::from("update.log"),
            }),
            ..snapshot(failed(false))
        })),
    );
    // Claimed once a frame that could show it is drawn.
    screen(&application, 120, 30);
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::ClaimRollback(notice)]
    );
    answer(
        &mut application,
        UpdateAnswer::RollbackClaimed {
            notice,
            claimed: true,
        },
    );
    let shown = screen(&application, 120, 30);
    assert!(
        shown.contains("× Update to v0.6.0 failed and was rolled back to v0.5.3 · see the log"),
        "{shown}"
    );
}

#[test]
fn a_rollback_given_to_another_client_is_told_by_none_here() {
    let (mut application, _workspace) = connected();
    let notice = Uuid::from_u128(10);
    push(
        &mut application,
        UpdateSnapshot {
            rollback_notice: Some(RollbackNotice {
                id: notice,
                attempted_version: TARGET.to_owned(),
                restored_version: "0.5.3".to_owned(),
                reason: "never ready".to_owned(),
                log_path: PathBuf::from("update.log"),
            }),
            ..snapshot(ready())
        },
    );
    screen(&application, 120, 30);
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::ClaimRollback(notice)]
    );
    answer(
        &mut application,
        UpdateAnswer::RollbackClaimed {
            notice,
            claimed: false,
        },
    );
    assert!(!screen(&application, 120, 30).contains("rolled back"));
}

#[test]
fn routine_availability_raises_no_notice() {
    let (mut application, _workspace) = connected();
    for state in [ready(), available(), manual()] {
        push(&mut application, snapshot(state));
        let top = rows(&application, 120, 24).join("\n");
        assert!(!top.contains("× ") && !top.contains("! v0.6.0 manual (/update) ·"));
        assert!(application.take_update_asks().is_empty());
    }
}

#[test]
fn settings_heads_general_with_the_software_update_above_updates_mode() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    type_terminal_text(&mut application, "/settings");
    key(&mut application, KeyCode::Enter);
    let shown = rows(&application, 140, 32);
    let joined = shown.join("\n");
    for tab in [
        "General",
        "Appearance",
        "Transcript",
        "Providers",
        "Source Control",
        "Experimental",
    ] {
        assert!(joined.contains(tab), "{tab} in:\n{joined}");
    }
    let update_row = shown
        .iter()
        .position(|row| row.contains("› Software update"))
        .unwrap_or_else(|| panic!("the software update heads General:\n{joined}"));
    assert!(shown[update_row].contains("v0.6.0 ready →"), "{joined}");
    assert!(
        shown[update_row + 1].contains("Software updates"),
        "updates.mode stands directly beneath:\n{joined}"
    );
    assert!(
        joined.contains("Shaman v0.5.3 · shaman · stable track"),
        "the details pane says the version, path and track:\n{joined}"
    );

    key(&mut application, KeyCode::Char('c'));
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::Check]);
    key(&mut application, KeyCode::Enter);
    let shown = screen(&application, 140, 32);
    assert!(shown.contains(" Software update "), "{shown}");
    assert!(shown.contains("v0.5.3 → v0.6.0"), "{shown}");
}

#[test]
fn updates_mode_cycles_from_enter_as_from_space() {
    let (mut application, _workspace) = connected();
    type_terminal_text(&mut application, "/settings");
    key(&mut application, KeyCode::Enter);
    key(&mut application, KeyCode::Down);
    let transition = key(&mut application, KeyCode::Enter);
    assert!(
        matches!(
            transition,
            ApplicationTransition::MutateSetting {
                mutation: shaman::protocol::SettingMutation::UpdatesMode { .. },
                ..
            }
        ),
        "{transition:?}"
    );
}
