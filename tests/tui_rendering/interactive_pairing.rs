//! Headless rendering and input tests for experimental interactive pairing in
//! `/serve` (`D`) and `/pair` (`L`) (ADR-0118, #1144).

use std::time::{Duration, Instant};

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        EffectiveSettings, InvitePreview, InviteText, IssuedInvite, Relay, RelayListing,
        RelayMachine, RelayMachines, RelayMachinesAnswer, RelayState, Way,
        interactive_pairing::{
            InteractiveCodeSubmitError, InteractiveDesktopCancelAnswer,
            InteractiveDesktopCancelOutcome, InteractiveDesktopState,
            InteractiveDesktopSubmitAnswer, InteractiveLaptopCloseReason, InteractiveLaptopState,
            InteractiveLaptopSubmitAnswer, InteractiveLaptopSubmitOutcome, InteractivePairingRole,
            RedactedInteractiveCode,
        },
    },
    tui::{Application, ApplicationEvent, ApplicationTransition},
};
use uuid::Uuid;

use crate::tui_rendering::support::{
    begin_invite, deliver_listener, deliver_settings, open_at, rendered_application_rows_at,
    type_terminal_text,
};

const RELAY_A: &str = "https://relay-a.example.com";
const RELAY_B: &str = "https://relay-b.example.com";
const DESKTOP_PIN: &str = "1111222233334444111122223333444411112222333344441111222233334444";
const HOSTILE_PEER_NAME: &str = "EVIL-PEER-INJECTED-TEXT-APPROVE-NOW";

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    application
        .take_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("take key")
        .transition
}

fn shown(application: &Application) -> String {
    rendered_application_rows_at(application, 110, 40)
        .into_iter()
        .map(|row| row.replace(['│', '┌', '┐', '└', '┘', '─'], " "))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn deliver_logged_in_relay(application: &mut Application, address: &str) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
            RelayListing {
                instance: Uuid::new_v4(),
                revision: 1,
                relays: vec![Relay {
                    address: address.to_owned(),
                    state: RelayState::LoggedIn,
                    unreachable: None,
                    account: None,
                    login: None,
                    serve_through: true,
                    login_needed_notice: None,
                    pinned_in: None,
                }],
            },
        )))
        .expect("deliver relay");
}

fn open_serve_with_relay_invite(application: &mut Application, interactive_enabled: bool) {
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    settings.interactive_pairing = interactive_enabled;
    deliver_settings(application, settings);
    deliver_listener(application, open_at(7777));
    deliver_logged_in_relay(application, RELAY_A);

    let request = begin_invite(application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: Vec::new(),
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    let ApplicationTransition::IssueInvite { request, .. } = press(application, KeyCode::Enter)
    else {
        panic!("Enter issues invite");
    };
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::UNIX_EPOCH
                    + std::time::Duration::from_secs(1_700_000_600),
                invite: InviteText("shaman-v2-SYNTHETICTESTINVITE".to_owned()),
                ways: vec![Way::Relay(RELAY_A.to_owned())],
                serial: 1,
            },
        })
        .expect("show issued invite");
}

#[test]
fn opt_in_alone_opens_no_attempt_and_full_invites_stay_independent_when_disabled() {
    // 1. Disabled: full invite + QR work cleanly, interactive pairing not offered.
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    open_serve_with_relay_invite(&mut app, false);
    let screen = shown(&app);
    assert!(
        !screen.contains("shaman-v2-SYNTHETICTESTINVITE"),
        "{screen}"
    );
    assert!(screen.contains("q QR code"), "{screen}");
    assert!(
        !screen.contains("p interactive pairing"),
        "interactive pairing key must not appear when setting is off: {screen}"
    );
    // Explicitly pressing `p` while disabled opens NO attempt and explains Experimental setting.
    let transition = press(&mut app, KeyCode::Char('p'));
    assert_eq!(transition, ApplicationTransition::Continue);
    let after_p = shown(&app);
    assert!(
        after_p.contains("Experimental settings"),
        "disabled refusal must name Experimental settings: {after_p}"
    );

    // 2. Enabling `interactive_pairing` opens NO attempt by itself!
    let mut enabled_settings = EffectiveSettings::default();
    enabled_settings.serving.enabled = true;
    enabled_settings.serving.port = 7777;
    enabled_settings.interactive_pairing = true;
    deliver_settings(&mut app, enabled_settings);
    let after_enable = shown(&app);
    assert!(
        after_enable.contains("p interactive pairing"),
        "enabled setting offers explicit key without auto-opening: {after_enable}"
    );
    assert!(
        !after_enable.contains("waiting for the other machine"),
        "opt-in alone must open no attempt: {after_enable}"
    );
}

