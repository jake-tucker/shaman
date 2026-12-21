use std::time::Duration;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::sidebar::SidebarListingScope;
use shaman_client_model::wsl::{
    WSL_ESCAPE_HATCH_COPY, WSL_INSTALL_COMMAND, WSL_INSTALL_UBUNTU_COMMAND, WSL_UPDATE_COMMAND,
    WslAsk,
};
use shaman_client_runtime::{Replies, RuntimeRequest};
use shaman_protocol::wsl::{
    WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState, WslIdentityConsentDecision,
    WslIdentityConsentKind, WslIdentityConsentPrompt, WslIdentityConsentTarget,
    WslPostSetupHandoff, WslSetupOutcome, WslSetupPhase, WslSetupRequest, WslSnapshot,
    WslStoppedKind, WslUpdateInfo, WslUpdateRequest,
};
use shaman_protocol::{
    AppearanceMode, Outlook, RemoteStatus, SoftwareFallbackTier, UnreachableReason,
};

use super::*;
use crate::fixtures;
use crate::onboarding::WSL_ESCAPE_KEY;
use crate::os::Recorded;
use crate::palette::{PALETTE_SEARCH_KEY, palette_row_key};
use crate::platform::Platform;
use crate::run::own::OwnRequest;
use crate::run::{Ask, Desktop};
use crate::sessions::head::{OUTLOOK_WSL_KEY, PAIR_HINT};
use crate::sessions::{unreachable_reason_key, unreachable_retry_key};
use crate::testing::{
    Opened, Opening, answered_with_onboarding, asked, element, find, hand, land, press, rect,
    running, server, settings, text_of,
};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn send_key(rt: &mut Runtime<Window>, key: RuneKey, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn type_text(rt: &mut Runtime<Window>, value: &str) {
    for ch in value.chars() {
        send_key(rt, RuneKey::Text(ch.to_string()), BARE);
    }
}

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn is_a11y_disabled(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

fn attached_on(platform: Platform) -> (Runtime<Window>, Replies<Desktop>, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().open();
    rt.update(move |w, _| w.platform = platform);
    let replies = running(&mut rt);
    rt.frame(0.0);
    (rt, replies, recorded)
}

fn attach_unonboarded_on(platform: Platform) -> (Runtime<Window>, Replies<Desktop>, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().open();
    rt.update(move |w, _| w.platform = platform);
    let (replier, replies) = shaman_client_runtime::replies();
    land(&mut rt, crate::start::StartEvent::Running(replier));
    land(&mut rt, server(ManagedEvent::Connecting));
    land(
        &mut rt,
        answered_with_onboarding(uuid::Uuid::new_v4(), false),
    );
    land(&mut rt, settings(AppearanceMode::System));
    rt.frame(0.0);
    (rt, replies, recorded)
}

fn wsl_asks_from(replies: &mut Replies<Desktop>) -> Vec<WslAsk> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::Wsl(wsl)) => Some(wsl),
            _ => None,
        })
        .collect()
}

fn distro_entry(
    name: &str,
    version: u32,
    is_default: bool,
    state: WslDistroState,
) -> WslDistroSnapshot {
    WslDistroSnapshot {
        name: name.to_owned(),
        wsl_version: version,
        is_default,
        remote_name: None,
        vsock_port: None,
        linux_executable: None,
        paired_back: false,
        state,
        update: None,
        last_setup: None,
        last_update: None,
    }
}

fn ready_snapshot(distros: Vec<WslDistroSnapshot>) -> WslSnapshot {
    WslSnapshot {
        supported: true,
        channel: "release".to_owned(),
        windows_version: "0.10.0".to_owned(),
        release_build: true,
        host: WslHostState::Ready {
            wsl_version: Some("2.4.11".to_owned()),
        },
        distros,
    }
}

fn feed_wsl_snapshot(rt: &mut Runtime<Window>, snapshot: WslSnapshot) {
    hand(
        rt,
        shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::WslStatus(Box::new(snapshot))),
    );
    rt.frame(0.0);
}

#[test]
fn non_windows_attach_never_sends_wsl_asks_while_windows_reads_cached_snapshot() {
    for platform in [Platform::Mac, Platform::Linux] {
        let (_rt, mut replies, _) = attached_on(platform);
        assert!(
            wsl_asks_from(&mut replies).is_empty(),
            "{platform:?} must never dispatch WslAsk on attach"
        );
    }
    let (_rt, mut replies, _) = attached_on(Platform::Windows);
    assert!(
        wsl_asks_from(&mut replies).contains(&WslAsk::Read { refresh: false }),
        "Windows attach must read cached non-waking WSL snapshot"
    );
}

