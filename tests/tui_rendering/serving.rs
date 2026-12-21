//! The Serving user's `/serve` command and overlay.

use shaman_client_model::access::{PeerAnswer, PeerAsk};

use std::net::{Ipv4Addr, SocketAddr};

use crate::support::qr_code::{
    LONG_INVITE, SYNTHETIC_V2_LAN_ONLY, SYNTHETIC_V2_LAN_RELAY, SYNTHETIC_V2_MULTI_ADDRESS,
    read_back_compact,
};
use crate::tui_rendering::support::{
    begin_invite, buffer_rows, deliver_listener, deliver_peers, deliver_settings, offering,
    open_at, rendered_application_buffer, rendered_application_rows, rendered_application_rows_at,
    type_terminal_text,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{buffer::Buffer, style::Color};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        AppearanceMode, AppearanceSettings, EffectiveSettings, InviteStanding, InviteState,
        IssuedInvite, LandingPage, ListenerState, Peer, PeerGrantPreset, Way,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, SemanticCommandId},
};

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    press_with(application, code, KeyModifiers::NONE)
}

fn press_with(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle serving overlay key")
}

#[test]
fn serving_shows_a_fresh_copyable_invite_and_removes_enrolled_peers() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));

    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct(SocketAddr::from((
                Ipv4Addr::new(10, 0, 0, 8),
                7777,
            )))],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };

    let invite = "shaman-v2-example".to_owned();
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: invite.clone().into(),
                serial: 1,
                ways: vec![Way::Direct(SocketAddr::from((
                    Ipv4Addr::new(10, 0, 0, 8),
                    7777,
                )))],
            },
        })
        .expect("show the fresh invite");
    deliver_peers(&mut application, vec![peer("laptop")]);

    let management = rendered_application_rows(&application).join("\n");
    assert!(management.contains("Fresh invite"));
    assert!(!management.contains(&invite));
    assert!(management.contains("Paired peers (1)"), "{management}");
    let laptop = management
        .lines()
        .position(|row| row.contains("laptop · Last seen not recorded"))
        .unwrap_or_else(|| panic!("a peer is listed by the name it gave itself: {management}"));
    assert!(
        management
            .lines()
            .nth(laptop + 1)
            .is_some_and(|row| row.contains("Operate · routine · laptop-f")),
        "and what it may do, and enough of its fingerprint, beneath: {management}"
    );
    assert!(management.contains("Ctrl+C copy"));

    assert_eq!(
        press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL,),
        ApplicationTransition::CopyToClipboard(invite.into())
    );
    // Removing a Peer ends a Pairing, so it is asked for twice: the first
    // press arms it and any other key puts it down again.
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("x confirm removal · any other key cancels")
    );
    assert_eq!(
        press(&mut application, KeyCode::Down),
        ApplicationTransition::Continue
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("x confirm removal")
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::Peers(PeerAsk::Remove {
        paired_at: _,
        request_id,
        peer_id,
    }) = press(&mut application, KeyCode::Char('x'))
    else {
        panic!("second press removes one peer")
    };
    assert_eq!(peer_id, "peer-laptop");
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Removed {
            request_id,
            result: Ok(()),
        }))
        .expect("hear the peer is removed");
    deliver_peers(&mut application, Vec::new());
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("laptop-f")
    );
}

/// Where Serving is on and its listener has failed — Serving could not
/// start, its identity key's store not answering, say — `/serve` asks the
/// Server for Serving again, so it tries once more, and the picker says why
/// where it still cannot.
#[test]
fn serve_asks_for_serving_again_where_its_listener_has_failed() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(
        &mut application,
        ListenerState::Failed {
            reason: "the platform credential store did not answer".to_owned(),
        },
    );

    let request = begin_invite(&mut application);
    let still = "this server's identity key is kept in the platform credential store, which did \
                 not answer";
    application
        .handle_event(ApplicationEvent::ServingPreparationFailed {
            request,
            error: still.to_owned(),
            identity_problem: None,
        })
        .expect("say why serving still cannot start");
    let picker = rendered_application_rows(&application).join(" ");
    assert!(
        picker.contains("platform credential store"),
        "the picker says why: {picker}"
    );
}

#[test]
fn serve_enables_serving_and_invites_only_the_selected_candidate_ways() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.port = 7443;
    deliver_settings(&mut application, settings.clone());

    type_terminal_text(&mut application, "/serve");
    let completion = rendered_application_rows(&application).join("\n");
    assert!(completion.contains("/serve"));
    assert!(completion.contains("Serve this machine"));
    assert_eq!(SemanticCommandId::ServeOpen.as_str(), "serve.open");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "/serve opens turning nothing on"
    );
    for _ in 0..2 {
        assert_eq!(
            press(&mut application, KeyCode::Char('i')),
            ApplicationTransition::Continue
        );
        let review = rendered_application_rows_at(&application, 80, 24).join(" ");
        assert!(
            review.contains("Turn on serving") && review.contains("VPN"),
            "{review}"
        );
        assert_eq!(
            press(&mut application, KeyCode::Esc),
            ApplicationTransition::Continue
        );
    }
    press(&mut application, KeyCode::Char('i'));
    let ApplicationTransition::BeginServing { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("beginning an invite has the server turn serving on");
    };

    settings.serving.enabled = true;
    deliver_settings(&mut application, settings);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![
                Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443))),
                Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 24), 7443))),
            ],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    // The Server tells its Clients where the listener Serving opened listens.
    deliver_listener(&mut application, open_at(7443));

    let ways = rendered_application_rows_at(&application, 120, 28)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(ways.contains("Choose invite addresses"), "{ways}");
    assert!(
        ways.contains("every enrolled peer, including paused and relay-only peers"),
        "{ways}"
    );
    assert!(
        ways.contains("[x] Automatic direct ways (2 addresses)"),
        "{ways}"
    );
    assert!(
        ways.contains("direct TCP: 10.0.0.8:7443, 192.168.1.24:7443"),
        "{ways}"
    );

    // All eligible automatic direct addresses are offered together unless omitted.
    let ApplicationTransition::IssueInvite { issuance, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };
    assert_eq!(
        issuance,
        offering(vec![
            Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443))),
            Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 24), 7443))),
        ])
    );
}