#[test]
fn serve_interactive_pairing_guides_desktop_screen_keeps_malformed_local_and_clears_on_wrong_code()
{
    let now = Instant::now();
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    app.set_interactive_now_for_tests(now);
    open_serve_with_relay_invite(&mut app, true);

    // Explicit opening via `p`.
    let ApplicationTransition::OpenInteractiveDesktop(open_req) =
        press(&mut app, KeyCode::Char('p'))
    else {
        panic!("p must explicitly open desktop interactive pairing");
    };
    let owner_id = open_req.owner_id;
    assert_eq!(open_req.offered_relays, vec![RELAY_A.to_owned()]);

    // Server pushes ShowingFirstCode.
    app.handle_event(ApplicationEvent::InteractiveDesktopUpdated {
        owner_id,
        state: InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: RELAY_A.to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 95_000,
        },
    })
    .expect("apply showing first code");

    let screen = shown(&app);
    assert!(
        screen.contains("serving server (issuing invite)"),
        "{screen}"
    );
    assert!(screen.contains(RELAY_A), "{screen}");
    assert!(screen.contains("01:35"), "{screen}");
    assert!(screen.contains("K7QF-2MXP"), "{screen}");
    assert!(
        screen.contains("Transfer codes directly between your two intended Shaman screens only."),
        "{screen}"
    );
    assert!(!screen.to_lowercase().contains("approve"), "{screen}");
    assert!(!screen.to_lowercase().contains("codes match"), "{screen}");

    app.handle_terminal_event(InputEvent::Paste("WXYZ2345".into()))
        .unwrap();
    assert!(!shown(&app).contains("WXYZ2345"));
    // Advance 10s and submit malformed look-alike: stays local, never echoes, never extends countdown!
    app.set_interactive_now_for_tests(now + Duration::from_secs(10));
    type_terminal_text(&mut app, "07QF-2MXP");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue,
        "malformed input must stay local and emit no server submission"
    );
    let after_malformed = shown(&app);
    assert!(
        after_malformed.contains("never use 0, O, 1 or I"),
        "{after_malformed}"
    );
    assert!(
        after_malformed.contains("01:25"),
        "countdown must not extend on malformed input: {after_malformed}"
    );

    // Clear typed input and type well-formed wrong code.
    for _ in 0..9 {
        press(&mut app, KeyCode::Backspace);
    }
    type_terminal_text(&mut app, "WXYZ-2345");
    let ApplicationTransition::SubmitInteractiveDesktopCode(submit_req) =
        press(&mut app, KeyCode::Enter)
    else {
        panic!("well-formed code must submit");
    };
    assert_eq!(submit_req.owner_id, owner_id);
    assert_eq!(submit_req.code.canonical(), "WXYZ2345");

    // Server rejects wrong code -> immediately clears displayed code (no stale display!).
    app.handle_event(ApplicationEvent::InteractiveDesktopCodeAnswered {
        owner_id,
        answer: InteractiveDesktopSubmitAnswer::Err {
            error: InteractiveCodeSubmitError::WrongCode,
        },
    })
    .expect("apply wrong code");
    let after_wrong = shown(&app);
    assert!(
        !after_wrong.contains("K7QF-2MXP"),
        "stale verification code must never stay displayed: {after_wrong}"
    );
    assert!(after_wrong.contains("did not match"), "{after_wrong}");
    assert!(after_wrong.contains("Start new attempt"));
    let ApplicationTransition::OpenInteractiveDesktop(next) = press(&mut app, KeyCode::Char('r'))
    else {
        panic!("start again")
    };
    assert_ne!(next.owner_id, owner_id);
    assert!(matches!(
        press(&mut app, KeyCode::Esc),
        ApplicationTransition::CancelInteractiveDesktop { .. }
    ));
    assert!(shown(&app).contains("q QR code"));
}