#[test]
fn look_into_menu_places_active_wsl_item_directly_above_pair_hint_on_windows() {
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    let _ = asked(&mut replies);
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::ReadyToSetup,
        )]),
    );

    press(&mut rt, "sidebar-scope");
    let _ = element(&rt, OUTLOOK_WSL_KEY);
    let _ = element(&rt, "outlook-pair-hint");
    assert_eq!(text_of(&rt, OUTLOOK_WSL_KEY), "Set up WSL…");
    assert!(
        !is_a11y_disabled(&rt, OUTLOOK_WSL_KEY),
        "Set up WSL… must be active"
    );
    assert_eq!(text_of(&rt, "outlook-pair-hint"), PAIR_HINT);
    assert!(
        is_a11y_disabled(&rt, "outlook-pair-hint"),
        "PAIR_HINT must stay dimmed"
    );

    let wsl_rect = rect(&rt, OUTLOOK_WSL_KEY);
    let hint_rect = rect(&rt, "outlook-pair-hint");
    assert!(
        wsl_rect.y < hint_rect.y && (hint_rect.y - wsl_rect.bottom()).abs() < 12.0,
        "WSL item must sit directly above PAIR_HINT: wsl={wsl_rect:?}, hint={hint_rect:?}"
    );

    // Selecting "Set up WSL…" closes the menu and opens the WSL modal dialog.
    press(&mut rt, OUTLOOK_WSL_KEY);
    assert!(find(&rt, WSL_DIALOG_KEY).is_some(), "WSL dialog opened");
    assert!(
        wsl_asks_from(&mut replies).contains(&WslAsk::Read { refresh: true }),
        "opening dialog refreshes discovery"
    );
}

#[test]
fn look_into_menu_switches_to_wsl_distros_when_paired_and_is_absent_on_mac_and_linux() {
    let mut paired = distro_entry("Ubuntu", 2, true, WslDistroState::PairedRunning);
    paired.remote_name = Some("Ubuntu".to_owned());
    let snap = ready_snapshot(vec![paired]);

    // Windows with >=1 paired WSL remote shows "WSL distros…" above PAIR_HINT.
    let (mut rt, _, _) = attached_on(Platform::Windows);
    feed_wsl_snapshot(&mut rt, snap.clone());
    press(&mut rt, "sidebar-scope");
    assert_eq!(text_of(&rt, OUTLOOK_WSL_KEY), "WSL distros…");
    assert!(rect(&rt, OUTLOOK_WSL_KEY).y < rect(&rt, "outlook-pair-hint").y);

    // macOS and Linux completely hide the WSL item even if a snapshot were present.
    for platform in [Platform::Mac, Platform::Linux] {
        let (mut rt, _, _) = attached_on(platform);
        rt.update(|w, _| w.model.wsl_mut().hear(snap.clone()));
        rt.frame(0.0);
        press(&mut rt, "sidebar-scope");
        assert!(
            find(&rt, OUTLOOK_WSL_KEY).is_none(),
            "{platform:?} must not render WSL item in Look-into menu"
        );
        assert!(
            find(&rt, "outlook-pair-hint").is_some(),
            "{platform:?} keeps PAIR_HINT"
        );
    }
}

#[test]
fn remote_access_returns_to_the_windows_wsl_button_after_escape() {
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    crate::testing::pose(&mut rt, "settings-wsl");
    let key = "settings-wsl";
    let button = element(&rt, key);
    assert_eq!(button.role, "button");
    assert_eq!(
        button.label.as_deref(),
        Some("Set up or manage WSL distributions")
    );
    press(&mut rt, key);
    assert!(find(&rt, WSL_DIALOG_KEY).is_some());
    assert!(wsl_asks_from(&mut replies).contains(&WslAsk::Read { refresh: true }));
    send_key(&mut rt, RuneKey::Escape, BARE);
    rt.frame(0.0);
    assert!(find(&rt, WSL_DIALOG_KEY).is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some(key));
    for platform in [Platform::Mac, Platform::Linux] {
        rt.update(move |w, _| w.platform = platform);
        rt.frame(0.0);
        assert!(find(&rt, key).is_none());
    }
}

