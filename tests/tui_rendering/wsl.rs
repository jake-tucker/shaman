//! Cross-platform TUI rendering and interaction tests for Windows WSL2
//! management (`/wsl`), the Windows `/pair` WSL2 shortcut, the Windows
//! Onboarding Step 1 escape hatch, `[unreachable]` WSL2 Remote displays &
//! explicit wake-intent retry, and complete macOS/Linux absence regressions
//! (Spec #1034 Sections 5, 7, 8; Issue #1040).

use std::time::Duration;

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        EffectiveSettings, Outlook, SoftwareFallbackTier, UnreachableReason,
        wsl::{
            WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState,
            WslIdentityConsentDecision, WslIdentityConsentKind, WslIdentityConsentPrompt,
            WslIdentityConsentTarget, WslPostSetupHandoff, WslSetupOutcome, WslSetupPhase,
            WslSetupRequest, WslSnapshot, WslStoppedKind, WslUpdateInfo, WslUpdateRequest,
        },
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, Platform,
        SemanticCommandId, TerminalFacts, WslAnswer, WslAsk,
    },
};

use crate::tui_rendering::support::{
    application_looking_at_studio, connected_application, deliver_settings, fixture_instance_id,
    grace_elapses, key, left_click_at, ready_health, rendered_application_buffer,
    rendered_application_rows_at, studio_stops_answering_because, text_position,
    type_terminal_text, workspace_dir,
};

fn win_snapshot(host: WslHostState, distros: Vec<WslDistroSnapshot>) -> WslSnapshot {
    WslSnapshot {
        supported: !matches!(host, WslHostState::Unsupported),
        channel: "release".to_owned(),
        windows_version: "0.6.0".to_owned(),
        release_build: true,
        host,
        distros,
    }
}

fn distro(name: &str, state: WslDistroState) -> WslDistroSnapshot {
    WslDistroSnapshot {
        name: name.to_owned(),
        wsl_version: 2,
        is_default: false,
        state,
        remote_name: None,
        vsock_port: None,
        linux_executable: None,
        paired_back: false,
        update: None,
        last_setup: None,
        last_update: None,
    }
}

fn push_wsl(application: &mut Application, snapshot: WslSnapshot) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::WslStatus(
            Box::new(snapshot),
        )))
        .expect("deliver WSL snapshot");
}

fn press_with(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle key")
}

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    press_with(application, code, KeyModifiers::NONE)
}

fn screen(application: &Application) -> String {
    rendered_application_rows_at(application, 108, 28).join("\n")
}

#[test]
fn wsl_from_remote_access_is_windows_only_and_escape_returns_to_settings() {
    let dir = workspace_dir();
    for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
        let mut app = connected_application(dir.path()).with_platform(platform);
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteAccessOpen,
        )))
        .unwrap();
        let _ = app.take_wsl_asks();
        let windows = platform == Platform::Windows;
        let settings = screen(&app);
        assert_eq!(settings.contains("w WSL"), windows, "{settings}");
        press(&mut app, KeyCode::Char('w'));
        if windows {
            assert_eq!(app.take_wsl_asks(), vec![WslAsk::Read { refresh: true }]);
            press(&mut app, KeyCode::Esc);
        } else {
            assert!(app.take_wsl_asks().is_empty());
        }
        assert!(screen(&app).contains("p peers and identity"));
    }
}

