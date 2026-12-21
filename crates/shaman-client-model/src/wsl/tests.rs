use shaman_protocol::{
    SoftwareFallbackTier,
    update::{ManualGuidance, ManualReason},
    wsl::{
        WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState,
        WslIdentityConsentDecision, WslIdentityConsentKind, WslIdentityConsentPrompt,
        WslIdentityConsentTarget, WslPairBackRequest, WslPairBackResponse, WslPostSetupHandoff,
        WslSetupOutcome, WslSetupPhase, WslSetupRequest, WslSetupStartResponse, WslSnapshot,
        WslStoppedKind, WslUpdateInfo, WslUpdateOutcome, WslUpdateRequest, WslUpdateResponse,
    },
};

use super::*;
use crate::identity_copy::{FILE_RISK, SYSTEM_RISK, WSL_FILE_RISK};

fn base_snapshot(host: WslHostState, distros: Vec<WslDistroSnapshot>) -> WslSnapshot {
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

#[test]
fn host_states_surface_expected_guidance_commands() {
    let mut flow = WslFlow::default();
    assert_eq!(flow.host_reading(), WslHostReading::Loading);
    assert!(!flow.has_wsl2_distros());

    flow.hear(base_snapshot(WslHostState::Unsupported, vec![]));
    assert_eq!(flow.host_reading(), WslHostReading::Unsupported);
    assert_eq!(flow.host_reading().guidance_command(), None);

    flow.hear(base_snapshot(
        WslHostState::NotInstalled {
            detail: "wsl.exe not found".to_owned(),
        },
        vec![],
    ));
    match flow.host_reading() {
        WslHostReading::NotInstalled {
            command, detail, ..
        } => {
            assert_eq!(command, "wsl --install");
            assert_eq!(detail, "wsl.exe not found");
        }
        other => panic!("expected NotInstalled, got {other:?}"),
    }

    flow.hear(base_snapshot(
        WslHostState::LegacyInboxWsl {
            detail: "wslinfo missing".to_owned(),
        },
        vec![],
    ));
    match flow.host_reading() {
        WslHostReading::LegacyInboxWsl {
            command, detail, ..
        } => {
            assert_eq!(command, "wsl --update");
            assert_eq!(detail, "wslinfo missing");
        }
        other => panic!("expected LegacyInboxWsl, got {other:?}"),
    }

    flow.hear(base_snapshot(
        WslHostState::NoDistros {
            wsl_version: Some("2.4.11.0".to_owned()),
        },
        vec![],
    ));
    match flow.host_reading() {
        WslHostReading::NoDistros {
            command,
            wsl_version,
            ..
        } => {
            assert_eq!(command, "wsl --install -d Ubuntu");
            assert_eq!(wsl_version.as_deref(), Some("2.4.11.0"));
        }
        other => panic!("expected NoDistros, got {other:?}"),
    }

    let mut ubuntu = distro("Ubuntu", WslDistroState::ReadyToSetup);
    ubuntu.is_default = true;
    flow.hear(base_snapshot(
        WslHostState::Ready {
            wsl_version: Some("2.4.11.0".to_owned()),
        },
        vec![ubuntu],
    ));
    assert_eq!(
        flow.host_reading(),
        WslHostReading::Ready {
            wsl_version: Some("2.4.11.0".to_owned()),
        }
    );
    assert!(flow.has_wsl2_distros());
    assert_eq!(flow.selected_distro_name(), Some("Ubuntu"));
}

#[test]
fn every_per_distro_state_projects_expected_actions_badges_and_details() {
    let mut ready = distro("Ubuntu", WslDistroState::ReadyToSetup);
    ready.is_default = true;

    let setting_up = distro(
        "Debian",
        WslDistroState::SettingUp {
            phase: WslSetupPhase::InstallingBinary {
                bytes_downloaded: Some(50),
                total_bytes: Some(100),
                detail: Some("streaming binary".to_owned()),
            },
        },
    );

    let mut paired_running_one_way = distro("Fedora", WslDistroState::PairedRunning);
    paired_running_one_way.remote_name = Some("fedora".to_owned());
    paired_running_one_way.paired_back = false;
    paired_running_one_way.update = Some(WslUpdateInfo {
        update_available: true,
        installed_version: Some("0.5.0".to_owned()),
        target_version: Some("0.6.0".to_owned()),
        protocol_behind: false,
        manual_guidance: None,
    });

    let mut paired_running_both_ways = distro("Arch", WslDistroState::PairedRunning);
    paired_running_both_ways.remote_name = Some("arch".to_owned());
    paired_running_both_ways.paired_back = true;

    let dormant = distro(
        "Dormant",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant,
        },
    );
    let ext_stopped = distro(
        "ExtStopped",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::ExternallyStopped,
        },
    );
    let man_stopped = distro(
        "ManStopped",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::ManuallyStopped,
        },
    );

    let updating = distro(
        "UpdatingDistro",
        WslDistroState::Updating {
            phase: Some("replacing".to_owned()),
            detail: Some("swapping binary".to_owned()),
        },
    );

    let broken_missing = distro(
        "MissingDistro",
        WslDistroState::Broken {
            reason: WslBrokenReason::DistroMissing,
        },
    );
    let broken_binary = distro(
        "BinaryGone",
        WslDistroState::Broken {
            reason: WslBrokenReason::BinaryMissing {
                executable: "/home/u/.local/bin/shaman".to_owned(),
                detail: "ENOENT".to_owned(),
            },
        },
    );
    let broken_key = distro(
        "KeyChanged",
        WslDistroState::Broken {
            reason: WslBrokenReason::KeyMismatch {
                detail: "fingerprint mismatch".to_owned(),
            },
        },
    );
    let broken_revoked = distro(
        "RevokedDistro",
        WslDistroState::Broken {
            reason: WslBrokenReason::Revoked {
                detail: "peer removed".to_owned(),
            },
        },
    );

    let mut wsl1 = distro("LegacyUbuntu", WslDistroState::UnsupportedWsl1);
    wsl1.wsl_version = 1;

    let mut flow = WslFlow::default();
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![
            ready,
            setting_up,
            paired_running_one_way,
            paired_running_both_ways,
            dormant,
            ext_stopped,
            man_stopped,
            updating,
            broken_missing,
            broken_binary,
            broken_key,
            broken_revoked,
            wsl1,
        ],
    ));

    let readings = flow.distros();
    let by_name = |name: &str| {
        readings
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("missing distro {name}"))
    };

    assert_eq!(
        by_name("Ubuntu").actions,
        vec![WslDistroAction::SetUp, WslDistroAction::ToggleOptions]
    );

    let deb = by_name("Debian");
    assert!(deb.status_label.contains("50%"));
    assert_eq!(deb.actions, vec![WslDistroAction::CancelSetup]);

    let fed = by_name("Fedora");
    assert!(fed.update_available);
    assert!(
        fed.update_badge
            .as_deref()
            .is_some_and(|b| b.contains("update available"))
    );
    assert_eq!(
        fed.actions,
        vec![
            WslDistroAction::SwitchOutlook,
            WslDistroAction::Update,
            WslDistroAction::PairBack,
            WslDistroAction::Remove,
        ]
    );

    let arch = by_name("Arch");
    assert!(!arch.update_available);
    assert_eq!(
        arch.actions,
        vec![
            WslDistroAction::SwitchOutlook,
            WslDistroAction::Update,
            WslDistroAction::Remove,
        ]
    );

    for (name, expected_fragment) in [
        ("Dormant", "wakes on demand"),
        ("ExtStopped", "WSL shut down"),
        ("ManStopped", "Stopped manually"),
    ] {
        let stopped = by_name(name);
        assert!(
            stopped.status_label.contains(expected_fragment),
            "{name}: {}",
            stopped.status_label
        );
        assert_eq!(
            stopped.actions,
            vec![
                WslDistroAction::Start,
                WslDistroAction::Update,
                WslDistroAction::Remove,
            ]
        );
    }

    let upd = by_name("UpdatingDistro");
    assert!(upd.status_label.contains("Updating"));
    assert!(upd.actions.is_empty());

    let missing = by_name("MissingDistro");
    assert!(missing.status_label.contains("distro missing"));
    assert_eq!(missing.actions, vec![WslDistroAction::Remove]);

    for (name, fragment) in [
        ("BinaryGone", "binary missing"),
        ("KeyChanged", "identity key changed"),
        ("RevokedDistro", "pairing revoked"),
    ] {
        let broken = by_name(name);
        assert!(
            broken.status_label.contains(fragment),
            "{name}: {}",
            broken.status_label
        );
        assert_eq!(
            broken.actions,
            vec![WslDistroAction::SetUpAgain, WslDistroAction::Remove]
        );
    }

    let legacy = by_name("LegacyUbuntu");
    assert!(legacy.disabled);
    assert!(legacy.actions.is_empty());
    assert_eq!(
        legacy.copyable_command.as_deref(),
        Some("wsl --set-version LegacyUbuntu 2")
    );
    assert!(
        legacy
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("wsl --set-version LegacyUbuntu 2"))
    );
    assert!(flow.has_update_available());
    assert_eq!(flow.paired_wsl_remote_count(), 10);
}