#[test]
fn serve_uncertain_delivery_explains_and_offers_replacement_review() {
    let now = Instant::now();
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    app.set_interactive_now_for_tests(now);
    open_serve_with_relay_invite(&mut app, true);

    let ApplicationTransition::OpenInteractiveDesktop(open_req) =
        press(&mut app, KeyCode::Char('p'))
    else {
        panic!("open desktop");
    };
    let owner_id = open_req.owner_id;
    app.handle_event(ApplicationEvent::InteractiveDesktopUpdated {
        owner_id,
        state: InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: RELAY_A.to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        },
    })
    .unwrap();

    type_terminal_text(&mut app, "WXYZ2345");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::SubmitInteractiveDesktopCode(_)
    ));
    // Cancel racing release -> UncertainDelivery!
    let ApplicationTransition::CancelInteractiveDesktop {
        owner_id: cancelled,
    } = press(&mut app, KeyCode::Esc)
    else {
        panic!("Esc during live attempt cancels");
    };
    assert_eq!(cancelled, owner_id);
    let mut disabled = EffectiveSettings::default();
    disabled.serving.enabled = true;
    deliver_settings(&mut app, disabled.clone());
    app.handle_event(ApplicationEvent::InteractiveDesktopCancelAnswered {
        owner_id,
        answer: InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
        },
    })
    .unwrap();

    deliver_settings(&mut app, disabled);
    let uncertain = shown(&app);
    assert!(
        !uncertain.contains("K7QF-2MXP"),
        "code must be wiped: {uncertain}"
    );
    assert!(uncertain.contains("uncertain"), "{uncertain}");
    assert!(uncertain.contains("r create replacement"), "{uncertain}");

    let ApplicationTransition::BeginServing { request, .. } = press(&mut app, KeyCode::Char('r'))
    else {
        panic!("review replacement")
    };
    app.handle_event(ApplicationEvent::ServingPrepared {
        request,
        candidates: vec![],
        addresses_unavailable: None,
    })
    .unwrap();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::IssueInvite { request, issuance } = press(&mut app, KeyCode::Enter)
    else {
        panic!("confirm replacement")
    };
    assert_eq!(issuance.ways, vec![Way::Relay(RELAY_A.to_owned())]);

    // Replacement lands -> clears uncertain view and shows the new invite!
    app.handle_event(ApplicationEvent::InviteIssued {
        request,
        invite: IssuedInvite {
            direct: vec![],
            expires_at: std::time::SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(1_700_000_600),
            invite: InviteText("shaman-v2-REPLACEMENTINVITE".to_owned()),
            ways: vec![Way::Relay(RELAY_A.to_owned())],
            serial: 2,
        },
    })
    .unwrap();
    assert!(!shown(&app).contains("shaman-v2-REPLACEMENTINVITE"));
    press(&mut app, KeyCode::Char('t'));
    let replaced = shown(&app);
    assert!(
        replaced.contains("shaman-v2-REPLACEMENTINVITE"),
        "{replaced}"
    );
    assert!(!replaced.contains("uncertain"), "{replaced}");
}