#[test]
fn wsl_command_opens_overlay_on_windows_and_shows_host_states_and_one_click_setup() {
    let dir = workspace_dir();
    let mut app = connected_application(dir.path()).with_platform(Platform::Windows);
    let _ = app.take_wsl_asks();

    // Typing `/wsl` shows completion and opens `/wsl` on Enter.
    type_terminal_text(&mut app, "/wsl");
    let completion_screen = screen(&app);
    assert!(
        completion_screen.contains("/wsl") && completion_screen.contains("WSL distros"),
        "expected /wsl in Windows slash completion: {completion_screen}"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.take_wsl_asks(), vec![WslAsk::Read { refresh: true }]);

    // Host state: NotInstalled -> `wsl --install`, copyable with `c`.
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::NotInstalled {
                detail: "wsl.exe missing".to_owned(),
            },
            vec![],
        ),
    );
    let s = screen(&app);
    assert!(s.contains("wsl --install"), "{s}");
    assert_eq!(
        press(&mut app, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard("wsl --install".to_owned().into())
    );

    // Host state: LegacyInboxWsl -> `wsl --update`.
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::LegacyInboxWsl {
                detail: "legacy inbox".to_owned(),
            },
            vec![],
        ),
    );
    assert!(screen(&app).contains("wsl --update"));

    // Host state: NoDistros -> `wsl --install -d Ubuntu`.
    push_wsl(
        &mut app,
        win_snapshot(WslHostState::NoDistros { wsl_version: None }, vec![]),
    );
    assert!(screen(&app).contains("wsl --install -d Ubuntu"));

    // Host state: Ready with WSL2 ReadyToSetup + WSL1 UnsupportedWsl1.
    let mut ubuntu = distro("Ubuntu", WslDistroState::ReadyToSetup);
    ubuntu.is_default = true;
    let mut legacy = distro("Legacy", WslDistroState::UnsupportedWsl1);
    legacy.wsl_version = 1;
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready {
                wsl_version: Some("2.4.11.0".to_owned()),
            },
            vec![ubuntu, legacy],
        ),
    );
    let ready_screen = screen(&app);
    assert!(ready_screen.contains("Ubuntu *"), "{ready_screen}");
    assert!(ready_screen.contains("[Set up]"), "{ready_screen}");
    assert!(ready_screen.contains("[Options]"), "{ready_screen}");

    // True one-click setup: Enter immediately starts setup with defaults.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            pair_back: true,
            ..WslSetupRequest::default()
        })]
    );

    // Secondary options toggle (`o`) lets user set custom remote name and opt out of pair-back.
    press(&mut app, KeyCode::Char('o'));
    let opts_screen = screen(&app);
    assert!(opts_screen.contains("Remote name:"), "{opts_screen}");
    assert!(
        opts_screen.contains("[x] Pair back to Windows"),
        "{opts_screen}"
    );
    type_terminal_text(&mut app, "dev-wsl");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' ')); // toggle pair-back off
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: Some("dev-wsl".to_owned()),
            pair_back: false,
            windows_remote_name: None,
            ..WslSetupRequest::default()
        })]
    );

    // Move down to WSL1 distro -> shows wsl --set-version guidance and `c` copies it.
    press(&mut app, KeyCode::Down);
    let wsl1_screen = screen(&app);
    assert!(
        wsl1_screen.contains("wsl --set-version Legacy 2"),
        "{wsl1_screen}"
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard("wsl --set-version Legacy 2".to_owned().into())
    );
}