#[test]
fn serve_lists_scroll_to_keep_the_focused_candidate_and_peer_fully_visible() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    let relays = (1..=20)
        .map(|index| shaman::protocol::Relay {
            address: format!("https://relay-{index:02}.example"),
            state: shaman::protocol::RelayState::LoggedIn,
            unreachable: None,
            account: None,
            login: None,
            serve_through: true,
            login_needed_notice: None,
            pinned_in: None,
        })
        .collect::<Vec<_>>();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
            shaman::protocol::RelayListing {
                instance: uuid::Uuid::nil(),
                revision: 1,
                relays,
            },
        )))
        .expect("deliver serving relays");
    let request = begin_invite(&mut application);

    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct(SocketAddr::from((
                Ipv4Addr::new(10, 0, 0, 8),
                7777,
            )))],
            addresses_unavailable: None,
        })
        .expect("load more candidates than one frame holds");
    for _ in 0..20 {
        press(&mut application, KeyCode::Down);
    }
    assert!(
        rendered_application_rows_at(&application, 60, 15)
            .join("\n")
            .contains("https://relay-20.example")
    );
    // Exceeding the relay limit never silently shortens the offer.
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    for _ in 0..4 {
        press(&mut application, KeyCode::Char(' '));
        press(&mut application, KeyCode::Up);
    }
    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };

    let peers = (0..10)
        .map(|index| Peer {
            id: format!("peer-{index}"),
            fingerprint: format!("{index:02}{}", "f".repeat(62)),
            name: format!("machine-{index}"),
            behind: false,
            connected: false,
            paired_at: None,
            last_seen_at: None,
            grant: PeerGrantPreset::Operate.grant().into(),
            identity: None,
            saved_grant: None,
            grant_revision: 0,
            active_paths: Vec::new(),
            network_sharing: Default::default(),
        })
        .collect::<Vec<_>>();
    let long_invite = format!("shaman-v2-{}", "a".repeat(150));
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: long_invite.clone().into(),
                serial: 1,
                ways: vec![Way::Direct(SocketAddr::from((
                    Ipv4Addr::new(10, 0, 0, 8),
                    7777,
                )))],
            },
        })
        .expect("show the invite");
    deliver_peers(&mut application, peers);
    for _ in 1..10 {
        press(&mut application, KeyCode::Down);
    }
    press(&mut application, KeyCode::Char('t'));
    let rows = rendered_application_rows_at(&application, 60, 24);
    let invite_start = rows
        .iter()
        .position(|row| row.contains("shaman-v2-"))
        .expect("Invite text is visible");
    let invite_end = rows
        .iter()
        .position(|row| row.contains("Paired peers (10)"))
        .expect("Peer heading follows the complete invite");
    let selectable_invite = rows[invite_start..invite_end]
        .iter()
        .map(|row| row.trim().trim_matches('│').trim())
        .collect::<String>();
    assert_eq!(selectable_invite, long_invite);
    let focused = rows
        .iter()
        .position(|row| row.contains("› machine-9"))
        .unwrap_or_else(|| panic!("the focused peer is in view: {rows:#?}"));
    assert!(
        rows[focused + 1].contains("09ffffff"),
        "and whole: {rows:#?}"
    );
}

/// `/serve` showing an Invite offering a Relay and direct way, its code the one
/// given.
/// `/serve` showing `invite` alongside `peers`.
fn showing_an_invite_beside(invite: &str, peers: Vec<Peer>) -> Application {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct(SocketAddr::from((
                Ipv4Addr::new(10, 0, 0, 8),
                7777,
            )))],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: invite.into(),
                serial: 1,
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
            },
        })
        .expect("show the invite");
    deliver_peers(&mut application, peers);
    application
}

/// `/serve` showing an Invite offering this machine's address alone, as serial
/// `serial` of its Server's.
fn showing_a_direct_invite(serial: u64) -> Application {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    let request = begin_invite(&mut application);
    let way = Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7777)));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: "shaman-v2-direct-string".into(),
                serial,
                ways: vec![way],
            },
        })
        .expect("show the invite");
    application
}

fn told_invite(application: &mut Application, serial: u64, state: InviteState) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::InviteStanding(
            InviteStanding {
                bound: vec![],
                serial,
                state,
                live: None,
                redeemed_by: None,
            },
        )))
        .expect("take how the invite stands");
}

/// However an Invite on screen comes to end, by whichever surface, it is shown no
/// longer, nothing copies it, and the reader is told why and what to do.
#[test]
fn an_invite_that_ended_is_said_to_and_can_be_neither_read_nor_copied() {
    for (serial, state, why) in [
        (
            8,
            InviteState::Standing,
            "A newer invite has replaced this one",
        ),
        (7, InviteState::Expired, "It expired unredeemed"),
        (7, InviteState::Spent, "It has been redeemed"),
        (7, InviteState::Discarded, "Serving stopped"),
    ] {
        let mut application = showing_a_direct_invite(7);
        let shown = rendered_application_rows(&application).join("\n");
        assert!(shown.contains("Fresh invite"), "{shown}");
        assert!(!shown.contains("shaman-v2-direct-string"), "{shown}");
        press(&mut application, KeyCode::Char('t'));
        assert!(
            rendered_application_rows(&application)
                .join("")
                .contains("shaman-v2-direct-string")
        );
        assert!(shown.contains("Ctrl+C copy invite"), "{shown}");

        told_invite(&mut application, serial, state);
        let shown = rendered_application_rows(&application).join(" ");
        assert!(!shown.contains("Fresh invite"), "{state:?}: {shown}");
        assert!(!shown.contains("shaman-v2-direct-string"), "{shown}");
        assert!(shown.contains("This invite no longer works"), "{shown}");
        assert!(shown.contains(why), "{shown}");
        assert!(
            shown.contains("i issue invite"),
            "how to get another: {shown}"
        );
        assert!(!shown.contains("Ctrl+C copy invite"), "{shown}");
        assert_eq!(
            press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
            ApplicationTransition::Continue,
            "nothing dead reaches the clipboard"
        );
    }
}

/// The Server may tell of an Invite before this Client hears it was issued, or of
/// one before it: neither ends what is shown.
#[test]
fn an_invite_is_ended_only_by_what_is_said_of_it_or_of_a_later_one() {
    let mut application = showing_a_direct_invite(7);
    press(&mut application, KeyCode::Char('t'));
    told_invite(&mut application, 6, InviteState::Expired);
    told_invite(&mut application, 7, InviteState::Standing);
    let shown = rendered_application_rows(&application).join("\n");
    assert!(shown.contains("shaman-v2-direct-string"), "{shown}");
    assert!(matches!(
        press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(_)
    ));
}

/// An Invite told of as ended before the answer issuing it lands is shown ended.
#[test]
fn an_invite_said_to_have_ended_before_it_was_shown_is_shown_ended() {
    let mut application = super::support::access_application();
    told_invite(&mut application, 9, InviteState::Standing);
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    let request = begin_invite(&mut application);
    let way = Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7777)));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    ));
    assert!(
        rendered_application_rows(&application)
            .join(" ")
            .contains("previous copy")
    );
    let ApplicationTransition::IssueInvite { request, issuance } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Confirm replacement")
    };
    assert_eq!(issuance.reviewed_invite, Some(9));
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: "shaman-v2-direct-string".into(),
                serial: 8,
                ways: vec![way],
            },
        })
        .expect("show the invite");
    let shown = rendered_application_rows(&application).join(" ");
    assert!(shown.contains("This invite no longer works"), "{shown}");
    assert!(!shown.contains("shaman-v2-direct-string"), "{shown}");
}

/// Reopening `/serve` says an Invite stands however it was issued, since Enter
/// replaces it; and not once it has ended.
#[test]
fn reopening_serve_says_an_invite_with_no_code_stands() {
    let reopened = |state| {
        let mut application = showing_a_direct_invite(7);
        told_invite(&mut application, 7, state);
        press(&mut application, KeyCode::Esc);
        let request = begin_invite(&mut application);
        application
            .handle_event(ApplicationEvent::ServingPrepared {
                request,
                candidates: vec![Way::Direct(SocketAddr::from((
                    Ipv4Addr::new(10, 0, 0, 8),
                    7777,
                )))],
                addresses_unavailable: None,
            })
            .expect("load serving candidates");
        rendered_application_rows(&application).join(" ")
    };
    let shown = reopened(InviteState::Standing);
    assert!(
        shown.contains("The invite issued last still stands"),
        "{shown}"
    );
    let shown = reopened(InviteState::Spent);
    assert!(!shown.contains("still stands"), "{shown}");
}