#[test]
fn one_click_setup_uses_defaults_and_options_toggle_customizes_names_and_pair_back() {
    let mut flow = WslFlow::default();
    flow.open();
    assert_eq!(flow.take_asks(), vec![WslAsk::Read { refresh: true }]);

    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro("Ubuntu", WslDistroState::ReadyToSetup)],
    ));

    // True one-click setup without expanding options.
    assert!(!flow.options().expanded);
    assert!(flow.start_setup("Ubuntu"));
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: None,
            pair_back: true,
            windows_remote_name: None,
            ..WslSetupRequest::default()
        })]
    );

    // Expanding options allows custom remote names and opting out of pair-back.
    assert!(flow.toggle_options());
    assert!(flow.options().expanded);
    flow.options_mut().set_remote_name("work-ubuntu");
    flow.options_mut().toggle_pair_back();
    assert!(!flow.options().pair_back);
    flow.options_mut()
        .set_windows_remote_name("ignored-when-off");

    assert!(flow.start_setup("Ubuntu"));
    assert!(!flow.options().expanded, "starting setup collapses options");
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: Some("work-ubuntu".to_owned()),
            pair_back: false,
            windows_remote_name: None,
            ..WslSetupRequest::default()
        })]
    );

    // Re-enabling pair-back passes custom windows remote name.
    flow.options_mut().toggle_pair_back();
    flow.options_mut().set_windows_remote_name("win-host");
    assert!(flow.start_setup("Ubuntu"));
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: Some("work-ubuntu".to_owned()),
            pair_back: true,
            windows_remote_name: Some("win-host".to_owned()),
            ..WslSetupRequest::default()
        })]
    );
}