#[test]
fn wsl_identity_consent_confirmations_and_post_setup_handoff_work_end_to_end() {
    let dir = workspace_dir();
    let mut app = connected_application(dir.path()).with_platform(Platform::Windows);
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::WslOpen,
    )))
    .expect("open /wsl");
    let _ = app.take_wsl_asks();

    // 1. WSL2 distro identity consent: defaults focus to Cancel, shows distro & virtual disk.
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro(
                "Ubuntu",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent {
                        prompt: WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WslDistro,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: "Ubuntu".to_owned(),
                            tier: SoftwareFallbackTier::File,
                            hardware_backend: None,
                            cause: "WSL2 does not expose a TPM to Linux distros".to_owned(),
                            remediation: None,
                        },
                    },
                },
            )],
        ),
    );
    let consent_screen = screen(&app);
    assert!(
        consent_screen.contains("Identity key for WSL2 distro Ubuntu"),
        "{consent_screen}"
    );
    assert!(consent_screen.contains("virtual disk"), "{consent_screen}");
    assert!(
        consent_screen.contains("[Cancel]") && consent_screen.contains("[Use owner-only file]"),
        "{consent_screen}"
    );

    // Moving focus to Allow and pressing Enter approves WSL2 distro consent.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: Some(SoftwareFallbackTier::File),
            },
        }]
    );

    // 2. Separate Windows host consent: resets focus to Cancel, names "this Windows server".
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro(
                "Ubuntu",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent {
                        prompt: WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WindowsHost,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: "Ubuntu".to_owned(),
                            tier: SoftwareFallbackTier::File,
                            hardware_backend: None,
                            cause: "no TPM on this Windows host".to_owned(),
                            remediation: None,
                        },
                    },
                },
            )],
        ),
    );
    let win_consent_screen = screen(&app);
    assert!(
        win_consent_screen.contains("Identity key for this Windows server"),
        "{win_consent_screen}"
    );
    // Enter without moving focus cancels (guarded Cancel default!).
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WindowsHost,
                allow_tier: None,
            },
        }]
    );

    // 3. Setup completes with zero enabled available providers and missing login PATH -> handoff!
    let mut completed = distro("Ubuntu", WslDistroState::PairedRunning);
    completed.remote_name = Some("ubuntu".to_owned());
    completed.paired_back = true;
    completed.update = Some(WslUpdateInfo {
        update_available: true,
        installed_version: Some("0.5.0".to_owned()),
        target_version: Some("0.6.0".to_owned()),
        protocol_behind: false,
        manual_guidance: None,
    });
    completed.last_setup = Some(WslSetupOutcome::Completed {
        handoff: WslPostSetupHandoff {
            distro: "Ubuntu".to_owned(),
            remote_name: "ubuntu".to_owned(),
            paired_back: true,
            pair_back_error: None,
            linux_executable: "/home/u/.local/bin/shaman".to_owned(),
            on_login_path: false,
            wsl_command: "wsl -d Ubuntu -- ~/.local/bin/shaman".to_owned(),
            enabled_available_providers: Some(0),
            has_ready_provider: false,
            provider_probe_error: None,
        },
    });
    push_wsl(
        &mut app,
        win_snapshot(WslHostState::Ready { wsl_version: None }, vec![completed]),
    );
    let handoff_screen = screen(&app);
    assert!(
        handoff_screen.contains("wsl -d Ubuntu -- ~/.local/bin/shaman"),
        "{handoff_screen}"
    );
    assert!(handoff_screen.contains("PATH"), "{handoff_screen}");
    assert!(
        handoff_screen.contains("[Switch outlook to ubuntu]") && handoff_screen.contains("[Done]"),
        "{handoff_screen}"
    );

    // Pressing Enter activates primary action: Switch outlook to ubuntu!
    let transition = press(&mut app, KeyCode::Enter);
    match transition {
        ApplicationTransition::TurnOutlook { outlook, .. } => {
            assert_eq!(outlook, Outlook::Remote("ubuntu".to_owned()));
        }
        other => panic!("expected TurnOutlook to ubuntu, got {other:?}"),
    }

    // Re-open `/wsl` and verify guarded Update and Remove confirmations default to Cancel.
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::WslOpen,
    )))
    .expect("reopen /wsl");
    let _ = app.take_wsl_asks();
    let paired_screen = screen(&app);
    assert!(
        paired_screen.contains("update available"),
        "quiet update available badge shown: {paired_screen}"
    );
    // Focus Update (index 1: Switch outlook, Update, Remove) and press Enter -> guarded modal.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    let confirm_update = screen(&app);
    assert!(
        confirm_update.contains("Update Shaman in Ubuntu?"),
        "{confirm_update}"
    );
    // Enter cancels because Cancel is focused by default.
    press(&mut app, KeyCode::Enter);
    assert!(app.take_wsl_asks().is_empty());

    // Open Update again, move focus to Confirm, press Enter -> dispatches UpdateDistro.
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::UpdateDistro {
            distro: "Ubuntu".to_owned(),
            request: WslUpdateRequest { yes: true },
        }]
    );

    // Focus Remove (index 2) -> guarded confirmation explaining non-destructive disconnect.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    let confirm_remove = screen(&app);
    assert!(confirm_remove.contains("untouched"), "{confirm_remove}");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::RemoveDistro {
            distro: "Ubuntu".to_owned(),
        }]
    );

    // PairedStopped distros show Start, Update, Remove and clear stopped reason.
    let stopped = distro(
        "Debian",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::ExternallyStopped,
        },
    );
    push_wsl(
        &mut app,
        win_snapshot(WslHostState::Ready { wsl_version: None }, vec![stopped]),
    );
    let stopped_screen = screen(&app);
    assert!(stopped_screen.contains("WSL shut down"), "{stopped_screen}");
    assert!(stopped_screen.contains("[Start]"), "{stopped_screen}");
    assert!(stopped_screen.contains("[Update]"), "{stopped_screen}");
    assert!(stopped_screen.contains("[Remove]"), "{stopped_screen}");
    // Pressing Enter activates Start immediately.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::StartDistro {
            distro: "Debian".to_owned(),
        }]
    );

    // Broken distro with KeyMismatch shows Set up again + Remove; DistroMissing shows Remove only.
    let broken_key = distro(
        "Fedora",
        WslDistroState::Broken {
            reason: WslBrokenReason::KeyMismatch {
                detail: "fingerprint changed".to_owned(),
            },
        },
    );
    let broken_missing = distro(
        "Missing",
        WslDistroState::Broken {
            reason: WslBrokenReason::DistroMissing,
        },
    );
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![broken_key, broken_missing],
        ),
    );
    let broken_screen = screen(&app);
    assert!(broken_screen.contains("[Set up again]"), "{broken_screen}");
    assert!(broken_screen.contains("[Remove]"), "{broken_screen}");
    press(&mut app, KeyCode::Down);
    let missing_screen = screen(&app);
    assert!(
        !missing_screen.contains("[Set up again]"),
        "{missing_screen}"
    );
    assert!(missing_screen.contains("[Remove]"), "{missing_screen}");
}