#[test]
fn pair_interactive_flow_chooses_shared_relay_hides_peer_text_and_previews_without_enrolling() {
    let now = Instant::now();
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    app.set_interactive_now_for_tests(now);

    let settings = EffectiveSettings {
        interactive_pairing: true,
        ..EffectiveSettings::default()
    };
    deliver_settings(&mut app, settings);

    // Open `/pair`.
    type_terminal_text(&mut app, "/pair");
    let ApplicationTransition::BeginPairing(find_req) = press(&mut app, KeyCode::Enter) else {
        panic!("/pair must begin pairing");
    };
    app.handle_event(ApplicationEvent::Discovery(
        find_req,
        shaman_client_model::discovery::Answer::Listing(
            shaman_client_model::discovery::LoginSnapshot::logged_in(vec![
                RELAY_A.to_owned(),
                RELAY_B.to_owned(),
            ]),
        ),
    ))
    .unwrap();
    for relay in [RELAY_A, RELAY_B] {
        app.handle_event(ApplicationEvent::Discovery(
            find_req,
            shaman_client_model::discovery::Answer::Report(RelayMachines {
                address: relay.to_owned(),
                answer: RelayMachinesAnswer::Listed {
                    machines: vec![RelayMachine {
                        fingerprint: DESKTOP_PIN.to_owned(),
                        hostname: HOSTILE_PEER_NAME.to_owned(),
                        waiting: true,
                        remote: None,
                    }],
                    cut_short: false,
                },
            }),
        ))
        .unwrap();
    }

    press(&mut app, KeyCode::Down);
    // Choosing the peer on two shared relays opens the shared-relay selector.
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let choose_relay_screen = shown(&app);
    assert!(
        choose_relay_screen.contains(RELAY_A),
        "{choose_relay_screen}"
    );
    assert!(
        choose_relay_screen.contains(RELAY_B),
        "{choose_relay_screen}"
    );
    assert!(
        !choose_relay_screen.contains(HOSTILE_PEER_NAME),
        "peer-controlled hostname must never appear in interactive instructions: {choose_relay_screen}"
    );

    // Move down to RELAY_B and press Enter -> locks to RELAY_B!
    press(&mut app, KeyCode::Down);
    let ApplicationTransition::StartInteractiveLaptop(start_req) = press(&mut app, KeyCode::Enter)
    else {
        panic!("Enter on chosen relay starts locked interactive laptop attempt");
    };
    let owner_id = start_req.owner_id;
    assert_eq!(start_req.expected_serving_pin, DESKTOP_PIN);
    assert_eq!(start_req.selected_relay, RELAY_B);

    // Step 1: AwaitingFirstCode hides both codes, shows role/relay/step/countdown, NO peer text!
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id,
        state: InteractiveLaptopState::AwaitingFirstCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: RELAY_B.to_owned(),
            remaining_ms: 120_000,
        },
    })
    .unwrap();
    let step1 = shown(&app);
    assert!(
        step1.contains("pairing client (receiving invite)"),
        "{step1}"
    );
    assert!(step1.contains(RELAY_B), "{step1}");
    assert!(step1.contains("The invite may expire sooner."));
    assert!(step1.contains("02:00"), "{step1}");
    assert!(step1.contains("Step 1 of 2"), "{step1}");
    assert!(!step1.contains(HOSTILE_PEER_NAME), "{step1}");
    assert!(!step1.contains("WXYZ-2345"), "{step1}");

    app.handle_terminal_event(InputEvent::Paste("WXYZ2345".into()))
        .unwrap();
    assert!(!shown(&app).contains("WXYZ2345"));
    // Malformed entry stays local without extending countdown.
    app.set_interactive_now_for_tests(now + Duration::from_secs(7));
    type_terminal_text(&mut app, "K7QF");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let step1_err = shown(&app);
    assert!(step1_err.contains("eight characters"), "{step1_err}");
    assert!(step1_err.contains("01:53"), "{step1_err}");

    // Complete D -> L entry submits cleanly.
    type_terminal_text(&mut app, "-2MXP");
    let ApplicationTransition::SubmitInteractiveLaptopCode(code_req) =
        press(&mut app, KeyCode::Enter)
    else {
        panic!("well-formed D -> L submits");
    };
    assert_eq!(code_req.owner_id, owner_id);
    assert_eq!(code_req.code.canonical(), "K7QF2MXP");

    app.handle_event(ApplicationEvent::InteractiveLaptopCodeAnswered {
        owner_id,
        answer: InteractiveLaptopSubmitAnswer::Ok {
            outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode,
        },
    })
    .unwrap();

    // Step 2 reveals L -> D only after local check.
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id,
        state: InteractiveLaptopState::ShowingSecondCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: RELAY_B.to_owned(),
            l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
            remaining_ms: 110_000,
        },
    })
    .unwrap();
    let step2 = shown(&app);
    assert!(step2.contains("The invite may expire sooner."));
    assert!(step2.contains("Step 2 of 2"), "{step2}");
    assert!(step2.contains("WXYZ-2345"), "{step2}");
    assert!(!step2.contains(HOSTILE_PEER_NAME), "{step2}");
    assert!(!step2.to_lowercase().contains("approve"), "{step2}");

    // Delivered clears L -> D immediately and lands on ordinary Preview & Confirmation
    // (NOT Redeeming — delivery alone grants nothing!).
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id,
        state: InteractiveLaptopState::Delivered {
            invite: InviteText("shaman-v2-DELIVEREDINVITE".to_owned()),
            preview: InvitePreview {
                hostname: "workstation".to_owned(),
                fingerprint: DESKTOP_PIN.to_owned(),
                ways: vec![Way::Relay(RELAY_B.to_owned())],
                reaches_here: false,
            },
            selected_relay: RELAY_B.to_owned(),
        },
    })
    .unwrap();
    let preview = shown(&app);
    assert!(
        !preview.contains("WXYZ-2345"),
        "L -> D code must be cleared immediately on delivery: {preview}"
    );
    assert!(
        preview.contains(DESKTOP_PIN),
        "ordinary preview must show full serving fingerprint: {preview}"
    );
    assert!(preview.contains(RELAY_B), "{preview}");
    assert!(
        preview.contains("Enter"),
        "preview must still require explicit user confirmation: {preview}"
    );
}