#[test]
fn command_palette_and_slash_wsl_are_windows_only() {
    // Windows: Command Palette lists /wsl and opens the WSL dialog.
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    let _ = asked(&mut replies);
    rt.update(|w, _| {
        assert!(w.open_palette());
    });
    rt.frame(0.0);
    assert!(find(&rt, PALETTE_SEARCH_KEY).is_some());
    type_text(&mut rt, "wsl");
    let row_key = palette_row_key(SemanticCommandId::WslOpen);
    assert!(
        find(&rt, &row_key).is_some(),
        "Windows Command Palette must list /wsl"
    );
    press(&mut rt, &row_key);
    assert!(
        find(&rt, WSL_DIALOG_KEY).is_some(),
        "activating /wsl from palette opens WSL dialog"
    );
    assert!(wsl_asks_from(&mut replies).contains(&WslAsk::Read { refresh: true }));

    // macOS and Linux: /wsl is absent from palette and unknown in composer.
    for platform in [Platform::Mac, Platform::Linux] {
        let (mut rt, mut replies, _) = attached_on(platform);
        let _ = asked(&mut replies);
        rt.update(|w, _| {
            assert!(w.open_palette());
        });
        rt.frame(0.0);
        type_text(&mut rt, "wsl");
        assert!(
            find(&rt, &row_key).is_none(),
            "{platform:?} Command Palette must hide /wsl"
        );
        rt.update(|w, tx| w.dismiss_palette(tx));
        rt.frame(0.0);

        rt.update(|w, tx| {
            let key = w.model.draft_in_view();
            w.model.drafts_mut().draft_mut(key).replace(0..0, "/wsl");
            w.submit_tx(shaman_protocol::PromptDelivery::Queue, tx);
        });
        rt.frame(0.0);
        assert!(
            find(&rt, WSL_DIALOG_KEY).is_none(),
            "{platform:?} must not open WSL dialog on /wsl"
        );
        assert!(wsl_asks_from(&mut replies).is_empty());
    }
}

#[test]
fn onboarding_step_one_escape_hatch_marks_onboarded_and_opens_wsl_on_windows() {
    let (mut rt, mut replies, _) = attach_unonboarded_on(Platform::Windows);
    let _ = asked(&mut replies);
    assert!(find(&rt, crate::onboarding::ROOT_KEY).is_some());
    // Hidden before WSL2 distros are detected.
    assert!(find(&rt, WSL_ESCAPE_KEY).is_none());

    // Onboarding keeps its 3 steps unchanged.
    assert!(find(&rt, "onboarding-rail-step-1").is_some());
    assert!(find(&rt, "onboarding-rail-step-2").is_some());
    assert!(find(&rt, "onboarding-rail-step-3").is_some());
    assert!(find(&rt, "onboarding-rail-step-4").is_none());

    // Once a WSL2 distro is detected, the quiet escape hatch appears on Step 1.
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::ReadyToSetup,
        )]),
    );
    assert_eq!(text_of(&rt, WSL_ESCAPE_KEY), WSL_ESCAPE_HATCH_COPY);

    // Clicking it marks local onboarding handled (same as Skip) and opens WSL modal immediately.
    press(&mut rt, WSL_ESCAPE_KEY);
    assert!(
        find(&rt, crate::onboarding::ROOT_KEY).is_none(),
        "onboarding closed"
    );
    assert!(
        find(&rt, WSL_DIALOG_KEY).is_some(),
        "WSL dialog opened immediately"
    );
    let sent = asked(&mut replies);
    assert!(
        sent.iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "escape hatch must mark local server onboarded: {sent:?}"
    );
    assert!(
        sent.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Wsl(WslAsk::Read { refresh: true }))
        )),
        "escape hatch must open WSL flow and refresh: {sent:?}"
    );
}

#[test]
fn onboarding_escape_hatch_absent_for_wsl1_only_and_on_mac_and_linux() {
    // Windows with WSL1 only -> no escape hatch.
    let (mut rt, _, _) = attach_unonboarded_on(Platform::Windows);
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Legacy",
            1,
            true,
            WslDistroState::UnsupportedWsl1,
        )]),
    );
    assert!(find(&rt, WSL_ESCAPE_KEY).is_none());

    // macOS and Linux even if a WSL2 snapshot were present -> no escape hatch.
    let wsl2 = ready_snapshot(vec![distro_entry(
        "Ubuntu",
        2,
        true,
        WslDistroState::ReadyToSetup,
    )]);
    for platform in [Platform::Mac, Platform::Linux] {
        let (mut rt, _, _) = attach_unonboarded_on(platform);
        rt.update(|w, _| w.model.wsl_mut().hear(wsl2.clone()));
        rt.frame(0.0);
        assert!(
            find(&rt, WSL_ESCAPE_KEY).is_none(),
            "{platform:?} must never show WSL escape hatch in onboarding"
        );
    }
}

