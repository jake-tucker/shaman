//! What the TUI shows of this machine's own Server's identity key (ADR-0096):
//! the identity Notices, each pointing at `/serve`; the one guarded modal an
//! identity problem opens wherever a use of the key — `/serve`, `/pair`,
//! `/connect` redeeming, `/relay` logging in — is refused for it; and, in
//! `/serve`, the line saying a key is software-backed and the guarded move
//! to hardware.

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        IdentityBacking, IdentityBlastRadius, IdentityKeyProblem, IdentityProblemDisposition,
        IdentityStanding, InvitePreview, Relay, RelayListing, RelayState, SoftwareFallbackTier,
        Way,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, IdentityAct, IdentityRequest},
};

use crate::tui_rendering::support::{
    deliver_listener, open_at, rendered_application_rows_at, type_terminal_text,
};

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("take a key")
}

/// What a wide frame shows, joined.
fn shown(application: &Application) -> String {
    rendered_application_rows_at(application, 160, 30).join("\n")
}

/// What the identity modal says, read inside its box alone with its wrapped
/// Rows joined, or nothing where it is not drawn.
fn modal_prose(application: &Application) -> String {
    let rows = rendered_application_rows_at(application, 160, 30)
        .into_iter()
        .map(|row| row.chars().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let title = "Server identity".chars().collect::<Vec<_>>();
    let Some((top, at)) = rows.iter().enumerate().find_map(|(index, row)| {
        row.windows(title.len())
            .position(|window| window == title.as_slice())
            .map(|at| (index, at))
    }) else {
        return String::new();
    };
    let corner = |c: &char| "┌╭┐╮".contains(*c);
    let left = rows[top][..at]
        .iter()
        .rposition(corner)
        .expect("the modal's box has a left corner");
    let right = at
        + rows[top][at..]
            .iter()
            .position(corner)
            .expect("the modal's box has a right corner");
    rows[top + 1..]
        .iter()
        .take_while(|row| !"└╰".contains(row[left]))
        .map(|row| row[left + 1..right].iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn software(tier: SoftwareFallbackTier, hardware_available: bool) -> IdentityBacking {
    IdentityBacking::Software {
        tier,
        fingerprint: "sha256:soft".to_owned(),
        hardware_available,
        notice_dismissed: false,
    }
}

fn standing(backing: IdentityBacking) -> IdentityStanding {
    IdentityStanding {
        backing,
        allow_software: None,
        release_build: true,
        blast_radius: IdentityBlastRadius {
            peers: 2,
            remotes: 1,
            relay_logins: 3,
        },
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
    }
}

fn problem(disposition: IdentityProblemDisposition) -> IdentityKeyProblem {
    IdentityKeyProblem {
        disposition,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: "this account cannot open /dev/tpmrm0".to_owned(),
        remediation: "Run sudo usermod -aG tss \"$USER\", then log in again.".to_owned(),
        blast_radius: None,
    }
}

fn hear(application: &mut Application, standing: IdentityStanding) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::IdentityStanding(
            standing,
        )))
        .expect("hear how the identity key stands");
}

#[test]
fn a_software_key_hardware_could_keep_is_a_notice_pointing_at_serve_and_its_dismissal_is_kept() {
    let mut application = Application::default();
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    let frame = shown(&application);
    assert!(
        frame.contains(
            "! This server's identity key is software-backed, and hardware security is \
             available · open /serve to move to hardware"
        ),
        "{frame}"
    );
    assert!(
        !frame.contains("see the log"),
        "nothing of it is in the log"
    );
    assert!(application.take_identity_notice_dismissals().is_empty());

    // The reader's next interaction dismisses it, and the Server is asked to
    // keep it dismissed for that key.
    press(&mut application, KeyCode::Char('a'));
    assert!(!shown(&application).contains("software-backed"));
    assert_eq!(
        application.take_identity_notice_dismissals(),
        vec![ApplicationTransition::DismissIdentitySoftwareNotice {
            fingerprint: "sha256:soft".to_owned()
        }]
    );
    assert!(application.take_identity_notice_dismissals().is_empty());
}