#[test]
fn pair_cancel_and_toggle_off_clear_display_and_emit_cancel() {
    let now = Instant::now();
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    app.set_interactive_now_for_tests(now);

    let settings = EffectiveSettings {
        interactive_pairing: true,
        ..EffectiveSettings::default()
    };
    deliver_settings(&mut app, settings);

    type_terminal_text(&mut app, "/pair");
    let ApplicationTransition::BeginPairing(find_req) = press(&mut app, KeyCode::Enter) else {
        panic!("begin pairing");
    };
    app.handle_event(ApplicationEvent::Discovery(
        find_req,
        shaman_client_model::discovery::Answer::Listing(
            shaman_client_model::discovery::LoginSnapshot::logged_in(vec![RELAY_A.to_owned()]),
        ),
    ))
    .unwrap();
    app.handle_event(ApplicationEvent::Discovery(
        find_req,
        shaman_client_model::discovery::Answer::Report(RelayMachines {
            address: RELAY_A.to_owned(),
            answer: RelayMachinesAnswer::Listed {
                machines: vec![RelayMachine {
                    fingerprint: DESKTOP_PIN.to_owned(),
                    hostname: "workstation".to_owned(),
                    waiting: true,
                    remote: None,
                }],
                cut_short: false,
            },
        }),
    ))
    .unwrap();

    press(&mut app, KeyCode::Down);
    let ApplicationTransition::StartInteractiveLaptop(start_req) = press(&mut app, KeyCode::Enter)
    else {
        panic!("single relay locks immediately");
    };
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id: start_req.owner_id,
        state: InteractiveLaptopState::Closed {
            reason: InteractiveLaptopCloseReason::WrongCode,
        },
    })
    .unwrap();
    assert!(shown(&app).contains("Try again"));
    let ApplicationTransition::StartInteractiveLaptop(retry) = press(&mut app, KeyCode::Char('r'))
    else {
        panic!("retry with the same selected relay")
    };
    assert_ne!(retry.owner_id, start_req.owner_id);
    assert_eq!(retry.selected_relay, start_req.selected_relay);
    let owner_id = retry.owner_id;
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id,
        state: InteractiveLaptopState::ShowingSecondCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: RELAY_A.to_owned(),
            l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
            remaining_ms: 90_000,
        },
    })
    .unwrap();
    assert!(shown(&app).contains("WXYZ-2345"));

    // Toggle off -> Server pushes FeatureDisabled -> clears code immediately!
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id,
        state: InteractiveLaptopState::Closed {
            reason: InteractiveLaptopCloseReason::FeatureDisabled,
        },
    })
    .unwrap();
    let disabled_screen = shown(&app);
    assert!(!disabled_screen.contains("WXYZ-2345"), "{disabled_screen}");
    assert!(
        disabled_screen.contains("turned off in Experimental settings"),
        "{disabled_screen}"
    );

    // Esc steps back to /pair Invite entry without closing /pair; pasting a
    // full invite still works completely independently of interactive_pairing!
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let back = shown(&app);
    assert!(back.contains("Paste invite"), "{back}");

    // Live cancellation in AwaitingFirstCode: pressing Esc while live must emit
    // CancelInteractiveLaptop and wipe the interactive screen immediately.
    let ApplicationTransition::StartInteractiveLaptop(await_req) = press(&mut app, KeyCode::Enter)
    else {
        panic!("re-selecting serving peer starts a new interactive attempt");
    };
    let await_owner = await_req.owner_id;
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id: await_owner,
        state: InteractiveLaptopState::AwaitingFirstCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: RELAY_A.to_owned(),
            remaining_ms: 100_000,
        },
    })
    .unwrap();
    assert!(shown(&app).contains("Step 1 of 2"));
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        ApplicationTransition::CancelInteractiveLaptop {
            owner_id: await_owner,
        }
    );
    let after_await_cancel = shown(&app);
    assert!(
        !after_await_cancel.contains("Step 1 of 2"),
        "{after_await_cancel}"
    );
    assert!(
        after_await_cancel.contains("Paste invite"),
        "{after_await_cancel}"
    );

    // Live cancellation in ShowingSecondCode: pressing Esc while live must emit
    // CancelInteractiveLaptop and immediately wipe the displayed verification code.
    let ApplicationTransition::StartInteractiveLaptop(show_req) = press(&mut app, KeyCode::Enter)
    else {
        panic!("re-selecting serving peer starts another interactive attempt");
    };
    let show_owner = show_req.owner_id;
    app.handle_event(ApplicationEvent::InteractiveLaptopUpdated {
        owner_id: show_owner,
        state: InteractiveLaptopState::ShowingSecondCode {
            role: InteractivePairingRole::LaptopClient,
            selected_relay: RELAY_A.to_owned(),
            l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
            remaining_ms: 90_000,
        },
    })
    .unwrap();
    assert!(shown(&app).contains("WXYZ-2345"));
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        ApplicationTransition::CancelInteractiveLaptop {
            owner_id: show_owner,
        }
    );
    let after_show_cancel = shown(&app);
    assert!(
        !after_show_cancel.contains("WXYZ-2345"),
        "live Esc cancel must wipe displayed code immediately: {after_show_cancel}"
    );
    assert!(
        after_show_cancel.contains("Paste invite"),
        "{after_show_cancel}"
    );
}