#[test]
fn wsl_dialog_covers_host_guidance_states_and_copies_commands() {
    let (mut rt, _, recorded) = attached_on(Platform::Windows);
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    assert!(find(&rt, WSL_HOST_LOADING_KEY).is_some());

    for (host, expected_cmd) in [
        (
            WslHostState::NotInstalled {
                detail: "wsl.exe not found".to_owned(),
            },
            WSL_INSTALL_COMMAND,
        ),
        (
            WslHostState::LegacyInboxWsl {
                detail: "inbox wsl detected".to_owned(),
            },
            WSL_UPDATE_COMMAND,
        ),
        (
            WslHostState::NoDistros {
                wsl_version: Some("2.4.11".to_owned()),
            },
            WSL_INSTALL_UBUNTU_COMMAND,
        ),
    ] {
        feed_wsl_snapshot(
            &mut rt,
            WslSnapshot {
                supported: true,
                channel: "release".to_owned(),
                windows_version: "0.10.0".to_owned(),
                release_build: true,
                host,
                distros: Vec::new(),
            },
        );
        assert!(find(&rt, WSL_HOST_GUIDANCE_KEY).is_some());
        assert!(text_of(&rt, WSL_HOST_COMMAND_KEY).contains(expected_cmd));
        press(&mut rt, WSL_HOST_COPY_KEY);
        assert_eq!(
            recorded.copied.borrow().last().map(String::as_str),
            Some(expected_cmd)
        );
    }
}

#[test]
fn wsl_dialog_one_click_setup_options_toggle_progress_and_cancel() {
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::ReadyToSetup,
        )]),
    );
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // True one-click setup without expanding options.
    assert!(find(&rt, WSL_OPTIONS_PANEL_KEY).is_none());
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::SetUp),
    );
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: None,
            pair_back: true,
            windows_remote_name: None,
            ..WslSetupRequest::default()
        })]
    );

    // Expanding options customizes remote names & pair-back toggle.
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::ToggleOptions),
    );
    assert!(find(&rt, WSL_OPTIONS_PANEL_KEY).is_some());
    assert!(find(&rt, WSL_OPTION_WINDOWS_REMOTE_NAME_KEY).is_some());

    // Toggle pair-back off hides the Windows remote name input.
    press(&mut rt, WSL_OPTION_PAIR_BACK_KEY);
    assert!(rt.state.model.wsl().is_open(), "dialog stayed open");
    assert!(
        rt.state.model.wsl().options().expanded,
        "options stayed expanded"
    );
    assert!(
        !rt.state.model.wsl().options().pair_back,
        "pair_back toggled off"
    );
    assert!(find(&rt, WSL_OPTION_WINDOWS_REMOTE_NAME_KEY).is_none());

    // Toggle pair-back back on and enter custom names.
    press(&mut rt, WSL_OPTION_PAIR_BACK_KEY);
    assert!(find(&rt, WSL_OPTION_WINDOWS_REMOTE_NAME_KEY).is_some());
    press(&mut rt, WSL_OPTION_REMOTE_NAME_KEY);
    type_text(&mut rt, "ubuntu-dev");
    press(&mut rt, WSL_OPTION_WINDOWS_REMOTE_NAME_KEY);
    type_text(&mut rt, "win-box");

    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::SetUp),
    );
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Ubuntu".to_owned()),
            remote_name: Some("ubuntu-dev".to_owned()),
            pair_back: true,
            windows_remote_name: Some("win-box".to_owned()),
            ..WslSetupRequest::default()
        })]
    );

    // Live SettingUp phase renders progress and Cancel button.
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::InstallingBinary {
                    bytes_downloaded: Some(50),
                    total_bytes: Some(100),
                    detail: Some("Downloading shaman for linux-x86_64".to_owned()),
                },
            },
        )]),
    );
    assert!(text_of(&rt, &distro_status_key("Ubuntu")).contains("50%"));
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::CancelSetup),
    );
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::CancelSetup {
            distro: "Ubuntu".to_owned(),
        }]
    );
}

#[test]
fn wsl_dialog_separate_wsl2_and_windows_identity_consent_defaults_focus_to_cancel() {
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // 1. WSL2 distro consent prompt (LinuxTpmPermissionDenied).
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: WslIdentityConsentPrompt {
                        distro: "Ubuntu".to_owned(),
                        target: WslIdentityConsentTarget::WslDistro,
                        kind: WslIdentityConsentKind::LinuxTpmPermissionDenied,
                        tier: SoftwareFallbackTier::File,
                        hardware_backend: Some("Linux TPM (/dev/tpmrm0)".to_owned()),
                        cause: "Permission denied opening /dev/tpmrm0".to_owned(),
                        remediation: None,
                    },
                },
            },
        )]),
    );
    assert!(find(&rt, WSL_CONSENT_KEY).is_some());
    assert!(text_of(&rt, WSL_CONSENT_HEADING_KEY).contains("Ubuntu"));
    assert!(text_of(&rt, WSL_CONSENT_SCOPE_KEY).contains("Windows host settings are not changed"));
    assert!(text_of(&rt, WSL_CONSENT_REMEDIATION_KEY).contains("tss"));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(WSL_CONSENT_CANCEL_KEY),
        "WSL2 identity consent must focus Cancel by default"
    );

    // Pressing Return while focused on Cancel cancels consent (allow_tier: None).
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: None,
            },
        }]
    );

    // 2. Separate Windows host consent prompt (StoreRefusedFallback): focus MUST reset to Cancel.
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent {
                    prompt: WslIdentityConsentPrompt {
                        distro: "Ubuntu".to_owned(),
                        target: WslIdentityConsentTarget::WindowsHost,
                        kind: WslIdentityConsentKind::StoreRefusedFallback,
                        tier: SoftwareFallbackTier::File,
                        hardware_backend: Some("Windows TPM (PCP)".to_owned()),
                        cause: "Windows credential store did not answer".to_owned(),
                        remediation: None,
                    },
                },
            },
        )]),
    );
    assert!(text_of(&rt, WSL_CONSENT_HEADING_KEY).contains("this Windows server"));
    assert!(text_of(&rt, WSL_CONSENT_SCOPE_KEY).contains("separate from any WSL2 distro"));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(WSL_CONSENT_CANCEL_KEY),
        "Windows host consent must reset keyboard focus to Cancel"
    );

    // Explicitly clicking Allow approves File tier for WindowsHost.
    press(&mut rt, WSL_CONSENT_ALLOW_KEY);
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::SubmitIdentityConsent {
            distro: "Ubuntu".to_owned(),
            decision: WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WindowsHost,
                allow_tier: Some(SoftwareFallbackTier::File),
            },
        }]
    );
}