#[test]
fn serving_blocked_at_startup_and_a_key_refused_while_running_point_at_serve() {
    let mut application = Application::default();
    let mut blocked = standing(IdentityBacking::None);
    blocked.startup_serving_blocked = Some(problem(IdentityProblemDisposition::RemediationOnly));
    hear(&mut application, blocked);
    let frame = shown(&application);
    assert!(
        frame.contains(
            "! Serving could not start because hardware identity is unavailable · open /serve \
             to resolve"
        ),
        "{frame}"
    );

    // Its condition gone, it goes too.
    hear(&mut application, standing(IdentityBacking::None));
    assert!(!shown(&application).contains("Serving could not start"));

    let mut refused = standing(IdentityBacking::Hardware {
        backend: "TPM 2.0".to_owned(),
        fingerprint: "sha256:hard".to_owned(),
    });
    refused.runtime_permanent_failure =
        Some(problem(IdentityProblemDisposition::ConfirmedPermanentLoss));
    hear(&mut application, refused);
    let frame = shown(&application);
    assert!(
        frame.contains(
            "× This server's hardware identity key can no longer sign · open /serve to recover"
        ),
        "{frame}"
    );
    press(&mut application, KeyCode::Char('a'));
    assert!(
        application.take_identity_notice_dismissals().is_empty(),
        "only the software key's dismissal is kept by the server"
    );
}

#[test]
fn a_debug_server_raises_no_identity_notice() {
    let mut application = Application::default();
    let mut quiet = standing(software(SoftwareFallbackTier::File, true));
    quiet.release_build = false;
    hear(&mut application, quiet);
    assert!(!shown(&application).contains("software-backed"));
}

/// `/serve` opened, its preparation of Serving refused for want of the key as
/// `problem` says: answers the Application and how a frame shows it.
fn serve_refused(problem: IdentityKeyProblem) -> Application {
    let mut application = Application::default();
    type_terminal_text(&mut application, "/serve");
    let ApplicationTransition::BeginServing { request } = press(&mut application, KeyCode::Enter)
    else {
        panic!("/serve prepares serving");
    };
    application
        .handle_event(ApplicationEvent::ServingPreparationFailed {
            request,
            error: "serving could not start".to_owned(),
            identity_problem: Some(Box::new(problem)),
        })
        .expect("take the refusal");
    application
}

fn fallback(tier: SoftwareFallbackTier) -> IdentityKeyProblem {
    problem(IdentityProblemDisposition::FallbackEligible {
        strongest_software_tier: tier,
    })
}

/// The act `transition` asks of the Server, and the request it is asked under.
fn acting(transition: ApplicationTransition) -> (IdentityRequest, IdentityAct) {
    match transition {
        ApplicationTransition::ActOnIdentity { request, act } => (request, act),
        other => panic!("expected an act on the identity, got {other:?}"),
    }
}

fn acted(
    application: &mut Application,
    request: IdentityRequest,
    result: Result<(), String>,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::IdentityActed { request, result })
        .expect("take what the server answered")
}

#[test]
fn no_hardware_offers_the_platform_credential_store_with_its_risk_guarded_and_serves_once_allowed()
{
    let mut application = serve_refused(fallback(SoftwareFallbackTier::System));
    let modal = modal_prose(&application);
    for said in [
        "Hardware identity is unavailable",
        "This account cannot open /dev/tpmrm0.",
        "Run sudo usermod -aG tss \"$USER\", then log in again.",
        "Using the platform credential store keeps the key out of backups, but it is loaded into \
         memory and can be read by same-user processes.",
        "Use platform credential store",
        "Cancel",
    ] {
        assert!(modal.contains(said), "{said:?} in {modal}");
    }
    assert!(!modal.contains("Use owner-only file"), "{modal}");

    // The keys open on Cancel: Enter there changes nothing.
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(!shown(&application).contains("Use platform credential store"));

    // Moved onto the act, Enter allows it, and once the Server has, `/serve`
    // prepares Serving again at once.
    let mut application = serve_refused(fallback(SoftwareFallbackTier::System));
    press(&mut application, KeyCode::Right);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(
        act,
        IdentityAct::AllowSoftware(SoftwareFallbackTier::System)
    );
    assert!(matches!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::BeginServing { .. }
    ));
    assert!(!shown(&application).contains("Use platform credential store"));
}

#[test]
fn where_only_a_file_would_keep_it_the_file_and_its_risk_are_offered_and_esc_changes_nothing() {
    let mut application = serve_refused(fallback(SoftwareFallbackTier::File));
    let modal = modal_prose(&application);
    assert!(modal.contains("Use owner-only file"), "{modal}");
    assert!(
        modal.contains(
            "Using an owner-only file stores the plaintext private key on disk in the data \
             directory; it can travel with backups, synced directories, and copies."
        ),
        "{modal}"
    );
    press(&mut application, KeyCode::Right);
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let after = shown(&application);
    assert!(!after.contains("Use owner-only file"), "{after}");
    assert!(
        after.contains("serving could not start"),
        "/serve still says why: {after}"
    );
}