#[test]
fn cancellation_dispatches_cancel_ask_and_surfaces_cancelled_notice() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::Preflight,
            },
        )],
    ));
    assert!(flow.cancel_setup("Ubuntu"));
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::CancelSetup {
            distro: "Ubuntu".to_owned(),
        }]
    );

    let mut cancelled = distro("Ubuntu", WslDistroState::ReadyToSetup);
    cancelled.last_setup = Some(WslSetupOutcome::Cancelled);
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![cancelled],
    ));
    assert!(flow.handoff().is_none());
    assert!(
        flow.notice()
            .is_some_and(|n| n.message.contains("cancelled"))
    );
}

#[test]
fn identity_consent_separates_wsl_distro_from_windows_host_and_defaults_to_cancel() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    // 1. WSL2 distro file consent: names the distro and virtual disk, defaults focus to Cancel.
    let wsl_prompt = WslIdentityConsentPrompt {
        target: WslIdentityConsentTarget::WslDistro,
        kind: WslIdentityConsentKind::FallbackEligible,
        distro: "Ubuntu-24.04".to_owned(),
        tier: SoftwareFallbackTier::File,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: "WSL2 does not expose a TPM to Linux distros".to_owned(),
        remediation: None,
    };
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu-24.04",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: wsl_prompt.clone(),
                },
            },
        )],
    ));

    let view = flow
        .active_identity_consent()
        .expect("WSL consent prompt active");
    assert!(!view.focus_allow, "focus must default to Cancel");
    assert!(view.heading.contains("Ubuntu-24.04"));
    assert!(!view.heading.contains("this Windows server"));
    assert_eq!(view.risk, WSL_FILE_RISK);
    assert!(view.risk.contains("virtual disk"));
    assert_eq!(view.allow_label, "Use owner-only file");

    // Pressing choose without moving focus cancels (allow_tier: None).
    assert!(flow.consent_choose());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu-24.04".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: None,
            },
        }]
    );

    // 2. LinuxTpmPermissionDenied surfaces tss group remediation alongside guarded fallback.
    let tpm_eacces = WslIdentityConsentPrompt {
        target: WslIdentityConsentTarget::WslDistro,
        kind: WslIdentityConsentKind::LinuxTpmPermissionDenied,
        distro: "Ubuntu-24.04".to_owned(),
        tier: SoftwareFallbackTier::System,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: "permission denied opening /dev/tpmrm0".to_owned(),
        remediation: None,
    };
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu-24.04",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent { prompt: tpm_eacces },
            },
        )],
    ));
    let tpm_view = flow.active_identity_consent().unwrap();
    assert!(!tpm_view.focus_allow, "new prompt resets focus to Cancel");
    assert_eq!(tpm_view.risk, SYSTEM_RISK);
    assert_eq!(tpm_view.allow_label, "Use platform credential store");
    assert!(
        tpm_view
            .remediation
            .as_deref()
            .is_some_and(|r| r.contains("tss"))
    );

    // Move focus to Allow and approve WSL distro consent.
    assert!(flow.consent_toggle_focus());
    assert!(flow.active_identity_consent().unwrap().focus_allow);
    assert!(flow.consent_choose());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu-24.04".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: Some(SoftwareFallbackTier::System),
            },
        }]
    );

    // 3. StoreRefusedFallback asks explicit file consent without silently downgrading.
    let store_refused = WslIdentityConsentPrompt {
        target: WslIdentityConsentTarget::WslDistro,
        kind: WslIdentityConsentKind::StoreRefusedFallback,
        distro: "Ubuntu-24.04".to_owned(),
        tier: SoftwareFallbackTier::File,
        hardware_backend: None,
        cause: "Secret Service did not answer".to_owned(),
        remediation: None,
    };
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu-24.04",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: store_refused,
                },
            },
        )],
    ));
    let store_view = flow.active_identity_consent().unwrap();
    assert!(!store_view.focus_allow);
    assert_eq!(store_view.risk, WSL_FILE_RISK);
    assert!(
        store_view
            .remediation
            .as_deref()
            .is_some_and(|r| r.contains("silently downgrade"))
    );

    // 4. Separate Windows host consent: names "this Windows server", uses FILE_RISK, resets focus to Cancel!
    let windows_prompt = WslIdentityConsentPrompt {
        target: WslIdentityConsentTarget::WindowsHost,
        kind: WslIdentityConsentKind::FallbackEligible,
        distro: "Ubuntu-24.04".to_owned(),
        tier: SoftwareFallbackTier::File,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: "no TPM on this Windows machine".to_owned(),
        remediation: None,
    };
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu-24.04",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: windows_prompt,
                },
            },
        )],
    ));
    let win_view = flow.active_identity_consent().unwrap();
    assert!(
        !win_view.focus_allow,
        "Windows host consent must reset focus to Cancel even after WSL consent was allowed"
    );
    assert!(win_view.heading.contains("this Windows server"));
    assert!(win_view.scope_note.contains("this Windows server"));
    assert_eq!(win_view.risk, FILE_RISK);
    assert!(flow.consent_approve());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu-24.04".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WindowsHost,
                allow_tier: Some(SoftwareFallbackTier::File),
            },
        }]
    );
}