#[test]
fn wsl_dialog_guarded_confirmations_default_to_cancel_and_cover_all_distro_states() {
    let (mut rt, mut replies, recorded) = attached_on(Platform::Windows);

    let mut running_distro = distro_entry("Ubuntu", 2, true, WslDistroState::PairedRunning);
    running_distro.remote_name = Some("Ubuntu".to_owned());
    running_distro.paired_back = false;
    running_distro.update = Some(WslUpdateInfo {
        installed_version: Some("0.9.0".to_owned()),
        target_version: Some("0.10.0".to_owned()),
        update_available: true,
        protocol_behind: false,
        manual_guidance: None,
    });

    let mut stopped_distro = distro_entry(
        "Debian",
        2,
        false,
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant,
        },
    );
    stopped_distro.remote_name = Some("Debian".to_owned());
    stopped_distro.paired_back = true;

    let mut broken_key = distro_entry(
        "Fedora",
        2,
        false,
        WslDistroState::Broken {
            reason: WslBrokenReason::KeyMismatch {
                detail: "fingerprint changed".to_owned(),
            },
        },
    );
    broken_key.remote_name = Some("Fedora".to_owned());

    let mut broken_missing = distro_entry(
        "Arch",
        2,
        false,
        WslDistroState::Broken {
            reason: WslBrokenReason::DistroMissing,
        },
    );
    broken_missing.remote_name = Some("Arch".to_owned());

    let wsl1 = distro_entry("Legacy", 1, false, WslDistroState::UnsupportedWsl1);

    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![
            running_distro,
            stopped_distro,
            broken_key,
            broken_missing,
            wsl1,
        ]),
    );
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Quiet update badge on PairedRunning.
    assert!(text_of(&rt, &distro_update_badge_key("Ubuntu")).contains("update available"));

    // Pair back on one-way PairedRunning.
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::PairBack),
    );
    assert!(matches!(
        wsl_asks_from(&mut replies).as_slice(),
        [WslAsk::PairBack { distro, .. }] if distro == "Ubuntu"
    ));

    // Update on PairedRunning opens confirmation with focus on Cancel.
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::Update),
    );
    assert!(find(&rt, WSL_CONFIRM_KEY).is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some(WSL_CONFIRM_CANCEL_KEY));
    // Return cancels without dispatching UpdateDistro.
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(find(&rt, WSL_CONFIRM_KEY).is_none());
    assert!(wsl_asks_from(&mut replies).is_empty());

    // Explicit Accept dispatches UpdateDistro.
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::Update),
    );
    press(&mut rt, WSL_CONFIRM_ACCEPT_KEY);
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::UpdateDistro {
            distro: "Ubuntu".to_owned(),
            request: WslUpdateRequest { yes: true },
        }]
    );

    // Update on PairedStopped with 0 active sessions dispatches immediately without confirmation.
    press(
        &mut rt,
        &distro_action_key("Debian", WslDistroAction::Update),
    );
    assert!(find(&rt, WSL_CONFIRM_KEY).is_none());
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::UpdateDistro {
            distro: "Debian".to_owned(),
            request: WslUpdateRequest { yes: true },
        }]
    );

    // Start on PairedStopped dispatches StartDistro.
    press(
        &mut rt,
        &distro_action_key("Debian", WslDistroAction::Start),
    );
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::StartDistro {
            distro: "Debian".to_owned(),
        }]
    );

    // Remove opens confirmation explaining non-destructive disconnect, focus on Cancel.
    press(
        &mut rt,
        &distro_action_key("Ubuntu", WslDistroAction::Remove),
    );
    assert!(text_of(&rt, WSL_CONFIRM_BODY_KEY).contains("left untouched"));
    assert_eq!(focused_key(&rt).as_deref(), Some(WSL_CONFIRM_CANCEL_KEY));
    press(&mut rt, WSL_CONFIRM_ACCEPT_KEY);
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::RemoveDistro {
            distro: "Ubuntu".to_owned(),
        }]
    );

    // Broken(KeyMismatch) offers Set up again (guarded) + Remove; Broken(DistroMissing) offers Remove only.
    assert!(find(&rt, &distro_action_key("Arch", WslDistroAction::SetUpAgain)).is_none());
    assert!(find(&rt, &distro_action_key("Arch", WslDistroAction::Remove)).is_some());
    press(
        &mut rt,
        &distro_action_key("Fedora", WslDistroAction::SetUpAgain),
    );
    assert_eq!(focused_key(&rt).as_deref(), Some(WSL_CONFIRM_CANCEL_KEY));
    press(&mut rt, WSL_CONFIRM_ACCEPT_KEY);
    assert_eq!(
        wsl_asks_from(&mut replies),
        vec![WslAsk::StartSetup(WslSetupRequest {
            distro: Some("Fedora".to_owned()),
            reset_broken_pairing: true,
            ..WslSetupRequest::default()
        })]
    );

    // UnsupportedWsl1 shows wsl --set-version Legacy 2 and copies it cleanly.
    assert!(find(&rt, &distro_action_key("Legacy", WslDistroAction::SetUp)).is_none());
    assert!(text_of(&rt, &distro_command_key("Legacy")).contains("wsl --set-version Legacy 2"));
    press(&mut rt, &distro_copy_key("Legacy"));
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("wsl --set-version Legacy 2")
    );
}