/// A Peer this Server refused as too old stays enrolled, and is listed as
/// the side to update, in words that say nothing of versions.
#[test]
fn a_peer_refused_as_too_old_is_listed_as_the_side_to_update() {
    let peer = |name: &str, behind| Peer {
        id: format!("peer-{name}"),
        fingerprint: format!("{name}-fingerprint"),
        name: name.to_owned(),
        behind,
        connected: false,
        paired_at: None,
        last_seen_at: None,
        grant: Default::default(),
        identity: None,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        network_sharing: Default::default(),
    };
    let application = showing_an_invite_beside(
        "shaman-v2-long-string",
        vec![peer("laptop", true), peer("phone", false)],
    );

    let rows = rendered_application_rows_at(&application, 100, 40);
    let laptop = rows
        .iter()
        .position(|row| row.contains("laptop-f"))
        .expect("the laptop is listed");
    assert!(
        rows[laptop + 1].contains("Too old · update Shaman there"),
        "{}",
        rows.join("\n")
    );
    let phone = rows
        .iter()
        .position(|row| row.contains("phone-fi"))
        .expect("the phone is listed");
    assert!(
        !rows[phone + 1].contains("update Shaman"),
        "{}",
        rows.join("\n")
    );
    assert!(!rows.join("\n").to_lowercase().contains("version"));
}

/// The ink and ground a QR code is drawn in, the colour cube's black and white.
const DARK_INDEX: u8 = 16;
const LIGHT_INDEX: u8 = 231;
const DARK: Color = Color::Indexed(DARK_INDEX);
const LIGHT: Color = Color::Indexed(LIGHT_INDEX);

/// `/serve` showing [`LONG_INVITE`], issued as serial 7, in the theme `theme`
/// asks for, where it asks for one.
fn showing_a_long_invite(theme: Option<(&str, AppearanceMode)>) -> Application {
    showing_an_invite(LONG_INVITE, theme)
}

/// `/serve` showing `invite_text`, issued as serial 7, in the theme `theme`
/// asks for, where it asks for one.
fn showing_an_invite(invite_text: &str, theme: Option<(&str, AppearanceMode)>) -> Application {
    delivered(invite_text, theme, 'i')
}

#[test]
fn the_phone_command_starts_review_from_outside_the_serve_overlay() {
    let mut app = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    deliver_settings(&mut app, settings);
    deliver_listener(&mut app, open_at(7777));
    let transition = app
        .handle_event(ApplicationEvent::Command(
            shaman::tui::CommandId::InvokeSemantic(SemanticCommandId::ServeInvitePhone),
        ))
        .unwrap();
    assert!(matches!(
        transition,
        ApplicationTransition::BeginServing { .. }
    ));
}

#[test]
fn phone_delivery_uses_the_same_review_then_shows_the_complete_code() {
    let mut app = delivered(SYNTHETIC_V2_LAN_RELAY, None, 'm');
    let frame = rendered_application_buffer(&app, 80, 24);
    assert_eq!(
        read_back_compact(&drawn_code(&frame)).as_deref(),
        Some(SYNTHETIC_V2_LAN_RELAY)
    );
    assert!(
        buffer_rows(&frame)
            .join(" ")
            .contains("Confirm on your phone")
    );
    assert!(app.client_model().issuance().showing_qr);
    press(&mut app, KeyCode::Esc);
    assert!(!app.client_model().issuance().showing_qr);
    assert!(drawn_code(&rendered_application_buffer(&app, 80, 24)).is_empty());
    for showing in [true, false] {
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.client_model().issuance().showing_qr, showing);
    }
}

fn delivered(invite_text: &str, theme: Option<(&str, AppearanceMode)>, key: char) -> Application {
    let mut application = super::support::access_application()
        .with_session_clock(|| shaman::protocol::SessionTimestamp(0));
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7777;
    if let Some((theme, mode)) = theme {
        settings.appearance = AppearanceSettings {
            theme: theme.to_owned(),
            mode,
            landing_page: LandingPage::Fancy,
            show_icons: false,
        };
    }
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    let request = super::support::begin_delivery(&mut application, key);
    if key == 'm' {
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::ServingListener(
                ListenerState::default(),
                false,
            )))
            .unwrap();
        deliver_listener(&mut application, open_at(7777));
    }
    let way = Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 7777)));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load serving candidates");
    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(600),
                invite: invite_text.into(),
                serial: 7,
                ways: vec![way],
            },
        })
        .expect("show the invite");
    deliver_peers(&mut application, vec![peer("laptop")]);
    application
}

fn peer(name: &str) -> Peer {
    Peer {
        id: format!("peer-{name}"),
        fingerprint: format!("{name}-fingerprint"),
        name: name.to_owned(),
        behind: false,
        connected: false,
        paired_at: None,
        last_seen_at: None,
        grant: PeerGrantPreset::Operate.grant().into(),
        identity: None,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        network_sharing: Default::default(),
    }
}