#[test]
fn remove_update_and_set_up_again_confirmations_default_to_cancel() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    let mut running = distro("Ubuntu", WslDistroState::PairedRunning);
    running.remote_name = Some("ubuntu".to_owned());
    let mut stopped = distro(
        "Debian",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant,
        },
    );
    stopped.remote_name = Some("debian".to_owned());
    let broken = distro(
        "Fedora",
        WslDistroState::Broken {
            reason: WslBrokenReason::KeyMismatch {
                detail: "fingerprint changed".to_owned(),
            },
        },
    );
    let missing = distro(
        "Gone",
        WslDistroState::Broken {
            reason: WslBrokenReason::DistroMissing,
        },
    );
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![running, stopped, broken, missing],
    ));

    // Remove confirmation: defaults to Cancel, explains non-destructive disconnect.
    assert!(flow.request_remove("Ubuntu"));
    let remove_view = flow.confirmation().expect("remove confirmation open");
    assert!(!remove_view.focus_confirm, "focus defaults to Cancel");
    assert!(remove_view.body.contains("untouched"));
    for detail in [
        "without waking",
        "installation",
        "sessions",
        "database",
        "identity",
        "listener",
        "reverse pairing",
    ] {
        assert!(remove_view.body.contains(detail), "{detail}");
    }
    // Choosing while Cancel is focused does NOT dispatch RemoveDistro.
    assert!(flow.confirmation_choose());
    assert!(flow.confirmation().is_none());
    assert!(flow.take_asks().is_empty());

    // Moving focus to Confirm and choosing dispatches RemoveDistro.
    assert!(flow.request_remove("Ubuntu"));
    assert!(flow.confirmation_toggle_focus());
    assert!(flow.confirmation().unwrap().focus_confirm);
    assert!(flow.confirmation_choose());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::RemoveDistro {
            distro: "Ubuntu".to_owned(),
        }]
    );

    // Update when running -> guarded confirmation defaulting to Cancel.
    assert!(flow.request_update("Ubuntu", 2));
    let upd_view = flow.confirmation().expect("update confirmation open");
    assert!(!upd_view.focus_confirm, "focus defaults to Cancel");
    assert!(upd_view.body.contains("2 active sessions"));
    assert!(flow.confirmation_accept());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::UpdateDistro {
            distro: "Ubuntu".to_owned(),
            request: WslUpdateRequest { yes: true },
        }]
    );

    // Update when stopped with active sessions -> still guarded.
    assert!(flow.request_update("Debian", 1));
    assert!(flow.confirmation().is_some());
    assert!(!flow.confirmation().unwrap().focus_confirm);
    assert!(flow.confirmation_cancel());
    assert!(flow.take_asks().is_empty());

    // Update when stopped with 0 active sessions -> dispatches directly.
    assert!(flow.request_update("Debian", 0));
    assert!(flow.confirmation().is_none());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::UpdateDistro {
            distro: "Debian".to_owned(),
            request: WslUpdateRequest { yes: true },
        }]
    );

    // Set up again on missing distro is refused.
    assert!(!flow.request_set_up_again("Gone"));

    // Set up again on broken existing distro -> guarded confirmation defaulting to Cancel.
    assert!(flow.request_set_up_again("Fedora"));
    let again_view = flow.confirmation().expect("set up again confirmation open");
    assert!(!again_view.focus_confirm, "focus defaults to Cancel");
    assert!(again_view.body.contains("broken pairing"));
    assert!(again_view.body.contains("current identity key"));
    assert!(flow.confirmation_toggle_focus());
    assert!(flow.confirmation_choose());
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Fedora".to_owned()),
            reset_broken_pairing: true,
            ..WslSetupRequest::default()
        })]
    );
}

