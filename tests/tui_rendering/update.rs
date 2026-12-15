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
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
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
        Application, ApplicationEvent, ApplicationTransition, CommandId, RunEnd, SemanticCommandId,
        UpdateAnswer, UpdateAsk,
    },
};
use shaman_client_model::update::{ApplyOrigin, JournalReading};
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
        manual: None,
    }
}

/// An apply macOS's App Management refused from the terminal that asked for it.
fn refused_by_app_management() -> UpdateState {
    UpdateState::Failed {
        phase: UpdateFailurePhase::Apply,
        message: "macOS blocked modifying Shaman.app from this terminal.".to_owned(),
        retry_at: None,
        release: Some(release()),
        user_initiated: true,
        manual: Some(ManualGuidance {
            reason: ManualReason::AppManagementDenied,
            message: "macOS blocked modifying Shaman.app from this terminal. Update from inside the \
                      Shaman desktop app, grant App Management access in System Settings, or re-run \
                      install.sh."
                .to_owned(),
            suggested_command: Some(
                "curl -fsSL https://example.invalid/install.sh | bash".to_owned(),
            ),
            release_url: Some(RELEASE_URL.to_owned()),
        }),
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
        "Features",
        "Automated cross-platform updates",
        "Bug Fixes",
        "Keep the aside steady",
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
    assert!(!shown.contains("[Added]"), "{shown}");
    assert!(!shown.contains("[Fixed]"), "{shown}");
}

#[test]
fn a_macos_update_lists_its_developer_id_check_with_the_smoke_test() {
    let (mut application, _workspace) = connected();
    push(
        &mut application,
        snapshot(UpdateState::Ready {
            release: release(),
            staged_at: SessionTimestamp(0),
            checks: VerificationSummary {
                manifest_signature: true,
                archive_digest: true,
                code_signature: Some(true),
                smoke_check: true,
            },
        }),
    );
    open_update(&mut application);
    let shown = screen(&application, 140, 32);
    assert!(
        shown.contains("✓ Apple Developer ID + smoke test"),
        "{shown}"
    );
    assert!(!shown.contains("Pre-swap --version smoke test"), "{shown}");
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
        (
            refused_by_app_management(),
            vec![
                "Blocked by macOS",
                "macOS blocked modifying Shaman.app",
                "Copy upgrade command",
                "$ curl -fsSL",
            ],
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
    // One ask of the updater awaits its answer before another is made.
    key(&mut application, KeyCode::Char('c'));
    assert_eq!(
        application.take_update_asks(),
        vec![UpdateAsk::Snooze(TARGET.to_owned())]
    );
    answer(
        &mut application,
        UpdateAnswer::Standing {
            ask: UpdateAsk::Snooze(TARGET.to_owned()),
            snapshot: Box::new(UpdateSnapshot {
                snoozed_version: Some(TARGET.to_owned()),
                ..snapshot(ready())
            }),
        },
    );
    key(&mut application, KeyCode::Char('c'));
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::Check]);
}

#[test]
fn the_release_notes_scroll_by_the_page() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    let before = screen(&application, 140, 12);
    assert!(
        before.contains("Automated cross-platform updates"),
        "{before}"
    );
    key(&mut application, KeyCode::PageDown);
    let after = screen(&application, 140, 12);
    assert!(
        !after.contains("Automated cross-platform updates"),
        "{after}"
    );
    key(&mut application, KeyCode::PageUp);
    assert!(
        screen(&application, 140, 12).contains("Automated cross-platform updates"),
        "{}",
        screen(&application, 140, 12)
    );
}