#[test]
fn pair_selecting_non_serving_machine_with_interactive_pairing_keeps_status_note() {
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    deliver_settings(
        &mut app,
        EffectiveSettings {
            interactive_pairing: true,
            ..EffectiveSettings::default()
        },
    );

    type_terminal_text(&mut app, "/pair");
    let ApplicationTransition::BeginPairing(find_req) = press(&mut app, KeyCode::Enter) else {
        panic!("begin pairing");
    };
    app.handle_event(ApplicationEvent::Discovery(
        find_req,
        shaman_client_model::discovery::Answer::Listing(
            shaman_client_model::discovery::LoginSnapshot::logged_in(vec![RELAY_A.to_owned()]),
        ),
    ))
    .unwrap();
    app.handle_event(ApplicationEvent::Discovery(
        find_req,
        shaman_client_model::discovery::Answer::Report(RelayMachines {
            address: RELAY_A.to_owned(),
            answer: RelayMachinesAnswer::Listed {
                machines: vec![RelayMachine {
                    fingerprint: DESKTOP_PIN.to_owned(),
                    hostname: "quiet-box".to_owned(),
                    waiting: false,
                    remote: None,
                }],
                cut_short: false,
            },
        }),
    ))
    .unwrap();

    press(&mut app, KeyCode::Down);
    // Choosing a peer that is not currently waiting for a pairing must keep
    // its status note instead of falling through to invite preview.
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let screen = shown(&app);
    assert!(
        !screen.contains("Paste an invite"),
        "choosing a non-serving peer must not fall through to invite preview: {screen}"
    );
    assert!(
        screen.contains("quiet-box")
            && screen.contains("isn’t waiting")
            && !screen.contains("/serve"),
        "expected non-serving machine status note to remain visible: {screen}"
    );
}