#[test]
fn post_setup_handoff_renders_provider_inventory_and_path_guidance() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    // Begin watching Ubuntu setup.
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Ubuntu",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::PairingToWsl,
            },
        )],
    ));

    // Case 1: Zero enabled available providers + missing from login PATH.
    let mut completed_no_providers = distro("Ubuntu", WslDistroState::PairedRunning);
    completed_no_providers.remote_name = Some("ubuntu".to_owned());
    completed_no_providers.paired_back = true;
    completed_no_providers.last_setup = Some(WslSetupOutcome::Completed {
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
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![completed_no_providers.clone()],
    ));

    let handoff = flow.handoff().expect("handoff shown when setup completes");
    assert!(!handoff.ready);
    assert!(handoff.show_command);
    assert_eq!(handoff.wsl_command, "wsl -d Ubuntu -- ~/.local/bin/shaman");
    assert!(handoff.summary.contains("onboarding"));
    assert!(handoff.summary.contains("workspace roots"));
    assert!(
        handoff
            .path_hint
            .as_deref()
            .is_some_and(|h| h.contains("PATH") && h.contains("~/.local/bin"))
    );
    assert_eq!(handoff.switch_outlook_label, "Switch outlook to ubuntu");
    assert_eq!(
        handoff.actions,
        vec![
            WslHandoffAction::SwitchOutlook,
            WslHandoffAction::CopyCommand,
            WslHandoffAction::Done,
        ]
    );

    // Dismissing handoff does not re-open on repeated snapshots.
    assert!(flow.dismiss_handoff());
    assert!(flow.handoff().is_none());
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![completed_no_providers],
    ));
    assert!(flow.handoff().is_none());

    // Case 2: >=1 enabled available provider + on login PATH -> crisp ready confirmation.
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro(
            "Debian",
            WslDistroState::SettingUp {
                phase: WslSetupPhase::PairingBack,
            },
        )],
    ));
    let mut completed_ready = distro("Debian", WslDistroState::PairedRunning);
    completed_ready.remote_name = Some("debian".to_owned());
    completed_ready.paired_back = false;
    completed_ready.last_setup = Some(WslSetupOutcome::Completed {
        handoff: WslPostSetupHandoff {
            distro: "Debian".to_owned(),
            remote_name: "debian".to_owned(),
            paired_back: false,
            pair_back_error: Some("host listener busy".to_owned()),
            linux_executable: "/home/u/.local/bin/shaman".to_owned(),
            on_login_path: true,
            wsl_command: "wsl -d Debian -- shaman".to_owned(),
            enabled_available_providers: Some(2),
            has_ready_provider: true,
            provider_probe_error: None,
        },
    });
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![completed_ready],
    ));

    let ready_handoff = flow.handoff().expect("ready handoff shown");
    assert!(ready_handoff.ready);
    assert!(!ready_handoff.show_command);
    assert!(ready_handoff.path_hint.is_none());
    assert!(ready_handoff.summary.contains("2 enabled providers"));
    assert_eq!(
        ready_handoff.switch_outlook_label,
        "Switch outlook to debian"
    );
    assert!(
        ready_handoff
            .pair_back_warning
            .as_deref()
            .is_some_and(|w| w.contains("host listener busy"))
    );
    assert_eq!(
        ready_handoff.actions,
        vec![WslHandoffAction::SwitchOutlook, WslHandoffAction::Done]
    );
}