#[test]
fn release_notes_render_markdown_safely_and_open_web_links_on_click() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    type_terminal_text(&mut application, "/update");
    key(&mut application, KeyCode::Enter);
    assert!(
        application
            .take_update_asks()
            .contains(&UpdateAsk::ReleaseNotes(TARGET.to_owned()))
    );
    let commit_url = "https://github.com/jake-tucker/shaman/commit/abc1234";
    let image_url = "https://example.test/shot.png";
    let compare_url = "https://github.com/jake-tucker/shaman/compare/v0.5.3...v0.6.0";
    answer(
        &mut application,
        UpdateAnswer::ReleaseNotes {
            target: TARGET.to_owned(),
            notes: Ok(ReleaseNotesResponse {
                entries: vec![ReleaseNoteEntry {
                    version: TARGET.to_owned(),
                    tag: format!("v{TARGET}"),
                    published_at: Some(SessionTimestamp(1_796_342_400_000)),
                    markdown: format!(
                        "### Features\n\
                         - **desktop**: Render `markdown` ([abc1234]({commit_url}))\n\
                         - [Bad](javascript:alert(1)) and ![Shot]({image_url})\n\
                         - Raw <!-- secret --><span>hi</span> and \u{202E}clean&#x200B;text"
                    ),
                }],
                release_url: RELEASE_URL.to_owned(),
                compare_url: compare_url.to_owned(),
                truncated: true,
            }),
        },
    );

    let buffer = rendered_application_buffer(&application, 140, 32);
    let shown = buffer_rows(&buffer).join("\n");
    for expected in [
        "Features",
        "desktop: Render markdown (abc1234)",
        "Bad (javascript:alert(1)) and [image: Shot ↗]",
        "Raw hi and cleantext",
        compare_url,
        RELEASE_URL,
    ] {
        assert!(shown.contains(expected), "{expected:?} in:\n{shown}");
    }
    for forbidden in [
        "**desktop**",
        "`markdown`",
        "[abc1234](",
        "[Added]",
        "secret",
        "<span>",
        "\u{202E}",
        "\u{200B}",
    ] {
        assert!(!shown.contains(forbidden), "{forbidden:?} in:\n{shown}");
    }

    let commit_at = text_position(&buffer, "abc1234");
    assert_eq!(
        left_click_at(&mut application, commit_at),
        ApplicationTransition::OpenHyperlink(commit_url.to_owned())
    );
    let buffer = rendered_application_buffer(&application, 140, 32);
    let image_at = text_position(&buffer, "Shot");
    assert_eq!(
        left_click_at(&mut application, image_at),
        ApplicationTransition::OpenHyperlink(image_url.to_owned())
    );
    let buffer = rendered_application_buffer(&application, 140, 32);
    let bad_at = text_position(&buffer, "Bad");
    assert_eq!(
        left_click_at(&mut application, bad_at),
        ApplicationTransition::Continue,
        "non-web links must not open"
    );
    let buffer = rendered_application_buffer(&application, 140, 32);
    let compare_at = text_position(&buffer, compare_url);
    assert_eq!(
        left_click_at(&mut application, compare_at),
        ApplicationTransition::OpenHyperlink(compare_url.to_owned())
    );
    let buffer = rendered_application_buffer(&application, 140, 32);
    let release_at = text_position(&buffer, RELEASE_URL);
    assert_eq!(
        left_click_at(&mut application, release_at),
        ApplicationTransition::OpenHyperlink(RELEASE_URL.to_owned())
    );
}

#[test]
fn the_release_notes_scroll_with_the_mouse_wheel() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    open_update(&mut application);
    let buffer = rendered_application_buffer(&application, 140, 12);
    let before = buffer_rows(&buffer).join("\n");
    assert!(
        before.contains("Automated cross-platform updates"),
        "{before}"
    );
    let over_notes = text_position(&buffer, "Automated");

    let wheel = |application: &mut Application, kind| {
        application
            .handle_terminal_event(Event::Mouse(MouseEvent {
                kind,
                column: over_notes.0,
                row: over_notes.1,
                modifiers: KeyModifiers::NONE,
            }))
            .expect("wheel over release notes");
    };
    wheel(&mut application, MouseEventKind::ScrollDown);
    let after_down = screen(&application, 140, 12);
    assert!(
        !after_down.contains("Automated cross-platform updates"),
        "wheel down scrolls the notes:\n{after_down}"
    );
    wheel(&mut application, MouseEventKind::ScrollUp);
    let after_up = screen(&application, 140, 12);
    assert!(
        after_up.contains("Automated cross-platform updates"),
        "wheel up scrolls back:\n{after_up}"
    );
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
        db_existed: None,
        rollback_notice: None,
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
    answer(&mut application, journal_read(ApplyPhase::Replacing, true));
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::PollJournal]);
    let shown = screen(&application, 120, 30);
    for said in [
        " Updating Shaman to v0.6.0 ",
        "✓ Stopping local server…",
        "✓ Snapshotting session database…",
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

fn journal_read(phase: ApplyPhase, helper_running: bool) -> UpdateAnswer {
    UpdateAnswer::Journal(Box::new(JournalReading {
        journal: Some(journal(phase)),
        helper_running,
    }))
}

/// How the TUI hands over, where it left for the new build.
fn handed_over(application: &Application) -> Option<ApplyOrigin> {
    match application.update_handoff()? {
        RunEnd::Updated { handoff, .. } => Some(handoff.origin),
        RunEnd::Left => None,
    }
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
    assert_eq!(
        answers_as(&mut application, "shaman@v2").expect("the new build answers"),
        ApplicationTransition::Exit,
        "the TUI leaves to hand over to the new build"
    );
    assert_eq!(handed_over(&application), Some(ApplyOrigin::Asked));
    let Some(RunEnd::Updated { installed, .. }) = application.update_handoff() else {
        panic!("the TUI hands over");
    };
    assert_eq!(
        installed,
        Some(PathBuf::from("shaman")),
        "to the installed shaman the updater named"
    );
}

#[test]
fn a_peer_tui_leaves_cleanly_once_the_server_is_another_build() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(applying()));
    assert!(screen(&application, 120, 30).contains("Updating Shaman to v0.6.0"));
    server_goes(&mut application);
    assert_eq!(
        answers_as(&mut application, "shaman@v2").expect("the new build answers"),
        ApplicationTransition::Exit
    );
    assert_eq!(handed_over(&application), Some(ApplyOrigin::Heard));
}