#[test]
fn pair_overlay_shows_wsl_shortcut_on_windows_and_jumps_to_wsl() {
    let dir = workspace_dir();
    let mut app = connected_application(dir.path()).with_platform(Platform::Windows);
    crate::support::drawn::access_snapshot(&mut app);
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::PairOpen,
    )))
    .expect("open /pair");
    let _ = app.take_wsl_asks();

    let pair_screen = screen(&app);
    assert!(
        pair_screen.contains("Set up a WSL2 distro…"),
        "Windows /pair must offer the compact WSL2 shortcut: {pair_screen}"
    );

    // Clicking the shortcut jumps straight into `/wsl`.
    let buffer = rendered_application_buffer(&app, 108, 28);
    let pos = text_position(&buffer, "Set up a WSL2 distro…");
    left_click_at(&mut app, pos);
    assert_eq!(app.take_wsl_asks(), vec![WslAsk::Read { refresh: true }]);
    assert!(screen(&app).contains("WSL2 distros"));

    // Close `/wsl`, reopen `/pair`, and verify Ctrl+W jumps to `/wsl` too.
    press(&mut app, KeyCode::Esc);
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::PairOpen,
    )))
    .expect("reopen /pair");
    press_with(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(app.take_wsl_asks(), vec![WslAsk::Read { refresh: true }]);
    assert!(screen(&app).contains("WSL2 distros"));
}

#[test]
fn windows_onboarding_step_1_escape_hatch_marks_onboarded_and_opens_wsl() {
    let dir = workspace_dir();
    let mut app =
        Application::new(dir.path(), TerminalFacts::default()).with_platform(Platform::Windows);
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
        ready_health(fixture_instance_id(), 42_424).with_onboarded(false),
    )))
    .expect("connect unonboarded");
    deliver_settings(&mut app, EffectiveSettings::default());
    let _ = app.take_wsl_asks();

    // Without detected WSL2 distros, the escape hatch is absent.
    let before = screen(&app);
    assert!(before.contains("Step 1 of 4"), "{before}");
    assert!(
        !before.contains("Using providers in WSL2?"),
        "escape hatch waits until WSL2 distros are detected: {before}"
    );

    // Deliver a WSL2 snapshot with a WSL2 distro -> quiet escape hatch appears, step count unchanged.
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro("Ubuntu", WslDistroState::ReadyToSetup)],
        ),
    );
    let with_wsl = screen(&app);
    assert!(
        with_wsl.contains("Step 1 of 4"),
        "must not add an extra onboarding step: {with_wsl}"
    );
    assert!(
        with_wsl.contains("Using providers in WSL2?")
            && with_wsl.contains("Skip local onboarding and set up WSL2"),
        "quiet escape hatch must appear on Windows Onboarding Step 1: {with_wsl}"
    );

    // Activating the escape hatch marks local onboarding handled and opens `/wsl`.
    let transition = press(&mut app, KeyCode::Char('w'));
    assert_eq!(transition, ApplicationTransition::MarkOnboarded);
    assert_eq!(app.take_wsl_asks(), vec![WslAsk::Read { refresh: true }]);
    let after = screen(&app);
    assert!(after.contains("WSL2 distros"), "{after}");
    assert!(!after.contains("Step 1 of 4"), "{after}");
}