/// The Compact QR code a frame drew, as `(fg, bg, glyph)` cells per row:
/// every cell must use fixed black/white cube indices (`DARK`/`LIGHT`) and
/// only `' '` or `'▄'`.
fn drawn_code(buffer: &Buffer) -> Vec<Vec<(u8, u8, char)>> {
    let area = buffer.area;
    (0..area.height)
        .map(|row| {
            (0..area.width)
                .map(|column| &buffer[(column, row)])
                .filter(|cell| {
                    (cell.bg == LIGHT && cell.fg == DARK) || (cell.bg == DARK && cell.fg == LIGHT)
                })
                .map(|cell| {
                    let fg = match cell.fg {
                        Color::Indexed(index) => index,
                        other => panic!("expected indexed QR fg, got {other:?}"),
                    };
                    let bg = match cell.bg {
                        Color::Indexed(index) => index,
                        other => panic!("expected indexed QR bg, got {other:?}"),
                    };
                    let mut chars = cell.symbol().chars();
                    let glyph = chars.next().expect("non-empty cell symbol");
                    assert!(chars.next().is_none(), "single glyph per QR cell");
                    assert!(
                        matches!(glyph, ' ' | '▄'),
                        "Compact QR must draw only space or lower half block, got {glyph:?}"
                    );
                    (fg, bg, glyph)
                })
                .collect::<Vec<_>>()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

/// The columns and rows the QR code of [`LONG_INVITE`] takes, its caption's row
/// beneath it among them.
fn code_size() -> (u16, u16) {
    let modules = qrcode::QrCode::with_error_correction_level(LONG_INVITE, qrcode::EcLevel::L)
        .unwrap()
        .width()
        + 4;
    (modules as u16, modules.div_ceil(2) as u16 + 1)
}

/// The code is drawn only when asked, in place of the overlay, holding the bare
/// Invite: in half-blocks at the lowest error-correction level, with a
/// two-module margin, dark on light whatever the theme.
#[test]
fn q_draws_the_invite_as_a_qr_code_in_place_of_the_overlay_whatever_the_theme() {
    for theme in [
        None,
        Some(("github", AppearanceMode::Light)),
        Some(("github", AppearanceMode::Dark)),
    ] {
        let mut application = showing_a_long_invite(theme);
        let overlay = rendered_application_buffer(&application, 120, 60);
        assert!(drawn_code(&overlay).is_empty(), "drawn only when asked");
        assert!(
            buffer_rows(&overlay).join("\n").contains("q QR code"),
            "the key is offered"
        );

        assert_eq!(
            press(&mut application, KeyCode::Char('q')),
            ApplicationTransition::Continue
        );
        let frame = rendered_application_buffer(&application, 120, 60);
        let text = buffer_rows(&frame).join("\n");
        assert!(
            !text.contains("Fresh invite"),
            "in place of the overlay: {text}"
        );
        assert!(!text.contains(LONG_INVITE), "never as text");
        assert!(
            text.contains("Scan it with Shaman. Confirm on your phone"),
            "{text}"
        );
        let code = drawn_code(&frame);
        let (columns, rows) = code_size();
        assert_eq!(code.len(), usize::from(rows - 1), "{theme:?}");
        assert!(code.iter().all(|row| row.len() == usize::from(columns)));
        // Two modules of margin: a whole light row above, two light columns
        // either side, and light bottom padding.
        let light_blank = (DARK_INDEX, LIGHT_INDEX, ' ');
        assert!(code[0].iter().all(|&cell| cell == light_blank));
        assert!(code.last().unwrap().iter().all(|&cell| cell == light_blank));
        assert!(code.iter().all(|row| {
            row[0] == light_blank
                && row[1] == light_blank
                && row[row.len() - 2] == light_blank
                && row[row.len() - 1] == light_blank
        }));
        assert_eq!(
            read_back_compact(&code).as_deref(),
            Some(LONG_INVITE),
            "{theme:?}"
        );
    }
}

/// Esc goes back from the code to the overlay, and a second closes it.
#[test]
fn esc_takes_the_code_down_back_to_the_overlay() {
    let mut application = showing_a_long_invite(None);
    press(&mut application, KeyCode::Char('q'));
    press(&mut application, KeyCode::Char('x'));
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let frame = rendered_application_buffer(&application, 120, 60);
    assert!(drawn_code(&frame).is_empty());
    let text = buffer_rows(&frame).join("\n");
    assert!(text.contains("Fresh invite"), "{text}");
    assert!(
        !text.contains("x confirm removal"),
        "no key acted on the overlay beneath the code: {text}"
    );
    press(&mut application, KeyCode::Char('q'));
    press(&mut application, KeyCode::Char('q'));
    assert!(drawn_code(&rendered_application_buffer(&application, 120, 60)).is_empty());
    press(&mut application, KeyCode::Esc);
    assert!(
        !buffer_rows(&rendered_application_buffer(&application, 120, 60))
            .join("\n")
            .contains("Paired peers"),
        "closed"
    );
}

/// A terminal too small for the code says what size it needs, rather than draw a
/// code nobody could scan.
#[test]
fn a_terminal_too_small_for_the_code_says_what_size_it_needs() {
    let mut application = showing_a_long_invite(None);
    press(&mut application, KeyCode::Char('q'));
    let (columns, rows) = code_size();
    for (width, height) in [(columns - 1, rows + 5), (columns + 5, rows - 1)] {
        let frame = rendered_application_buffer(&application, width, height);
        assert!(drawn_code(&frame).is_empty(), "{width}x{height}");
        let text = buffer_rows(&frame).join(" ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains(&format!("needs {columns} columns by {rows} rows")),
            "{text}"
        );
        assert!(
            text.contains(&format!("it is {width} by {height}")),
            "{text}"
        );
    }
    let frame = rendered_application_buffer(&application, columns, rows);
    assert_eq!(
        read_back_compact(&drawn_code(&frame)).as_deref(),
        Some(LONG_INVITE),
        "just fits"
    );
}

/// Redeemed, the code closes on the overlay, which says which Peer paired and
/// lists it.
#[test]
fn a_redeemed_invite_closes_the_code_on_the_overlay_saying_which_peer_paired() {
    let mut application = showing_a_long_invite(None);
    press(&mut application, KeyCode::Char('q'));
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::InviteStanding(
            InviteStanding {
                bound: vec![],
                serial: 7,
                state: InviteState::Spent,
                live: None,
                redeemed_by: Some(peer("phone")),
            },
        )))
        .expect("take how the invite stands");
    deliver_peers(&mut application, vec![peer("laptop"), peer("phone")]);
    let frame = rendered_application_buffer(&application, 120, 60);
    assert!(drawn_code(&frame).is_empty(), "the code is down");
    let rows = buffer_rows(&frame);
    let text = rows.join("\n");
    assert!(text.contains("Paired with phone"), "{text}");
    assert!(
        text.contains("› phone · Last seen"),
        "listed among the peers, the keys on it: {text}"
    );
    assert!(text.contains("laptop-f"), "{text}");
    assert!(!text.contains("q QR code"), "nothing left to draw: {text}");
    assert_eq!(
        press(&mut application, KeyCode::Char('q')),
        ApplicationTransition::Continue
    );
    assert!(drawn_code(&rendered_application_buffer(&application, 120, 60)).is_empty());
}

/// Expired or superseded, the code is taken down and the view says so.
#[test]
fn an_invite_expired_or_superseded_takes_the_code_down_saying_so() {
    for (serial, state, why) in [
        (7, InviteState::Expired, "It expired unredeemed"),
        (
            8,
            InviteState::Standing,
            "A newer invite has replaced this one",
        ),
        (7, InviteState::Discarded, "Serving stopped"),
    ] {
        let mut application = showing_a_long_invite(None);
        press(&mut application, KeyCode::Char('q'));
        told_invite(&mut application, serial, state);
        let frame = rendered_application_buffer(&application, 120, 60);
        assert!(drawn_code(&frame).is_empty(), "{state:?}");
        let text = buffer_rows(&frame).join(" ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains("This invite no longer works"), "{text}");
        assert!(text.contains(why), "{text}");
        assert!(text.contains("QR code is taken down"), "{text}");
        assert!(
            !text.contains("Paired peers"),
            "still in place of the overlay"
        );
        press(&mut application, KeyCode::Esc);
        let text = buffer_rows(&rendered_application_buffer(&application, 120, 60)).join(" ");
        assert!(text.contains("This invite no longer works"), "{text}");
        assert!(text.contains("Paired peers"), "{text}");
    }
}

/// Every key the overlay offers is shown whole, however many Rows the keys wrap
/// across: the Peers take what is left above them.
#[test]
fn every_key_is_shown_beside_a_live_code_and_peers_at_any_size() {
    let hints = [
        "Ctrl+C copy invite",
        "q QR code",
        "Enter edit access",
        "i issue invite",
        "x remove",
        "Esc close",
    ];
    let peers = |count: usize| {
        (0..count)
            .map(|index| peer(&format!("machine-{index}")))
            .collect::<Vec<_>>()
    };
    for (invite, peers, (width, height)) in [
        ("shaman-v2-long-string", peers(1), (80, 24)),
        (LONG_INVITE, peers(1), (80, 24)),
        (LONG_INVITE, peers(4), (80, 24)),
        (LONG_INVITE, peers(3), (140, 40)),
        (LONG_INVITE, peers(6), (200, 60)),
    ] {
        let application = showing_an_invite_beside(invite, peers);
        let rows = rendered_application_rows_at(&application, width, height);
        let text = rows.join("\n");
        for hint in hints {
            assert!(
                rows.iter().any(|row| row.contains(hint)),
                "{hint} at {width}x{height}: {text}"
            );
        }
        assert!(
            text.contains("› machine-0"),
            "the peer the keys are on: {text}"
        );
    }
}

/// A peer that paired and was then removed is no longer said to have paired.
#[test]
fn a_peer_removed_after_it_paired_is_no_longer_said_to_have() {
    let mut application = showing_a_long_invite(None);
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::InviteStanding(
            InviteStanding {
                bound: vec![],
                serial: 7,
                state: InviteState::Spent,
                live: None,
                redeemed_by: Some(peer("phone")),
            },
        )))
        .expect("take how the invite stands");
    deliver_peers(&mut application, vec![peer("laptop"), peer("phone")]);
    let text = rendered_application_rows_at(&application, 120, 60).join("\n");
    assert!(text.contains("Paired with phone"), "{text}");
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::Peers(PeerAsk::Remove {
        paired_at: _,
        request_id,
        peer_id,
    }) = press(&mut application, KeyCode::Char('x'))
    else {
        panic!("second press removes one peer")
    };
    assert_eq!(peer_id, "peer-phone");
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Removed {
            request_id,
            result: Ok(()),
        }))
        .expect("hear the peer is removed");
    deliver_peers(&mut application, vec![peer("laptop")]);
    let text = rendered_application_rows_at(&application, 120, 60).join("\n");
    assert!(!text.contains("Paired with phone"), "{text}");
    assert!(!text.contains("phone-fi"), "{text}");
    assert!(text.contains("This invite no longer works"), "{text}");
}