#[test]
fn a_tui_that_hears_the_new_build_before_the_journal_hands_over_once_the_journal_names_it() {
    // The Server's loss and its answering as the new build are heard before the journal its loss asked for.
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    server_goes(&mut application);
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::ReadJournal]);
    assert_eq!(
        answers_as(&mut application, "shaman@v2").expect("the new build answers"),
        ApplicationTransition::Continue,
        "with no apply watched yet, nothing is handed over"
    );
    assert_eq!(handed_over(&application), None);
    let landed = |target: &str| {
        ApplicationEvent::Update(UpdateAnswer::Journal(Box::new(JournalReading {
            journal: Some(ApplyJournal {
                target_identity: Some(target.to_owned()),
                ..journal(ApplyPhase::Starting)
            }),
            helper_running: true,
        })))
    };
    assert_eq!(
        application
            .handle_event(landed("shaman@v3"))
            .expect("a journal naming another build"),
        ApplicationTransition::Continue
    );
    assert_eq!(
        application
            .handle_event(landed("shaman@v2"))
            .expect("the journal naming the build answering"),
        ApplicationTransition::Exit
    );
    assert_eq!(handed_over(&application), Some(ApplyOrigin::Heard));
}

#[test]
fn a_peer_that_missed_the_apply_finds_it_in_the_journal_and_leaves_cleanly() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    server_goes(&mut application);
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::ReadJournal]);
    answer(&mut application, journal_read(ApplyPhase::Stopping, true));
    assert!(screen(&application, 120, 30).contains("Updating Shaman to v0.6.0"));
    assert_eq!(
        answers_as(&mut application, "shaman@v2").expect("the new build answers"),
        ApplicationTransition::Exit
    );
    assert_eq!(handed_over(&application), Some(ApplyOrigin::Heard));
}

#[test]
fn another_build_answering_with_no_apply_watched_hands_over_to_nothing() {
    let (mut application, _workspace) = connected();
    server_goes(&mut application);
    application.take_update_asks();
    answer(&mut application, UpdateAnswer::Journal(Box::default()));
    assert_ne!(
        answers_as(&mut application, "shaman@v2").expect("another build answers"),
        ApplicationTransition::Exit
    );
    assert_eq!(handed_over(&application), None);
    let left = application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::AnotherRelease(
            shaman::managed_client::AnotherRelease::Updated,
        )))
        .expect_err("with no apply watched, the TUI names the side to update");
    assert_eq!(left.to_string(), "Shaman was updated. Run `shaman` again.");
    assert_eq!(handed_over(&application), None);
}

#[test]
fn a_helper_that_died_lets_the_reconnect_overlay_stand() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    confirm_apply(&mut application);
    answer(&mut application, UpdateAnswer::Applying);
    answer(&mut application, journal_read(ApplyPhase::Replacing, true));
    server_goes(&mut application);
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(
            shaman::protocol::Outlook::Local,
        ))
        .expect("the grace elapses");
    assert!(screen(&application, 120, 30).contains("Updating Shaman to v0.6.0"));
    answer(&mut application, journal_read(ApplyPhase::Replacing, false));
    let shown = screen(&application, 120, 30);
    assert!(!shown.contains("Updating Shaman to v0.6.0"), "{shown}");
    assert!(shown.contains("Reconnecting"), "{shown}");
}