#[test]
fn start_pair_back_and_update_outcomes_update_notices_cleanly() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    let mut stopped = distro(
        "Ubuntu",
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::ManuallyStopped,
        },
    );
    stopped.remote_name = Some("ubuntu".to_owned());
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![stopped],
    ));

    assert!(flow.start_distro("Ubuntu"));
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::StartDistro {
            distro: "Ubuntu".to_owned(),
        }]
    );

    let mut running = distro("Ubuntu", WslDistroState::PairedRunning);
    running.remote_name = Some("ubuntu".to_owned());
    running.paired_back = false;
    flow.take_answer(WslAnswer::Snapshot {
        ask: WslAsk::StartDistro {
            distro: "Ubuntu".to_owned(),
        },
        snapshot: Box::new(base_snapshot(
            WslHostState::Ready { wsl_version: None },
            vec![running.clone()],
        )),
    });
    assert!(
        flow.notice()
            .is_some_and(|n| n.tone == WslNoticeTone::Success && n.message.contains("Started"))
    );

    assert!(flow.pair_back("Ubuntu", Some("win-desktop".to_owned())));
    assert_eq!(
        flow.take_asks(),
        vec![WslAsk::PairBack {
            distro: "Ubuntu".to_owned(),
            request: WslPairBackRequest {
                windows_remote_name: Some("win-desktop".to_owned()),
            },
        }]
    );

    let mut paired = running.clone();
    paired.paired_back = true;
    flow.take_answer(WslAnswer::PairedBack {
        ask: WslAsk::PairBack {
            distro: "Ubuntu".to_owned(),
            request: WslPairBackRequest {
                windows_remote_name: Some("win-desktop".to_owned()),
            },
        },
        response: Box::new(WslPairBackResponse {
            distro: "Ubuntu".to_owned(),
            windows_remote_name: "win-desktop".to_owned(),
            snapshot: base_snapshot(
                WslHostState::Ready { wsl_version: None },
                vec![paired.clone()],
            ),
        }),
    });
    assert!(
        flow.notice()
            .is_some_and(|n| n.message.contains("win-desktop"))
    );

    // ManualOnly update response surfaces warning notice.
    flow.take_answer(WslAnswer::Updated {
        ask: WslAsk::UpdateDistro {
            distro: "Ubuntu".to_owned(),
            request: WslUpdateRequest { yes: true },
        },
        response: Box::new(WslUpdateResponse {
            distro: "Ubuntu".to_owned(),
            outcome: WslUpdateOutcome::ManualOnly {
                guidance: ManualGuidance {
                    reason: ManualReason::ExternallyManaged,
                    message: "Upgrade with apt".to_owned(),
                    suggested_command: Some("sudo apt upgrade shaman".to_owned()),
                    release_url: None,
                },
            },
            snapshot: base_snapshot(WslHostState::Ready { wsl_version: None }, vec![paired]),
        }),
    });
    assert!(flow.notice().is_some_and(|n| {
        n.tone == WslNoticeTone::Warning && n.message.contains("Upgrade with apt")
    }));

    // SetupStarted attached response surfaces info notice.
    flow.take_answer(WslAnswer::SetupStarted {
        ask: WslAsk::StartSetup(WslSetupRequest::default()),
        response: Box::new(WslSetupStartResponse {
            distro: "Ubuntu".to_owned(),
            attached: true,
            snapshot: base_snapshot(
                WslHostState::Ready { wsl_version: None },
                vec![distro(
                    "Ubuntu",
                    WslDistroState::SettingUp {
                        phase: WslSetupPhase::Preflight,
                    },
                )],
            ),
        }),
    });
    assert!(
        flow.notice()
            .is_some_and(|n| n.message.contains("Attached"))
    );
}