#[test]
fn wsl_dialog_post_setup_handoff_copies_command_switches_outlook_and_dismisses() {
    let (mut rt, mut replies, recorded) = attached_on(Platform::Windows);
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);

    // Watch a distro in SettingUp so transitioning to Completed raises the handoff.
    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::PairingToWsl,
            },
        )]),
    );

    let mut completed = distro_entry("Ubuntu", 2, true, WslDistroState::PairedRunning);
    completed.remote_name = Some("Ubuntu".to_owned());
    completed.last_setup = Some(WslSetupOutcome::Completed {
        handoff: WslPostSetupHandoff {
            distro: "Ubuntu".to_owned(),
            remote_name: "Ubuntu".to_owned(),
            paired_back: false,
            pair_back_error: Some("windows listener busy".to_owned()),
            linux_executable: "/home/dev/.local/bin/shaman".to_owned(),
            on_login_path: false,
            wsl_command: "wsl -d Ubuntu -- /home/dev/.local/bin/shaman".to_owned(),
            enabled_available_providers: Some(0),
            has_ready_provider: false,
            provider_probe_error: None,
        },
    });
    // Also register the remote in the model so turning outlook works cleanly.
    hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::Remotes(vec![
            fixtures::remote("Ubuntu", "fp-ubuntu", RemoteStatus::Available),
        ])),
    );
    feed_wsl_snapshot(&mut rt, ready_snapshot(vec![completed]));
    let _ = asked(&mut replies);

    assert!(find(&rt, WSL_HANDOFF_KEY).is_some());
    assert!(text_of(&rt, WSL_HANDOFF_SUMMARY_KEY).contains("No enabled available providers"));
    assert!(text_of(&rt, WSL_HANDOFF_PATH_HINT_KEY).contains("login PATH"));
    assert!(text_of(&rt, WSL_HANDOFF_PAIR_BACK_WARNING_KEY).contains("windows listener busy"));
    assert_eq!(
        text_of(&rt, WSL_HANDOFF_SWITCH_OUTLOOK_KEY),
        "Switch outlook to Ubuntu"
    );

    // Copy command uses os::Clipboard and shows notice.
    press(&mut rt, WSL_HANDOFF_COPY_KEY);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some("wsl -d Ubuntu -- /home/dev/.local/bin/shaman")
    );
    assert!(text_of(&rt, WSL_DIALOG_NOTICE_KEY).contains("Copied WSL command to clipboard."));

    // Switch outlook closes dialog and turns Outlook to Ubuntu.
    press(&mut rt, WSL_HANDOFF_SWITCH_OUTLOOK_KEY);
    assert!(find(&rt, WSL_DIALOG_KEY).is_none());
    assert_eq!(
        rt.state.model.outlook(),
        &Outlook::Remote("Ubuntu".to_owned())
    );
}