/// With a removal armed, `q` only puts it down, as any other key does, rather
/// than draw the code as well.
#[test]
fn q_with_a_removal_armed_only_cancels_the_removal() {
    let mut application = showing_a_long_invite(None);
    press(&mut application, KeyCode::Char('x'));
    assert!(
        rendered_application_rows_at(&application, 120, 60)
            .join("\n")
            .contains("x confirm removal")
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('q')),
        ApplicationTransition::Continue
    );
    let frame = rendered_application_buffer(&application, 120, 60);
    assert!(drawn_code(&frame).is_empty(), "no code drawn");
    let text = buffer_rows(&frame).join("\n");
    assert!(!text.contains("x confirm removal"), "{text}");
    assert!(text.contains("Fresh invite"), "{text}");
    press(&mut application, KeyCode::Char('q'));
    assert!(!drawn_code(&rendered_application_buffer(&application, 120, 60)).is_empty());
}

/// All three synthetic v2 Invite fixtures render in Compact form with exact
/// dimensions (`LAN + relay` 45 × 24, `LAN only` 41 × 22, `multi-address` 53 × 28),
/// fixed black/white cells independent of theme, two light modules per edge,
/// one caption row, and decode back to the exact invite string.
#[test]
fn v2_synthetic_fixtures_render_compact_with_exact_dimensions_caption_and_decode() {
    let light_blank = (DARK_INDEX, LIGHT_INDEX, ' ');
    let cases = [
        ("LAN + relay", SYNTHETIC_V2_LAN_RELAY, (45_u16, 24_u16)),
        ("LAN only", SYNTHETIC_V2_LAN_ONLY, (41_u16, 22_u16)),
        (
            "Multi-address",
            SYNTHETIC_V2_MULTI_ADDRESS,
            (53_u16, 28_u16),
        ),
    ];

    for (name, invite, (cols, rows_with_caption)) in cases {
        for theme in [
            None,
            Some(("github", AppearanceMode::Light)),
            Some(("github", AppearanceMode::Dark)),
        ] {
            let mut application = showing_an_invite(invite, theme);
            assert_eq!(
                press(&mut application, KeyCode::Char('q')),
                ApplicationTransition::Continue
            );

            // Exact minimum terminal dimensions must fit the code + 1 caption row.
            let frame = rendered_application_buffer(&application, cols, rows_with_caption);
            let code = drawn_code(&frame);
            assert_eq!(
                code.len(),
                usize::from(rows_with_caption - 1),
                "{name} {theme:?}: QR row count"
            );
            assert!(
                code.iter().all(|row| row.len() == usize::from(cols)),
                "{name} {theme:?}: QR column count"
            );
            assert!(
                code[0].iter().all(|&cell| cell == light_blank),
                "{name} {theme:?}: top 2-module light margin"
            );
            assert!(
                code.last().unwrap().iter().all(|&cell| cell == light_blank),
                "{name} {theme:?}: bottom light margin and odd-row light padding"
            );
            assert!(
                code.iter().all(|row| {
                    row[0] == light_blank
                        && row[1] == light_blank
                        && row[row.len() - 2] == light_blank
                        && row[row.len() - 1] == light_blank
                }),
                "{name} {theme:?}: side 2-module light margins"
            );
            assert_eq!(
                read_back_compact(&code).as_deref(),
                Some(invite),
                "{name} {theme:?}: round-trip decode"
            );

            // Exactly one caption row sits beneath the code.
            let text_rows = buffer_rows(&frame);
            assert_eq!(
                text_rows.len(),
                usize::from(rows_with_caption),
                "{name}: total height"
            );
            let caption_row = text_rows.last().unwrap();
            assert!(
                caption_row.contains("Scan it with Shaman"),
                "{name}: caption row present: {caption_row:?}"
            );

            // Pressing c or Ctrl+C while viewing the QR code copies the complete invite.
            assert_eq!(
                press(&mut application, KeyCode::Char('c')),
                ApplicationTransition::CopyToClipboard(invite.into()),
                "{name}: c copies complete invite from QR view"
            );
            assert_eq!(
                press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
                ApplicationTransition::CopyToClipboard(invite.into()),
                "{name}: Ctrl+C copies complete invite from QR view"
            );
        }
    }
}

/// In an 80 × 24 terminal, `LAN + relay` (45 × 24) and `LAN only` (41 × 22)
/// draw and decode whole with the complete caption, while `multi-address`
/// (53 × 28) shows required dimensions + copy fallback; resizing up to 80 × 28
/// draws and decodes it, and shrinking back to 80 × 24 restores the fallback.
#[test]
fn eighty_by_twenty_four_layout_and_resize_between_code_and_copy_fallback() {
    for (name, invite) in [
        ("LAN + relay", SYNTHETIC_V2_LAN_RELAY),
        ("LAN only", SYNTHETIC_V2_LAN_ONLY),
    ] {
        let mut application = showing_an_invite(invite, None);
        press(&mut application, KeyCode::Char('q'));
        let frame = rendered_application_buffer(&application, 80, 24);
        let code = drawn_code(&frame);
        assert_eq!(
            read_back_compact(&code).as_deref(),
            Some(invite),
            "{name} fits and decodes in 80 × 24"
        );
        let text = buffer_rows(&frame).join("\n");
        assert!(
            text.contains(
                "Scan it with Shaman. Confirm on your phone · c copy invite · q or Esc back"
            ),
            "{name} full caption fits in 80 × 24: {text}"
        );
    }

    // Multi-address (53 × 28) is too tall for 80 × 24: must show required size
    // and offer copy fallback, then draw cleanly when resized to 80 × 28.
    let mut multi = showing_an_invite(SYNTHETIC_V2_MULTI_ADDRESS, None);
    press(&mut multi, KeyCode::Char('q'));

    let too_small = rendered_application_buffer(&multi, 80, 24);
    assert!(
        drawn_code(&too_small).is_empty(),
        "must not draw partial QR in 80 × 24"
    );
    let fallback_text = buffer_rows(&too_small)
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        fallback_text.contains("needs 53 columns by 28 rows"),
        "{fallback_text}"
    );
    assert!(fallback_text.contains("it is 80 by 24"), "{fallback_text}");
    assert!(fallback_text.contains("c copy invite"), "{fallback_text}");
    assert_eq!(
        press(&mut multi, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(SYNTHETIC_V2_MULTI_ADDRESS.into()),
        "copy fallback copies complete multi-address invite"
    );
    assert_eq!(
        press_with(&mut multi, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(SYNTHETIC_V2_MULTI_ADDRESS.into())
    );

    // Enlarging the terminal to 80 × 28 renders and decodes the exact code.
    let enlarged = rendered_application_buffer(&multi, 80, 28);
    assert_eq!(
        read_back_compact(&drawn_code(&enlarged)).as_deref(),
        Some(SYNTHETIC_V2_MULTI_ADDRESS),
        "resizing to 80 × 28 draws and decodes multi-address invite"
    );

    // Shrinking back to 80 × 24 hides the code again and keeps copy working.
    let shrunk = rendered_application_buffer(&multi, 80, 24);
    assert!(drawn_code(&shrunk).is_empty());
    assert_eq!(
        press(&mut multi, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(SYNTHETIC_V2_MULTI_ADDRESS.into())
    );
}

/// Above QR 40-L capacity, `/serve` QR view explains no QR is drawn and still
/// copies the complete invite string via `c` and `Ctrl+C`, and refuses to copy
/// once the invite has ended.
#[test]
fn invite_above_qr_capacity_offers_copy_fallback_and_ended_invite_refuses_copy() {
    let overflow_invite = format!("shaman-v2-{}", "A".repeat(5548));
    assert_eq!(overflow_invite.len(), 5558);

    let mut application = showing_an_invite(&overflow_invite, None);
    press(&mut application, KeyCode::Char('q'));

    let frame = rendered_application_buffer(&application, 80, 24);
    assert!(drawn_code(&frame).is_empty());
    let text = buffer_rows(&frame)
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("No QR code is drawn") && text.contains("review fewer ways"),
        "{text}"
    );
    assert!(text.contains("c copy invite"), "{text}");
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(overflow_invite.clone().into()),
        "c copies complete 5,558-character invite above QR capacity"
    );
    assert_eq!(
        press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(overflow_invite.into()),
        "Ctrl+C copies complete 5,558-character invite above QR capacity"
    );

    // Once the invite expires, QR view must neither offer copy nor copy it.
    told_invite(&mut application, 7, InviteState::Expired);
    let ended_frame = rendered_application_buffer(&application, 80, 24);
    let ended_text = buffer_rows(&ended_frame).join("\n");
    assert!(!ended_text.contains("c copy invite"), "{ended_text}");
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::Continue,
        "expired invite must not be copied"
    );
}