#[test]
fn options_collapse_when_selected_distro_leaves_ready_to_setup() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![distro("Ubuntu", WslDistroState::ReadyToSetup)],
    ));
    assert!(flow.toggle_options());
    assert!(flow.options().expanded);
    flow.options_mut().insert_text("ubuntu-dev");

    // Another client starts setup on Ubuntu while options are expanded.
    flow.hear(base_snapshot(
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
    ));
    assert!(
        !flow.options().expanded,
        "options must collapse when the selected distro leaves ReadyToSetup"
    );
    let reading = flow.selected_distro_reading().expect("selected Ubuntu");
    assert_eq!(reading.actions, vec![WslDistroAction::CancelSetup]);
    assert!(reading.busy);
}

#[test]
fn failed_start_setup_clears_watching_setup_so_stale_completion_does_not_open_handoff() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    let mut ubuntu = distro("Ubuntu", WslDistroState::ReadyToSetup);
    let stale_handoff = WslPostSetupHandoff {
        distro: "Ubuntu".to_owned(),
        remote_name: "ubuntu".to_owned(),
        paired_back: true,
        pair_back_error: None,
        linux_executable: "/home/u/.local/bin/shaman".to_owned(),
        on_login_path: true,
        wsl_command: "wsl -d Ubuntu -- shaman".to_owned(),
        enabled_available_providers: Some(1),
        has_ready_provider: true,
        provider_probe_error: None,
    };
    ubuntu.last_setup = Some(WslSetupOutcome::Completed {
        handoff: stale_handoff,
    });
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![ubuntu.clone()],
    ));

    assert!(flow.start_setup("Ubuntu"));
    let asks = flow.take_asks();
    assert_eq!(asks.len(), 1);
    let ask = asks.into_iter().next().expect("StartSetup ask");

    // Server rejects StartSetup before any new run starts.
    flow.take_answer(WslAnswer::Failed {
        ask,
        message: "setup already failed to start".to_owned(),
    });
    assert!(flow.notice().is_some_and(|n| {
        n.tone == WslNoticeTone::Error && n.message.contains("setup already failed to start")
    }));

    // A subsequent snapshot carrying the stale prior Completed outcome must NOT open handoff.
    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![ubuntu],
    ));
    assert!(
        flow.handoff().is_none(),
        "failed StartSetup must clear watching_setup so stale completions never open handoff"
    );
}