#[test]
fn wsl_dialog_handoff_done_dismisses_back_to_distro_list_when_providers_ready() {
    let (mut rt, _, _) = attached_on(Platform::Windows);
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);

    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![distro_entry(
            "Ubuntu",
            2,
            true,
            WslDistroState::SettingUp {
                phase: WslSetupPhase::PairingBack,
            },
        )]),
    );

    let mut completed = distro_entry("Ubuntu", 2, true, WslDistroState::PairedRunning);
    completed.remote_name = Some("Ubuntu".to_owned());
    completed.paired_back = true;
    completed.last_setup = Some(WslSetupOutcome::Completed {
        handoff: WslPostSetupHandoff {
            distro: "Ubuntu".to_owned(),
            remote_name: "Ubuntu".to_owned(),
            paired_back: true,
            pair_back_error: None,
            linux_executable: "/home/dev/.local/bin/shaman".to_owned(),
            on_login_path: true,
            wsl_command: "wsl -d Ubuntu -- shaman".to_owned(),
            enabled_available_providers: Some(2),
            has_ready_provider: true,
            provider_probe_error: None,
        },
    });
    feed_wsl_snapshot(&mut rt, ready_snapshot(vec![completed]));

    assert!(find(&rt, WSL_HANDOFF_KEY).is_some());
    assert!(text_of(&rt, WSL_HANDOFF_SUMMARY_KEY).contains("2 enabled providers are ready"));
    assert!(find(&rt, WSL_HANDOFF_COMMAND_KEY).is_none());
    assert!(find(&rt, WSL_HANDOFF_PATH_HINT_KEY).is_none());

    press(&mut rt, WSL_HANDOFF_DONE_KEY);
    assert!(find(&rt, WSL_HANDOFF_KEY).is_none());
    assert!(find(&rt, WSL_DISTRO_LIST_KEY).is_some());
}

#[test]
fn unreachable_sidebar_rows_surface_all_four_wsl_reasons_and_send_wake_intent_on_try_again() {
    let cases = [
        (
            UnreachableReason::WslDistroMissing {
                distro: "Ubuntu".to_owned(),
            },
            "WSL distro Ubuntu is missing",
        ),
        (
            UnreachableReason::WslServerStopped {
                distro: "Ubuntu".to_owned(),
            },
            "Shaman in Ubuntu is stopped",
        ),
        (
            UnreachableReason::WslDistroStopped {
                distro: "Ubuntu".to_owned(),
            },
            "WSL distro Ubuntu is stopped",
        ),
        (
            UnreachableReason::WslUnavailable {
                detail: "wsl.exe missing".to_owned(),
            },
            "WSL unavailable: wsl.exe missing",
        ),
    ];

    for (reason, expected_sentence) in cases {
        let (mut rt, mut replies, _) = attached_on(Platform::Windows);
        let remote = Outlook::Remote("Ubuntu".to_owned());
        hand(
            &mut rt,
            shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::Remotes(vec![
                fixtures::remote("Ubuntu", "fp-ubuntu", RemoteStatus::Unavailable),
            ])),
        );
        rt.update(|w, _| {
            w.choose_scope(SidebarListingScope::Everywhere);
        });
        rt.frame(0.0);

        let status = RecoveryStatus {
            attempt: 1,
            retry_in: Duration::from_millis(50),
            unreachable: Some(reason),
        };
        hand(
            &mut rt,
            shaman_client_runtime::RuntimeEvent::Catalog {
                origin: remote.clone(),
                event: ManagedEvent::Recovering(status),
            },
        );
        hand(
            &mut rt,
            shaman_client_runtime::RuntimeEvent::GraceElapsed(remote.clone()),
        );
        rt.frame(0.0);
        let _ = asked(&mut replies);

        // Sidebar [unreachable] row displays the sentence-case WSL reason.
        assert_eq!(
            text_of(&rt, &unreachable_reason_key("Ubuntu")),
            expected_sentence
        );

        // Pressing "Try again" dispatches RetryCatalogOrigin (which runs the explicit ?wake=true probe).
        press(&mut rt, &unreachable_retry_key("Ubuntu"));
        let sent = asked(&mut replies);
        assert!(
            sent.iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(req)) if req.outlook() == &remote
            )),
            "Try again must send explicit wake retry for {remote:?}: {sent:?}"
        );
    }
}