#[test]
fn a_refused_apply_says_why_in_update() {
    let (mut application, _workspace) = connected();
    push(&mut application, snapshot(ready()));
    confirm_apply(&mut application);
    application.take_update_asks();
    answer(
        &mut application,
        UpdateAnswer::Refused {
            ask: UpdateAsk::Apply,
            message: "An update to v0.6.0 is already being applied".to_owned(),
        },
    );
    let shown = screen(&application, 140, 32);
    assert!(!shown.contains("Updating Shaman to v0.6.0"), "{shown}");
    assert!(
        shown.contains(" Software update "),
        "/update stands again: {shown}"
    );
    assert!(
        shown.contains("An update to v0.6.0 is already being"),
        "{shown}"
    );
}

#[test]
fn keys_for_what_update_does_not_offer_do_nothing() {
    for state in [
        UpdateState::Downloading {
            release: release(),
            bytes_downloaded: 1,
            total_bytes: 2,
        },
        UpdateState::Checking,
    ] {
        let (mut application, _workspace) = connected();
        push(&mut application, snapshot(state.clone()));
        open_update(&mut application);
        key(&mut application, KeyCode::Char('c'));
        key(&mut application, KeyCode::Char('s'));
        assert!(application.take_update_asks().is_empty(), "{state:?}");
        if matches!(state, UpdateState::Downloading { .. }) {
            assert!(
                !screen(&application, 140, 32).contains("Checking GitHub Releases…"),
                "no check said under way mid-download"
            );
        }
    }
    let (mut application, _workspace) = connected();
    push(
        &mut application,
        UpdateSnapshot {
            eligibility: UpdateEligibility::DevBuild,
            ..snapshot(UpdateState::Idle {
                last_checked_at: None,
            })
        },
    );
    open_update(&mut application);
    key(&mut application, KeyCode::Char('c'));
    assert!(application.take_update_asks().is_empty());
}

#[test]
fn a_check_says_it_is_under_way_until_answered() {
    let (mut application, _workspace) = connected();
    push(
        &mut application,
        snapshot(UpdateState::UpToDate {
            checked_at: SessionTimestamp(0),
        }),
    );
    open_update(&mut application);
    key(&mut application, KeyCode::Char('c'));
    assert_eq!(application.take_update_asks(), vec![UpdateAsk::Check]);
    assert!(screen(&application, 140, 32).contains("Checking GitHub Releases…"));
    answer(
        &mut application,
        UpdateAnswer::Refused {
            ask: UpdateAsk::Check,
            message: "GitHub Releases did not answer".to_owned(),
        },
    );
    let shown = screen(&application, 140, 32);
    assert!(!shown.contains("Checking GitHub Releases…"), "{shown}");
    assert!(shown.contains("GitHub Releases did not answer"), "{shown}");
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
    assert!(application.take_update_asks().contains(&UpdateAsk::Read));

    let notice = Uuid::from_u128(9);
    answer(
        &mut application,
        UpdateAnswer::Standing {
            ask: UpdateAsk::Read,
            snapshot: Box::new(UpdateSnapshot {
                rollback_notice: Some(RollbackNotice {
                    id: notice,
                    attempted_version: TARGET.to_owned(),
                    restored_version: "0.5.3".to_owned(),
                    reason: "v0.6.0 never became ready".to_owned(),
                    log_path: PathBuf::from("state").join("update.log"),
                }),
                ..snapshot(failed(false))
            }),
        },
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
    // The log it points at is named in `/update`.
    open_update(&mut application);
    let shown = screen(&application, 140, 32);
    assert!(
        shown.contains(
            &PathBuf::from("state")
                .join("update.log")
                .display()
                .to_string()
        ),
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
        "Source control",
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
    for pressed in [KeyCode::Enter, KeyCode::Char(' ')] {
        let (mut application, _workspace) = connected();
        type_terminal_text(&mut application, "/settings");
        key(&mut application, KeyCode::Enter);
        key(&mut application, KeyCode::Down);
        let transition = key(&mut application, pressed);
        assert!(
            matches!(
                transition,
                ApplicationTransition::MutateSetting {
                    mutation: shaman::protocol::SettingMutation::UpdatesMode { .. },
                    ..
                }
            ),
            "{pressed:?}: {transition:?}"
        );
    }
}