#[test]
fn a_locked_keychain_or_anything_else_put_right_offers_retry_alone() {
    for disposition in [
        IdentityProblemDisposition::FixableUnlock,
        IdentityProblemDisposition::RemediationOnly,
    ] {
        let mut application = serve_refused(problem(disposition));
        let modal = modal_prose(&application);
        assert!(modal.contains("Retry"), "{modal}");
        assert!(modal.contains("Cancel"), "{modal}");
        for withheld in [
            "Use owner-only file",
            "Use platform credential store",
            "Start again with a new identity",
        ] {
            assert!(!modal.contains(withheld), "{withheld:?} in {modal}");
        }
        // Retry is no change to the identity, so the keys open on it.
        assert!(matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::BeginServing { .. }
        ));
    }
}

#[test]
fn a_key_lost_for_good_says_what_a_new_identity_ends_and_starts_again_guarded() {
    let mut lost = problem(IdentityProblemDisposition::ConfirmedPermanentLoss);
    lost.blast_radius = Some(IdentityBlastRadius {
        peers: 2,
        remotes: 1,
        relay_logins: 3,
    });
    let mut application = serve_refused(lost);
    let modal = modal_prose(&application);
    assert!(
        modal.contains(
            "2 peers, 1 remote and 3 relay logins will end; relay addresses and serve-through \
             settings are kept."
        ),
        "{modal}"
    );
    assert!(modal.contains("Start again with a new identity"), "{modal}");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "the keys open on Cancel"
    );

    let mut lost = problem(IdentityProblemDisposition::ConfirmedPermanentLoss);
    lost.blast_radius = None;
    let mut application = serve_refused(lost);
    press(&mut application, KeyCode::Tab);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::Reset);
    // A refusal says why and leaves the modal standing.
    assert_eq!(
        acted(
            &mut application,
            request,
            Err("the server is stopping".to_owned())
        ),
        ApplicationTransition::Continue
    );
    assert!(
        shown(&application).contains("the server is stopping"),
        "{}",
        shown(&application)
    );
    let (request, _) = acting(press(&mut application, KeyCode::Enter));
    assert!(matches!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::BeginServing { .. }
    ));
}

#[test]
fn a_redemption_refused_for_want_of_the_key_is_redeemed_again_once_put_right() {
    let mut application = Application::default();
    type_terminal_text(&mut application, "/pair");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .unwrap();
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-example".to_owned()))
        .unwrap();
    let ApplicationTransition::PreviewInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter inspects the invite");
    };
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-example".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .unwrap();
    press(&mut application, KeyCode::Enter);
    let ApplicationTransition::RedeemInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter pairs");
    };
    application
        .handle_event(ApplicationEvent::InviteRedemptionFailed {
            request,
            error: "this server's identity key could not be got".to_owned(),
            login_needed_at: None,
            identity_problem: Some(Box::new(fallback(SoftwareFallbackTier::File))),
        })
        .unwrap();
    assert!(shown(&application).contains("Use owner-only file"));
    press(&mut application, KeyCode::Right);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::AllowSoftware(SoftwareFallbackTier::File));
    assert!(matches!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::RedeemInvite { .. }
    ));
}

#[test]
fn a_relay_login_refused_for_want_of_the_key_logs_in_again_on_retry() {
    let mut application = Application::default();
    type_terminal_text(&mut application, "/relay");
    let ApplicationTransition::ListRelays(request) = press(&mut application, KeyCode::Enter) else {
        panic!("/relay lists the relays");
    };
    application
        .handle_event(ApplicationEvent::RelaysListed {
            request,
            listing: RelayListing {
                instance: uuid::Uuid::from_u128(1),
                revision: 1,
                relays: vec![Relay {
                    address: RELAY.to_owned(),
                    state: RelayState::LoginNeeded,
                    unreachable: None,
                    account: None,
                    login: None,
                    serve_through: false,
                    login_needed_notice: None,
                    pinned_in: None,
                }],
            },
        })
        .unwrap();
    let ApplicationTransition::BeginRelayLogin { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter logs in at the relay");
    };
    application
        .handle_event(ApplicationEvent::RelayLoginNotBegun {
            request,
            address: RELAY.to_owned(),
            error: "this server's identity key could not be got".to_owned(),
            identity_problem: Some(Box::new(problem(IdentityProblemDisposition::FixableUnlock))),
        })
        .unwrap();
    assert!(shown(&application).contains("Retry"));
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginRelayLogin { address, .. } if address == RELAY
    ));
}

const RELAY: &str = "https://relay.company.example";

/// `/serve` open on its picker, the Server having heard `standing`.
fn serving_with(standing: IdentityStanding) -> Application {
    let mut application = Application::default();
    hear(&mut application, standing);
    // The Notice the standing raised is put down by the first key.
    type_terminal_text(&mut application, "/serve");
    let ApplicationTransition::BeginServing { request } = press(&mut application, KeyCode::Enter)
    else {
        panic!("/serve prepares serving");
    };
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            settings: None,
            candidates: Vec::new(),
        })
        .expect("prepare serving");
    application
}