#[test]
fn distro_reading_busy_flag_reflects_active_work_without_string_matching() {
    let mut flow = WslFlow::default();
    flow.open();
    let _ = flow.take_asks();

    flow.hear(base_snapshot(
        WslHostState::Ready { wsl_version: None },
        vec![
            distro("Ready", WslDistroState::ReadyToSetup),
            distro(
                "Installing",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::InstallingBinary {
                        bytes_downloaded: None,
                        total_bytes: None,
                        detail: None,
                    },
                },
            ),
            distro(
                "Consent",
                WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent {
                        prompt: WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WslDistro,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: "Consent".to_owned(),
                            tier: SoftwareFallbackTier::File,
                            hardware_backend: None,
                            cause: "no tpm".to_owned(),
                            remediation: None,
                        },
                    },
                },
            ),
            distro("Running", WslDistroState::PairedRunning),
            distro(
                "Stopped",
                WslDistroState::PairedStopped {
                    reason: WslStoppedKind::Dormant,
                },
            ),
            distro(
                "Updating",
                WslDistroState::Updating {
                    phase: Some("downloading".to_owned()),
                    detail: Some("Replacing binary".to_owned()),
                },
            ),
            distro(
                "Broken",
                WslDistroState::Broken {
                    reason: WslBrokenReason::BinaryMissing {
                        executable: "/home/u/.local/bin/shaman".to_owned(),
                        detail: "binary removed".to_owned(),
                    },
                },
            ),
            {
                let mut d = distro("Legacy", WslDistroState::UnsupportedWsl1);
                d.wsl_version = 1;
                d
            },
        ],
    ));

    let busy_by_name: std::collections::HashMap<String, bool> = flow
        .distros()
        .into_iter()
        .map(|reading| (reading.name, reading.busy))
        .collect();
    assert_eq!(busy_by_name.get("Ready"), Some(&false));
    assert_eq!(busy_by_name.get("Installing"), Some(&true));
    assert_eq!(busy_by_name.get("Consent"), Some(&false));
    assert_eq!(busy_by_name.get("Running"), Some(&false));
    assert_eq!(busy_by_name.get("Stopped"), Some(&false));
    assert_eq!(busy_by_name.get("Updating"), Some(&true));
    assert_eq!(busy_by_name.get("Broken"), Some(&false));
    assert_eq!(busy_by_name.get("Legacy"), Some(&false));
}