#[test]
fn bulk_removal_in_another_client_clears_interactive_codes_even_after_replacement() {
    use shaman::protocol::{InviteStanding, InviteState};
    for replaced in [false, true] {
        let mut app = super::support::access_application()
            .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
        open_serve_with_relay_invite(&mut app, true);
        let ApplicationTransition::OpenInteractiveDesktop(request) =
            press(&mut app, KeyCode::Char('p'))
        else {
            panic!("open interactive pairing")
        };
        let code = || ApplicationEvent::InteractiveDesktopUpdated {
            owner_id: request.owner_id,
            state: InteractiveDesktopState::ShowingFirstCode {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: RELAY_A.to_owned(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 95_000,
            },
        };
        app.handle_event(code()).unwrap();
        assert!(shown(&app).contains("K7QF-2MXP"));
        let standing = |state| {
            ApplicationEvent::Managed(ManagedEvent::InviteStanding(InviteStanding {
                serial: if replaced { 2 } else { 1 },
                state,
                ..Default::default()
            }))
        };
        if replaced {
            app.handle_event(standing(InviteState::Standing)).unwrap();
        }
        app.handle_event(standing(InviteState::Discarded)).unwrap();
        app.handle_event(code()).unwrap();
        let screen = shown(&app);
        for hidden in [
            "K7QF-2MXP",
            "Ctrl+C copy invite",
            "q QR code",
            "p interactive pairing",
            "shaman-v2-SYNTHETICTESTINVITE",
        ] {
            assert!(!screen.contains(hidden), "{screen}");
        }
        let copy = InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(
            app.take_terminal_event(copy).unwrap().transition,
            ApplicationTransition::Continue
        );
    }
}

#[test]
fn busy_clients_keep_paste_and_copy_and_a_relay_choice_is_rechecked() {
    let mut sender = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    open_serve_with_relay_invite(&mut sender, true);
    sender
        .handle_event(ApplicationEvent::Managed(ManagedEvent::InteractiveBusy(
            true,
        )))
        .unwrap();
    assert!(shown(&sender).contains("Ctrl+C copy invite"));
    assert!(!matches!(
        press(&mut sender, KeyCode::Char('p')),
        ApplicationTransition::OpenInteractiveDesktop(_)
    ));
    let mut app = super::support::access_application()
        .with_session_clock(|| shaman_protocol::SessionTimestamp(1_700_000_000_000));
    deliver_settings(
        &mut app,
        EffectiveSettings {
            interactive_pairing: true,
            ..Default::default()
        },
    );
    type_terminal_text(&mut app, "/pair");
    let ApplicationTransition::BeginPairing(req) = press(&mut app, KeyCode::Enter) else {
        panic!()
    };
    use shaman_client_model::discovery::{Answer, LoginSnapshot};
    app.handle_event(ApplicationEvent::Discovery(
        req,
        Answer::Listing(LoginSnapshot::logged_in(vec![
            RELAY_A.into(),
            RELAY_B.into(),
        ])),
    ))
    .unwrap();
    for address in [RELAY_A, RELAY_B] {
        app.handle_event(ApplicationEvent::Discovery(
            req,
            Answer::Report(RelayMachines {
                address: address.into(),
                answer: RelayMachinesAnswer::Listed {
                    machines: vec![RelayMachine {
                        fingerprint: DESKTOP_PIN.into(),
                        hostname: "home".into(),
                        waiting: true,
                        remote: None,
                    }],
                    cut_short: false,
                },
            }),
        ))
        .unwrap();
    }
    let choose = |app: &mut Application| {
        app.take_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
        )))
        .unwrap()
        .transition
    };
    let busy = |app: &mut Application, value| {
        app.handle_event(ApplicationEvent::Managed(ManagedEvent::InteractiveBusy(
            value,
        )))
        .unwrap()
    };
    busy(&mut app, true);
    let screen = shown(&app);
    assert!(
        screen.contains("Paste invite") && screen.contains("in progress"),
        "{screen}"
    );
    press(&mut app, KeyCode::Down);
    assert_eq!(choose(&mut app), ApplicationTransition::Continue);
    assert!(shown(&app).contains("Paste invite"));
    busy(&mut app, false);
    choose(&mut app);
    busy(&mut app, true);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(shown(&app).contains("Choose another relay"));
    busy(&mut app, false);
    choose(&mut app);
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
        RelayListing {
            instance: Uuid::nil(),
            revision: 2,
            relays: vec![],
        },
    )))
    .unwrap();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(
        shown(&app).contains("No current waiting relay"),
        "{}",
        shown(&app)
    );
}