#[test]
fn wsl_command_pair_shortcut_and_onboarding_escape_hatch_are_absent_on_macos_and_linux() {
    for platform in [Platform::MacOs, Platform::Linux] {
        let dir = workspace_dir();
        let mut app =
            Application::new(dir.path(), TerminalFacts::default()).with_platform(platform);
        app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424).with_onboarded(false),
        )))
        .expect("connect");
        deliver_settings(&mut app, EffectiveSettings::default());

        // Even if a WSL snapshot arrived, Onboarding Step 1 never shows the WSL escape hatch.
        push_wsl(
            &mut app,
            win_snapshot(
                WslHostState::Ready { wsl_version: None },
                vec![distro("Ubuntu", WslDistroState::ReadyToSetup)],
            ),
        );
        let onboarding_screen = screen(&app);
        assert!(
            !onboarding_screen.contains("Using providers in WSL2?"),
            "Onboarding escape hatch must be absent on {platform:?}: {onboarding_screen}"
        );
        assert_eq!(
            press(&mut app, KeyCode::Char('w')),
            ApplicationTransition::Continue,
            "w must not open WSL on {platform:?}"
        );
        assert!(app.take_wsl_asks().is_empty());

        // Dismiss Onboarding so we can test `/wsl` and `/pair`.
        press(&mut app, KeyCode::Esc);

        // `/wsl` is absent from completions and refused as an unknown command.
        type_terminal_text(&mut app, "/wsl");
        let completion_screen = screen(&app);
        assert!(
            !completion_screen.contains("WSL distros") && !completion_screen.contains("│/wsl"),
            "/wsl must be absent from slash completions on {platform:?}: {completion_screen}"
        );
        // Dismiss any fuzzy completion popup and submit `/wsl` directly.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
        let after_submit = screen(&app);
        assert!(
            after_submit.contains("Unknown command /wsl"),
            "/wsl must be treated as unknown on {platform:?}: {after_submit}"
        );
        assert!(app.take_wsl_asks().is_empty());

        // `/pair` omits the WSL2 shortcut completely and Ctrl+W does nothing.
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::PairOpen,
        )))
        .expect("open /pair");
        let pair_screen = screen(&app);
        assert!(
            !pair_screen.contains("Set up a WSL2 distro"),
            "/pair WSL shortcut must be absent on {platform:?}: {pair_screen}"
        );
        press_with(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert!(app.take_wsl_asks().is_empty());
        assert!(!screen(&app).contains("WSL2 distros"));
    }
}

#[test]
fn unreachable_wsl_remote_shows_clear_copy_and_try_again_dispatches_explicit_retry() {
    let cases = [
        (
            UnreachableReason::WslDistroMissing {
                distro: "Ubuntu".to_owned(),
            },
            "WSL distro Ubuntu is no longer registered",
        ),
        (
            UnreachableReason::WslServerStopped {
                distro: "Ubuntu".to_owned(),
            },
            "Shaman inside WSL distro Ubuntu was stopped manually",
        ),
        (
            UnreachableReason::WslDistroStopped {
                distro: "Debian".to_owned(),
            },
            "WSL distro Debian is stopped; try again to wake it",
        ),
        (
            UnreachableReason::WslUnavailable {
                detail: "wsl.exe missing".to_owned(),
            },
            "WSL is unavailable on this machine: wsl.exe missing",
        ),
    ];

    for (reason, expected_fragment) in cases {
        let mut app = application_looking_at_studio().with_platform(Platform::Windows);
        studio_stops_answering_because(&mut app, 2, Duration::from_secs(5), Some(reason));
        grace_elapses(&mut app, Outlook::Remote("studio".to_owned()));

        let rendered = screen(&app);
        assert!(
            rendered.contains(expected_fragment),
            "expected {expected_fragment:?} in unreachable view:\n{rendered}"
        );
        assert!(
            rendered.contains("Try again"),
            "Try again affordance must be shown:\n{rendered}"
        );

        // Explicit user "Try again" triggers RetryCatalogOrigin (which shaman-client-runtime
        // carries out by sending POST /v1/pairing/remotes/<name>/health?wake=true before SSE).
        let transition = app
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::RemoteRetry,
            )))
            .expect("invoke RemoteRetry");
        match transition {
            ApplicationTransition::RetryCatalogOrigin(request) => {
                assert_eq!(request.outlook(), &Outlook::Remote("studio".to_owned()));
            }
            other => panic!("expected RetryCatalogOrigin for explicit wake retry, got {other:?}"),
        }
    }

    // Also verify keyboard Ctrl+X R invokes explicit wake retry on a stopped WSL2 remote.
    let mut app = application_looking_at_studio().with_platform(Platform::Windows);
    studio_stops_answering_because(
        &mut app,
        1,
        Duration::from_secs(5),
        Some(UnreachableReason::WslDistroStopped {
            distro: "Ubuntu".to_owned(),
        }),
    );
    grace_elapses(&mut app, Outlook::Remote("studio".to_owned()));
    press_with(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
    let transition = key(&mut app, KeyCode::Char('r'));
    assert!(
        matches!(transition, ApplicationTransition::RetryCatalogOrigin(ref req) if req.outlook() == &Outlook::Remote("studio".to_owned())),
        "Ctrl+X R must dispatch RetryCatalogOrigin, got {transition:?}"
    );
}