#[test]
fn overflow_returns_to_phone_review_and_requires_confirmation_before_replacing() {
    let secret = format!("shaman-v2-{}", "A".repeat(5548));
    let mut app = delivered(&secret, None, 'm');
    assert!(
        rendered_application_rows_at(&app, 80, 24)
            .join(" ")
            .contains("No QR code")
    );
    press(&mut app, KeyCode::Esc);
    assert!(!app.client_model().issuance().showing_qr);
    let ApplicationTransition::BeginServing { request, .. } = press(&mut app, KeyCode::Char('m'))
    else {
        panic!("review replacement")
    };
    app.handle_event(ApplicationEvent::ServingPrepared {
        request,
        candidates: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
        addresses_unavailable: None,
    })
    .unwrap();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(
        app.client_model()
            .private_invite(std::time::UNIX_EPOCH)
            .is_some_and(|i| i.invite.0 == secret)
    );
    let ApplicationTransition::IssueInvite { issuance, .. } = press(&mut app, KeyCode::Enter)
    else {
        panic!("explicit confirmation issues replacement")
    };
    assert_eq!(issuance.reviewed_invite, Some(7));
}

#[test]
fn serve_disclosure_omission_stale_regenerate_and_passive_summary() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7443;
    settings.serving.hostnames = vec!["workstation.home.arpa".to_owned()];
    settings.serving.discovery = true;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7443));

    // Passive `/serve` summary separates TCP listener, LAN discovery, and hostnames,
    // with zero UDP claims and zero discovery secrets.
    type_terminal_text(&mut application, "/serve");
    press(&mut application, KeyCode::Enter);
    let summary = rendered_application_rows_at(&application, 100, 26).join("\n");
    assert!(summary.contains("TCP"), "{summary}");
    assert!(summary.contains("7443"), "{summary}");
    assert!(summary.contains("LAN discovery:"), "{summary}");
    assert!(summary.contains("workstation.home.arpa"), "{summary}");
    assert!(!summary.to_lowercase().contains("udp"), "{summary}");
    assert!(
        !summary.to_lowercase().contains("discovery_secret"),
        "{summary}"
    );

    // Opening invite creation shows all-peer disclosure (including paused peers)
    // even at 80 × 24 with many direct addresses, keeps pre-cutover configured
    // hostnames out of the live offered-ways picker so nothing is silently
    // dropped, and replaces per-IP selection with automatic direct-way omission.
    let ApplicationTransition::BeginServing { request, .. } =
        press(&mut application, KeyCode::Char('i'))
    else {
        panic!("i begins invite creation");
    };
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![
                Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443))),
                Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 9), 7443))),
                Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 24), 7443))),
                Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 25), 7443))),
            ],
            addresses_unavailable: None,
        })
        .expect("prepare serving candidates");
    let picker_80x24 = rendered_application_rows_at(&application, 80, 24)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        picker_80x24.contains("every enrolled peer, including paused and relay-only peers"),
        "all-peer disclosure must remain visible at 80×24 with many addresses: {picker_80x24}"
    );
    assert!(
        picker_80x24.contains("Automatic direct ways (4 addresses, 1 configured hostname)"),
        "live Phase 1 picker shows configured hostnames alongside automatic addresses: {picker_80x24}"
    );
    assert!(
        picker_80x24.contains("workstation.home.arpa"),
        "live Phase 1 picker shows configured hostnames: {picker_80x24}"
    );

    // Live Phase 1 `/serve` enables configured hostnames, invite-only
    // hostnames, and manual IP endpoints through `StagedInviteDraft` -> `StagedOffer::build`.
    application
        .add_staged_serve_hostname("edge.home.arpa:8443")
        .expect("add invite-only hostname");
    application
        .add_staged_serve_manual_ip("198.51.100.10:8443")
        .expect("add manual IP endpoint");
    let staged_picker = rendered_application_rows_at(&application, 120, 26)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        staged_picker.contains("Automatic direct ways (4 addresses, 1 configured hostname)"),
        "{staged_picker}"
    );
    assert!(
        staged_picker.contains("edge.home.arpa:8443"),
        "{staged_picker}"
    );
    assert!(
        staged_picker.contains("198.51.100.10:8443"),
        "{staged_picker}"
    );
    let staged_ways = application
        .staged_serve_draft()
        .expect("staged draft available while choosing")
        .materialize_ways()
        .expect("valid staged offer");
    assert!(
        staged_ways
            .iter()
            .any(|w| w.address == "workstation.home.arpa:7443")
    );
    assert!(
        staged_ways
            .iter()
            .any(|w| w.address == "edge.home.arpa:8443")
    );
    assert!(
        staged_ways
            .iter()
            .any(|w| w.address == "198.51.100.10:8443")
    );
    // Disable staged extras on this picker instance to exercise the
    // automatic-direct-only omission path below.
    application.set_staged_serve_direct_ways(false);

    // Omitting automatic direct ways with no relay/WSL leaves no usable ways.
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    let omitted = rendered_application_rows_at(&application, 100, 26).join("\n");
    assert!(omitted.contains("omitted from this invite"), "{omitted}");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "cannot issue an invite with zero usable ways"
    );

    // Re-enabling automatic direct ways and receiving a live address push while
    // the picker is open updates the picker's offered addresses before Enter.
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    let updated_picker_addrs = vec![
        SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443)),
        SocketAddr::from((Ipv4Addr::new(192, 168, 1, 24), 7443)),
    ];
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Managed(
                ManagedEvent::ServingDirectAddresses(shaman::protocol::InviteSources {
                    addresses: updated_picker_addrs.clone(),
                    ..Default::default()
                }),
            ))
            .expect("update open picker addresses"),
        ApplicationTransition::Continue
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let changed = rendered_application_rows_at(&application, 120, 32).join(" ");
    assert!(changed.contains("selected ways changed"), "{changed}");
    let ApplicationTransition::IssueInvite { request, issuance } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues invite");
    };
    assert_eq!(
        issuance.ways,
        vec![
            Way::Direct(updated_picker_addrs[0]),
            Way::Direct(updated_picker_addrs[1]),
        ],
        "picker must issue the updated live addresses pushed while it was open"
    );
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: SYNTHETIC_V2_LAN_RELAY.to_owned().into(),
                serial: 1,
                ways: issuance.ways,
            },
        })
        .expect("receive fixed invite");
    let fresh_view = rendered_application_rows_at(&application, 120, 26)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !fresh_view.contains("Some ways changed"),
        "invite matching live addresses must start fresh: {fresh_view}"
    );

    // Read-only live address updates pushed from `DirectAddressMonitor` via
    // `ManagedEvent::ServingDirectAddresses` mark the issued invite stale even
    // without any listener bind/rebind and with zero side-effecting requests.
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Managed(
                ManagedEvent::ServingDirectAddresses(shaman::protocol::InviteSources {
                    addresses: vec![SocketAddr::from((Ipv4Addr::new(10, 0, 0, 99), 7443,))],
                    ..Default::default()
                }),
            ))
            .expect("apply read-only direct address push"),
        ApplicationTransition::Continue,
        "direct-address push must be strictly read-only with no prepare_serving request"
    );
    let stale_view = rendered_application_rows_at(&application, 120, 26)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(stale_view.contains("All offered ways"), "{stale_view}");
    assert!(stale_view.contains("r regenerate invite"), "{stale_view}");
    assert_eq!(
        press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(SYNTHETIC_V2_LAN_RELAY.into()),
        "stale invite remains fixed across copy until regenerated"
    );
    assert!(matches!(
        press(&mut application, KeyCode::Char('r')),
        ApplicationTransition::BeginServing { .. }
    ));
}