#[test]
fn serve_says_a_key_is_software_backed_and_moves_it_to_hardware_guarded() {
    let mut application = serving_with(standing(software(SoftwareFallbackTier::System, true)));
    let picker = shown(&application);
    assert!(
        picker.contains("Identity key is software-backed (platform credential store)"),
        "{picker}"
    );
    assert!(picker.contains("h move to hardware"), "{picker}");

    assert_eq!(
        press(&mut application, KeyCode::Char('h')),
        ApplicationTransition::Continue
    );
    let modal = modal_prose(&application);
    for said in [
        "Move to hardware",
        "2 peers, 1 remote and 3 relay logins will end; relay addresses and serve-through \
         settings are kept.",
        "Sessions and turns running on this machine carry on.",
        "Cancel",
    ] {
        assert!(modal.contains(said), "{said:?} in {modal}");
    }
    press(&mut application, KeyCode::Left);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::MoveToHardware);
    // Hardware that cannot make the key changes nothing, and says why.
    acted(
        &mut application,
        request,
        Err("no new identity key could be made in the TPM 2.0".to_owned()),
    );
    assert!(shown(&application).contains("no new identity key could be made in the TPM 2.0"));
    let (request, _) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::Continue
    );
    // The Server says the key is in hardware now, and `/serve` goes quiet.
    hear(
        &mut application,
        standing(IdentityBacking::Hardware {
            backend: "TPM 2.0".to_owned(),
            fingerprint: "sha256:hard".to_owned(),
        }),
    );
    let picker = shown(&application);
    assert!(!picker.contains("software-backed"), "{picker}");
    assert!(!picker.contains("move to hardware"), "{picker}");
    assert!(picker.contains("Choose invite addresses"), "{picker}");
}

#[test]
fn serve_offers_no_move_where_no_hardware_could_keep_the_key_nor_says_anything_of_a_debug_build() {
    let mut application = serving_with(standing(software(SoftwareFallbackTier::File, false)));
    let picker = shown(&application);
    assert!(
        picker.contains("Identity key is software-backed (owner-only file)"),
        "{picker}"
    );
    assert!(!picker.contains("move to hardware"), "{picker}");
    press(&mut application, KeyCode::Char('h'));
    assert!(!shown(&application).contains("relay logins will end"));

    let mut quiet = standing(software(SoftwareFallbackTier::File, true));
    quiet.release_build = false;
    let application = serving_with(quiet);
    let picker = shown(&application);
    assert!(!picker.contains("software-backed"), "{picker}");
}

#[test]
fn serve_opens_on_recovery_where_the_hardware_refused_the_key_while_running() {
    let mut application = Application::default();
    let mut refused = standing(IdentityBacking::Hardware {
        backend: "TPM 2.0".to_owned(),
        fingerprint: "sha256:hard".to_owned(),
    });
    refused.runtime_permanent_failure =
        Some(problem(IdentityProblemDisposition::ConfirmedPermanentLoss));
    hear(&mut application, refused);
    type_terminal_text(&mut application, "/serve");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginServing { .. }
    ));
    let modal = modal_prose(&application);
    assert!(
        modal.contains("This server's identity key is lost for good"),
        "{modal}"
    );
    assert!(
        modal.contains("2 peers, 1 remote and 3 relay logins will end"),
        "what a new identity ends is the standing's count: {modal}"
    );
    press(&mut application, KeyCode::Right);
    let (_, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::Reset);
}

#[test]
fn an_invite_refused_for_want_of_the_key_is_issued_again_once_put_right() {
    let mut application = Application::default();
    deliver_listener(&mut application, open_at(7777));
    type_terminal_text(&mut application, "/serve");
    let ApplicationTransition::BeginServing { request } = press(&mut application, KeyCode::Enter)
    else {
        panic!("/serve prepares serving");
    };
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            settings: None,
            candidates: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        })
        .expect("prepare serving");
    let ApplicationTransition::IssueInvite { request, issuance } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues an invite");
    };
    application
        .handle_event(ApplicationEvent::InviteIssuanceFailed {
            request,
            error: "this server's identity key could not be got".to_owned(),
            identity_problem: Some(Box::new(fallback(SoftwareFallbackTier::System))),
        })
        .expect("take the refusal");
    press(&mut application, KeyCode::Right);
    let (request, _) = acting(press(&mut application, KeyCode::Enter));
    let ApplicationTransition::IssueInvite {
        issuance: again, ..
    } = acted(&mut application, request, Ok(()))
    else {
        panic!("the invite is issued again once software is allowed");
    };
    assert_eq!(again, issuance, "of the very ways chosen before");
}