#[test]
fn identity_consent_submission_failure_is_visible_in_consent_modal() {
    let dir = workspace_dir();
    let mut app = connected_application(dir.path()).with_platform(Platform::Windows);
    let _ = app.take_wsl_asks();
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::WslOpen,
    )))
    .expect("open /wsl");
    let _ = app.take_wsl_asks();

    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro(
                "Ubuntu",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent {
                        prompt: WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WslDistro,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: "Ubuntu".to_owned(),
                            tier: SoftwareFallbackTier::File,
                            hardware_backend: None,
                            cause: "no TPM device in WSL2".to_owned(),
                            remediation: None,
                        },
                    },
                },
            )],
        ),
    );

    // Move focus to Allow and submit.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    let asks = app.take_wsl_asks();
    assert_eq!(asks.len(), 1);
    let ask = asks.into_iter().next().expect("consent ask");
    assert!(
        screen(&app).contains("Applying decision"),
        "submitting state should show while awaiting server reply"
    );

    // Server returns an error for the consent submission while the consent prompt stays open.
    app.handle_event(ApplicationEvent::Wsl(WslAnswer::Failed {
        ask,
        message: "consent token expired on server".to_owned(),
    }))
    .expect("handle failed consent answer");

    let rendered = screen(&app);
    assert!(
        rendered.contains("Identity key for WSL2 distro Ubuntu"),
        "consent modal must stay open on failure:\n{rendered}"
    );
    assert!(
        rendered.contains("consent token expired on server"),
        "consent submission error must be visible inside the consent modal:\n{rendered}"
    );
    assert!(
        rendered.contains("[Cancel]"),
        "buttons must return after submission fails so user can retry or cancel:\n{rendered}"
    );
}

#[test]
fn expanded_options_collapse_when_another_client_starts_setup_so_enter_cancels() {
    let dir = workspace_dir();
    let mut app = connected_application(dir.path()).with_platform(Platform::Windows);
    let _ = app.take_wsl_asks();
    app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
        SemanticCommandId::WslOpen,
    )))
    .expect("open /wsl");
    let _ = app.take_wsl_asks();

    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro("Ubuntu", WslDistroState::ReadyToSetup)],
        ),
    );
    // Expand inline setup options on Ubuntu.
    press(&mut app, KeyCode::Char('o'));
    let with_options = screen(&app);
    assert!(
        with_options.contains("Remote name:"),
        "options should be expanded:\n{with_options}"
    );

    // Another client starts setup on Ubuntu.
    push_wsl(
        &mut app,
        win_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![distro(
                "Ubuntu",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::InstallingBinary {
                        bytes_downloaded: None,
                        total_bytes: None,
                        detail: None,
                    },
                },
            )],
        ),
    );
    let setting_up = screen(&app);
    assert!(
        !setting_up.contains("Remote name:"),
        "options should collapse once distro leaves ReadyToSetup:\n{setting_up}"
    );
    assert!(
        setting_up.contains("[Cancel]"),
        "Cancel action must be offered while setting up:\n{setting_up}"
    );

    // Pressing Enter now cancels setup instead of hitting a stale options submit path.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.take_wsl_asks(),
        vec![WslAsk::CancelSetup {
            distro: "Ubuntu".to_owned(),
        }]
    );
}