#[test]
fn serve_invite_with_older_ways_than_live_addresses_immediately_shows_stale() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7443;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7443));

    type_terminal_text(&mut application, "/serve");
    press(&mut application, KeyCode::Enter);
    let ApplicationTransition::BeginServing { request, .. } =
        press(&mut application, KeyCode::Char('i'))
    else {
        panic!("i begins invite creation");
    };
    let old_addr = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443));
    let new_addr = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 99), 7443));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct(old_addr)],
            addresses_unavailable: None,
        })
        .expect("prepare serving candidates");

    let ApplicationTransition::IssueInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues invite");
    };
    // Live addresses move while issuance is in flight.
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Managed(
                ManagedEvent::ServingDirectAddresses(shaman::protocol::InviteSources {
                    addresses: vec![new_addr],
                    ..Default::default()
                }),
            ))
            .expect("push newer live direct addresses"),
        ApplicationTransition::Continue
    );
    // The server returns an invite whose encoded `ways` still hold `old_addr`.
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: SYNTHETIC_V2_LAN_RELAY.to_owned().into(),
                serial: 1,
                ways: vec![Way::Direct(old_addr)],
            },
        })
        .expect("receive invite with older ways");

    let stale_view = rendered_application_rows_at(&application, 120, 26)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        stale_view.contains("All offered ways"),
        "invite encoding older ways than live addresses must immediately show stale: {stale_view}"
    );
    assert!(stale_view.contains("r regenerate invite"), "{stale_view}");

    // The local identity may have gone away while the invite was displayed.
    let mut absent = super::identity::standing(shaman::protocol::IdentityBacking::None);
    absent.record = Some(shaman::protocol::LocalIdentityRecordState::Absent);
    super::identity::hear(&mut application, absent);
    assert!(matches!(
        press(&mut application, KeyCode::Char('r')),
        ApplicationTransition::Continue
    ));
    assert!(
        rendered_application_rows_at(&application, 120, 26)
            .join(" ")
            .contains("Serving is enabled")
    );
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::RetryFirstUseIdentityProbe
    ));
}

#[test]
fn turn_off_first_requires_confirmation_from_the_server_before_probing() {
    use shaman_client_model::identity_step::{IdentityAnswer, IdentityResult};
    let mut app = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    deliver_settings(&mut app, settings);
    let mut absent = super::identity::standing(shaman::protocol::IdentityBacking::None);
    absent.record = Some(shaman::protocol::LocalIdentityRecordState::Absent);
    absent.blast_radius = Default::default();
    super::identity::hear(&mut app, absent);
    type_terminal_text(&mut app, "/serve");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        press(&mut app, KeyCode::Char('i')),
        ApplicationTransition::Continue
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('o')),
        ApplicationTransition::TurnOffServingForIdentity
    );
    let id = app.identity_attempt().unwrap();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert_eq!(
        app.handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id,
            result: IdentityResult::ServingOff
        }))
        .unwrap(),
        ApplicationTransition::RetryFirstUseIdentityProbe
    );
    let id = app.identity_attempt().unwrap();
    assert_eq!(
        app.handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id,
            result: IdentityResult::Ready("In hardware".into())
        }))
        .unwrap(),
        ApplicationTransition::Continue
    );
}

#[test]
fn serve_picker_interactively_adds_and_removes_invite_only_hostname_and_manual_ip() {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.port = 7443;
    settings.serving.hostnames = vec!["workstation.home.arpa".to_owned()];
    settings.serving.discovery = true;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7443));
    deliver_peers(&mut application, vec![peer("laptop")]);

    type_terminal_text(&mut application, "/serve");
    press(&mut application, KeyCode::Enter);
    let summary = rendered_application_rows_at(&application, 100, 26)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        summary.contains("LAN discovery: advertising for paired peers on the local network"),
        "live serving summary must show advertising state: {summary}"
    );

    let ApplicationTransition::BeginServing { request, .. } =
        press(&mut application, KeyCode::Char('i'))
    else {
        panic!("i begins invite creation");
    };
    let addr = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7443));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct(addr)],
            addresses_unavailable: None,
        })
        .expect("prepare serving candidates");

    let initial = rendered_application_rows_at(&application, 120, 26).join("\n");
    assert!(initial.contains("n hostname"), "{initial}");
    assert!(initial.contains("m manual IP"), "{initial}");

    press(&mut application, KeyCode::Char('d'));
    let expanded = rendered_application_rows_at(&application, 160, 44).join("\n");
    assert!(
        expanded.contains("workstation.home.arpa · TCP 7443 only")
            && expanded.contains("Local TCP"),
        "{expanded}"
    );
    press(&mut application, KeyCode::Char('d'));
    // Press `n`, enter an invite-only hostname, confirm with Enter.
    assert_eq!(
        press(&mut application, KeyCode::Char('n')),
        ApplicationTransition::Continue
    );
    let prompt = rendered_application_rows_at(&application, 120, 26).join("\n");
    assert!(
        prompt.contains("Add invite-only hostname"),
        "n opens inline hostname prompt: {prompt}"
    );
    type_terminal_text(&mut application, "edge.example:8443");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );

    press(&mut application, KeyCode::Down);
    let review = rendered_application_rows_at(&application, 160, 44).join("\n");
    assert!(
        review.contains("p share hostname") && review.contains("Local TCP"),
        "{review}"
    );
    press(&mut application, KeyCode::Char('e'));
    let edit = rendered_application_rows_at(&application, 160, 44).join("\n");
    assert!(
        edit.contains("Edit invite-only hostname") && edit.contains("Enter save"),
        "{edit}"
    );
    type_terminal_text(&mut application, " (udp 8444)");
    press(&mut application, KeyCode::Enter);
    press(&mut application, KeyCode::Char('p'));
    let sharing = rendered_application_rows_at(&application, 160, 44).join("\n");
    assert!(
        sharing.contains("Share with all paired devices?") && sharing.contains("Enter share"),
        "{sharing}"
    );
    assert!(
        matches!(press(&mut application,KeyCode::Enter),ApplicationTransition::MutateSetting{mutation:shaman::protocol::SettingMutation::ServingHostnames{value:Some(names)},..} if names.last().unwrap()=="edge.example:8443 (udp 8444)")
    );
    deliver_listener(&mut application, open_at(8443));
    let rebound = rendered_application_rows_at(&application, 160, 44).join("\n");
    assert!(
        rebound.contains("Local listener ports changed"),
        "{rebound}"
    );
    deliver_listener(&mut application, open_at(7443));
    press(&mut application, KeyCode::Up);

    // Press `m`, try an invalid manual IP -> stays in prompt with error, then
    // replace with a valid IP:PORT and confirm.
    assert_eq!(
        press(&mut application, KeyCode::Char('m')),
        ApplicationTransition::Continue
    );
    type_terminal_text(&mut application, "bad");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let invalid = rendered_application_rows_at(&application, 120, 26).join("\n");
    assert!(
        invalid.contains("Add manual IP endpoint"),
        "invalid entry keeps prompt open: {invalid}"
    );
    for _ in 0..3 {
        press(&mut application, KeyCode::Backspace);
    }
    type_terminal_text(&mut application, "198.51.100.10:8443");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );

    // Add a second hostname and remove it with `x` after moving focus to it.
    press(&mut application, KeyCode::Char('n'));
    type_terminal_text(&mut application, "temp.example");
    press(&mut application, KeyCode::Enter);
    // Candidates order: [AutomaticDirect, manual 198.51.100.10:8443, edge.example:8443, temp.example]
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );

    // Press Enter to issue the invite and verify all live direct extras are sent.
    let ApplicationTransition::IssueInvite { issuance, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues invite");
    };
    assert_eq!(issuance.ways, vec![Way::Direct(addr)]);
    assert_eq!(
        issuance.configured_hostnames,
        vec!["workstation.home.arpa".to_owned()]
    );
    assert_eq!(
        issuance.invite_only_hostnames,
        vec!["edge.example:8443 (udp 8444)".to_owned()]
    );
    assert_eq!(
        issuance.manual_addresses,
        vec!["198.51.100.10:8443".to_owned()]
    );
}