#[test]
fn wsl_dialog_renders_updating_distro_progress_without_actions() {
    let (mut rt, _, _) = attached_on(Platform::Windows);
    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);

    let mut updating_with_phase = distro_entry(
        "Ubuntu",
        2,
        true,
        WslDistroState::Updating {
            phase: Some("Installing binary".to_owned()),
            detail: Some("Replacing /home/dev/.local/bin/shaman".to_owned()),
        },
    );
    updating_with_phase.remote_name = Some("Ubuntu".to_owned());

    let mut updating_bare = distro_entry(
        "Debian",
        2,
        false,
        WslDistroState::Updating {
            phase: None,
            detail: None,
        },
    );
    updating_bare.remote_name = Some("Debian".to_owned());

    feed_wsl_snapshot(
        &mut rt,
        ready_snapshot(vec![updating_with_phase, updating_bare]),
    );

    let distros = rt.state.model.wsl().distros();
    assert!(distros.iter().all(|d| d.busy));

    let ubuntu_status = text_of(&rt, &distro_status_key("Ubuntu"));
    assert!(
        ubuntu_status.contains("Updating") && ubuntu_status.contains("Installing binary"),
        "expected Updating status with phase, got {ubuntu_status:?}"
    );
    assert_eq!(
        text_of(&rt, &distro_detail_key("Ubuntu")),
        "Replacing /home/dev/.local/bin/shaman"
    );

    let debian_status = text_of(&rt, &distro_status_key("Debian"));
    assert!(
        debian_status.contains("Updating"),
        "expected fallback Updating status, got {debian_status:?}"
    );
    assert!(find(&rt, &distro_detail_key("Debian")).is_none());

    for distro in ["Ubuntu", "Debian"] {
        for action in [
            WslDistroAction::SetUp,
            WslDistroAction::ToggleOptions,
            WslDistroAction::CancelSetup,
            WslDistroAction::SwitchOutlook,
            WslDistroAction::Start,
            WslDistroAction::PairBack,
            WslDistroAction::Update,
            WslDistroAction::SetUpAgain,
            WslDistroAction::Remove,
        ] {
            assert!(
                find(&rt, &distro_action_key(distro, action)).is_none(),
                "Updating distro {distro} must not offer {action:?}"
            );
        }
    }
}

#[test]
fn removing_currently_viewed_wsl_remote_does_not_steal_focus_behind_open_wsl_modal() {
    let (mut rt, mut replies, _) = attached_on(Platform::Windows);
    hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::Remotes(vec![
            fixtures::remote("Ubuntu", "fp-ubuntu", RemoteStatus::Available),
        ])),
    );
    rt.update(|w, _| {
        w.turn_outlook(Outlook::Remote("Ubuntu".to_owned()));
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.model.outlook(),
        &Outlook::Remote("Ubuntu".to_owned())
    );

    let mut running_distro = distro_entry("Ubuntu", 2, true, WslDistroState::PairedRunning);
    running_distro.remote_name = Some("Ubuntu".to_owned());
    feed_wsl_snapshot(&mut rt, ready_snapshot(vec![running_distro]));

    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);
    assert!(find(&rt, WSL_DIALOG_KEY).is_some());
    assert!(!rt.state.composer.focused);

    // Server removes the currently-viewed WSL Remote while the WSL modal is still open.
    hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::Remotes(Vec::new())),
    );

    assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    assert!(find(&rt, WSL_DIALOG_KEY).is_some());
    assert!(
        !rt.state.composer.focused,
        "finish_outlook_left_remote must not focus composer behind the open WSL modal"
    );
    assert_ne!(
        focused_key(&rt).as_deref(),
        Some("composer"),
        "composer must not steal Rune focus underneath the open WSL modal"
    );

    // Closing the WSL modal afterwards restores focus cleanly to the local main foot.
    send_key(&mut rt, RuneKey::Escape, BARE);
    assert!(find(&rt, WSL_DIALOG_KEY).is_none());
    assert!(rt.state.composer.focused);
}

#[test]
fn closing_wsl_dialog_restores_focus_to_surface_that_opened_it() {
    let (mut rt, _, _) = attached_on(Platform::Windows);
    rt.update(|w, _| {
        w.set_model_focus(shaman_client_model::keys::FocusedSurface::Sidebar);
        w.composer.focused = false;
        w.sidebar.search.focused = true;
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.model.focused_surface(),
        shaman_client_model::keys::FocusedSurface::Sidebar
    );
    assert!(rt.state.sidebar.search.focused);

    rt.update(|w, tx| {
        assert!(w.open_wsl_dialog(tx));
    });
    rt.frame(0.0);
    assert!(find(&rt, WSL_DIALOG_KEY).is_some());
    assert!(!rt.state.sidebar.search.focused);
    assert!(!rt.state.composer.focused);

    send_key(&mut rt, RuneKey::Escape, BARE);
    assert!(find(&rt, WSL_DIALOG_KEY).is_none());
    assert_eq!(
        rt.state.model.focused_surface(),
        shaman_client_model::keys::FocusedSurface::Sidebar
    );
    assert!(
        rt.state.sidebar.search.focused,
        "closing the WSL dialog should restore focus to the Sidebar that opened it"
    );
    assert!(!rt.state.composer.focused);
}