#[test]
fn disconnect_hides_an_invite_even_if_the_next_server_reuses_its_serial() {
    let mut application = showing_a_direct_invite(7);
    press(&mut application, KeyCode::Char('t'));
    assert!(
        rendered_application_rows(&application)
            .join(" ")
            .contains("shaman-v2-direct-string")
    );
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(5),
                unreachable: None,
            },
        )))
        .unwrap();
    told_invite(&mut application, 7, InviteState::Standing);
    let shown = rendered_application_rows(&application).join(" ");
    assert!(!shown.contains("shaman-v2-direct-string"));
    assert!(!matches!(
        press_with(&mut application, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(_)
    ));
}

#[test]
fn bulk_removal_elsewhere_after_replacement_keeps_the_qr_and_copy_controls_down() {
    let mut app = showing_a_long_invite(None);
    press(&mut app, KeyCode::Char('q'));
    assert!(!drawn_code(&rendered_application_buffer(&app, 120, 60)).is_empty());
    told_invite(&mut app, 8, InviteState::Standing);
    told_invite(&mut app, 8, InviteState::Discarded);
    assert!(drawn_code(&rendered_application_buffer(&app, 120, 60)).is_empty());
    press(&mut app, KeyCode::Esc);
    let screen = buffer_rows(&rendered_application_buffer(&app, 120, 60)).join(" ");
    assert!(!screen.contains("Ctrl+C copy invite"));
    assert!(!screen.contains("q QR code"));
    assert_eq!(
        press_with(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::Continue
    );
}

#[test]
fn serving_dismissed_after_acceptance_stays_on_until_a_separate_stop() {
    let mut application = super::support::access_application();
    let request = begin_invite(&mut application);
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7443));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![],
            addresses_unavailable: None,
        })
        .unwrap();
    let view = rendered_application_rows_at(&application, 120, 40).join(" ");
    assert!(!view.contains("Choose invite addresses"), "{view}");
    assert!(view.contains("o turn off serving"), "{view}");
    assert!(matches!(
        press(&mut application, KeyCode::Char('o')),
        ApplicationTransition::MutateSetting {
            mutation: shaman::protocol::SettingMutation::ServingEnabled { value: Some(false) },
            ..
        }
    ));
}

#[test]
fn invite_copy_feedback_and_expiry_follow_the_session_clock() {
    let mut app = showing_a_direct_invite(7);
    let expiry = app
        .client_model()
        .private_invite(std::time::UNIX_EPOCH)
        .unwrap()
        .expires_at;
    let millis = expiry
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    app = app.with_session_clock(move || shaman::protocol::SessionTimestamp(millis - 60000));
    assert!(matches!(
        press_with(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(_)
    ));
    app.invite_copied(7, true);
    assert!(
        rendered_application_rows(&app)
            .join(" ")
            .contains("Invite copied")
    );
    app.invite_copied(7, false);
    let shown = rendered_application_rows(&app).join(" ");
    assert!(shown.contains("Copy failed") && !shown.contains("shaman-v2-direct-string"));
    press(&mut app, KeyCode::Char('t'));
    assert!(
        rendered_application_rows(&app)
            .join(" ")
            .contains("shaman-v2-direct-string")
    );
    app = app.with_session_clock(move || shaman::protocol::SessionTimestamp(millis + 1));
    let shown = rendered_application_rows(&app).join(" ");
    assert!(shown.contains("no longer works") && !shown.contains("shaman-v2-direct-string"));
    assert!(!shown.contains("review replacement") && !shown.contains("d end invite"));
    for key in ['d', 'd', 'r'] {
        assert_eq!(
            press(&mut app, KeyCode::Char(key)),
            ApplicationTransition::Continue
        );
    }
    assert!(!matches!(
        press_with(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ApplicationTransition::CopyToClipboard(_)
    ));
    press(&mut app, KeyCode::Char('q'));
    assert!(drawn_code(&rendered_application_buffer(&app, 120, 60)).is_empty());
}

#[test]
fn revealing_a_short_invite_keeps_the_arrows_on_visible_peers() {
    let mut app = showing_an_invite_beside("visible-invite", vec![peer("alpha"), peer("beta")]);
    press(&mut app, KeyCode::Char('t'));
    let shown = rendered_application_rows_at(&app, 120, 40).join(" ");
    assert!(
        shown.contains("visible-invite") && shown.contains("› alpha"),
        "{shown}"
    );
    press(&mut app, KeyCode::Down);
    let shown = rendered_application_rows_at(&app, 120, 40).join(" ");
    assert!(shown.contains("› beta"), "{shown}");
}

#[test]
fn restarting_with_the_same_invite_serial_shows_only_the_new_public_standing() {
    let mut app = showing_a_direct_invite(7);
    super::support::own_server_replaced(&mut app);
    crate::support::drawn::access_snapshot(&mut app);
    told_invite(&mut app, 7, InviteState::Standing);
    app.handle_event(ApplicationEvent::Command(
        shaman::tui::CommandId::InvokeSemantic(SemanticCommandId::ServeOpen),
    ))
    .unwrap();
    let screen = rendered_application_rows_at(&app, 120, 40).join(" ");
    assert!(
        screen.contains("An invite not shown here still stands"),
        "{screen}"
    );
    assert!(!screen.contains("Ctrl+C copy invite") && !screen.contains("p interactive pairing"));
}
