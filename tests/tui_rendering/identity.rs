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
        IdentityAlgorithmTag, IdentityBacking, IdentityBlastRadius, IdentityKeyProblem,
        IdentityKindId, IdentityNoticeDismissal, IdentityProblemDisposition, IdentityStanding,
        IdentityStatus, IdentityStrategyTag, IdentityUpgradeOffer, InvitePreview, IssuedInvite,
        LocalIdentityRecordState, Peer, PeerGrantPreset, PqCapabilityProbeStatus, PreparedInvite,
        Relay, RelayListing, RelayState, Remote, RemoteStatus, SavedIdentityDetails,
        SoftwareFallbackTier, Way,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CANCELLED_IN_PLACE,
        FirstUseProbeResult, FirstUseTarget, HybridOption, IdentityAct, IdentityRequest,
        SOFTWARE_QUESTION, SoftwareOption, probe_result_from_status,
    },
};

use crate::tui_rendering::support::{
    begin_invite, deliver_listener, deliver_peers, left_click_at, open_at,
    rendered_application_buffer, rendered_application_rows_at, text_position, type_terminal_text,
};
use shaman_client_model::identity_step::{IdentityAnswer, IdentityResult};

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("take a key")
}

fn run_slash_command(application: &mut Application, command: &str) -> ApplicationTransition {
    type_terminal_text(application, command);
    press(application, KeyCode::Enter)
}

/// What a wide frame shows, joined.
fn shown(application: &Application) -> String {
    rendered_application_rows_at(application, 160, 30).join("\n")
}

/// What a frame says, its wrapped Rows and boxes' borders run together.
fn prose(application: &Application) -> String {
    shown(application)
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the identity modal says, read inside its box alone with its wrapped
/// Rows joined, or nothing where it is not drawn.
pub(super) fn modal_prose(application: &Application) -> String {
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

pub(super) fn standing(backing: IdentityBacking) -> IdentityStanding {
    IdentityStanding {
        review: Some([1; 32]),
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
        record: None,
        upgrade_offer: None,
        software_consent: None,
    }
}

pub(super) fn problem(disposition: IdentityProblemDisposition) -> IdentityKeyProblem {
    IdentityKeyProblem {
        disposition,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: "this account cannot open /dev/tpmrm0".to_owned(),
        remediation: "Run sudo usermod -aG tss \"$USER\", then log in again.".to_owned(),
        blast_radius: None,
    }
}

pub(super) fn hear(application: &mut Application, standing: IdentityStanding) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::IdentityStanding(
            standing,
        )))
        .expect("hear how the identity key stands");
}

#[test]
fn a_software_key_hardware_could_keep_is_a_notice_pointing_at_serve_put_away_for_the_run_alone() {
    let mut application = super::support::access_application();
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    let frame = shown(&application);
    assert!(
        frame.contains(
            "! This server's identity key is software-backed, and hardware security is \
             available — open /serve to move to hardware."
        ),
        "{frame}"
    );
    assert!(
        !frame.contains("see the log"),
        "nothing of it is in the log"
    );

    // The reader's next interaction puts it away, for this run alone: nothing
    // is asked of the Server, and hearing the key again raises nothing.
    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::Continue
    );
    assert!(!shown(&application).contains("software-backed"));
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    assert!(!shown(&application).contains("software-backed"));
}

#[test]
fn a_notice_too_long_for_the_terminal_keeps_where_to_act_on_it() {
    let mut application = super::support::access_application();
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    let first = rendered_application_rows_at(&application, 60, 10)[0]
        .trim()
        .to_owned();
    assert!(
        first.starts_with("! This server") && first.ends_with("— open /serve to move to hardware."),
        "{first:?}"
    );
}

#[test]
fn serving_blocked_at_startup_and_a_key_refused_while_running_point_at_serve() {
    let mut application = super::support::access_application();
    let mut blocked = standing(IdentityBacking::None);
    blocked.startup_serving_blocked = Some(problem(IdentityProblemDisposition::RemediationOnly));
    hear(&mut application, blocked);
    let frame = shown(&application);
    assert!(
        frame.contains(
            "! Serving could not start because hardware identity is unavailable — open /serve \
             to resolve."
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
            "× This server's hardware identity key can no longer sign — open /serve to recover."
        ),
        "{frame}"
    );
}

#[test]
fn serving_blocked_at_startup_by_a_software_key_lost_for_good_says_it_is_lost() {
    let mut application = super::support::access_application();
    let mut blocked = standing(IdentityBacking::None);
    let mut lost = problem(IdentityProblemDisposition::ConfirmedPermanentLoss);
    lost.hardware_backend = None;
    blocked.startup_serving_blocked = Some(lost);
    hear(&mut application, blocked);
    let frame = shown(&application);
    assert!(
        frame.contains(
            "! Serving could not start because this server's identity key is lost — open /serve \
             to resolve."
        ),
        "{frame}"
    );
    assert!(!frame.contains("hardware identity"), "{frame}");
}

/// A shipped Server whose `SHAMAN_IDENTITY_STORE` chooses software tells
/// its key as one hardware could not keep instead, whatever the hardware
/// says, since replacing it would keep another in software: nothing points
/// at `/serve` to move it, and `/serve` offers no move.
#[test]
fn a_software_store_shaman_identity_store_chooses_is_offered_no_move_to_hardware() {
    for tier in [SoftwareFallbackTier::System, SoftwareFallbackTier::File] {
        let told = standing(software(tier, false));
        let mut application = super::support::access_application();
        hear(&mut application, told.clone());
        let frame = shown(&application);
        assert!(!frame.contains("move to hardware"), "{frame}");
        assert!(!frame.contains("hardware security is available"), "{frame}");

        let mut application = serving_with(told);
        let picker = shown(&application);
        assert!(
            picker.contains("Identity key is software-backed"),
            "{picker}"
        );
        assert!(!picker.contains("move to hardware"), "{picker}");
        press(&mut application, KeyCode::Char('h'));
        assert!(!modal_prose(&application).contains("Move to hardware"));
    }
}

#[test]
fn a_debug_server_raises_no_identity_notice() {
    let mut application = super::support::access_application();
    let mut quiet = standing(software(SoftwareFallbackTier::File, true));
    quiet.release_build = false;
    hear(&mut application, quiet);
    assert!(!shown(&application).contains("software-backed"));
}

/// `/serve` opened, its preparation of Serving refused for want of the key as
/// `problem` says: answers the Application and how a frame shows it.
fn serve_refused(problem: IdentityKeyProblem) -> Application {
    let mut application = super::support::access_application();
    let request = begin_invite(&mut application);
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
        ApplicationTransition::ActOnIdentity { request, act, .. } => (request, act),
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
    // returns to review before preparing serving.
    let mut application = serve_refused(fallback(SoftwareFallbackTier::System));
    press(&mut application, KeyCode::Right);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(
        act,
        IdentityAct::AllowSoftware(SoftwareFallbackTier::System)
    );
    assert!(matches!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::Continue
    ));
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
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
            "Replace identity",
        ] {
            assert!(!modal.contains(withheld), "{withheld:?} in {modal}");
        }
        // Retry is no change to the identity, so the keys open on it.
        assert!(matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue
        ));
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
            "2 peers, 1 remote, 3 relay logins will end; relay addresses and serve-through \
             settings are kept"
        ),
        "{modal}"
    );
    assert!(modal.contains("Replace identity"), "{modal}");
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
    assert_eq!(act, IdentityAct::Replace);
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
        ApplicationTransition::Continue
    ));
}

#[test]
fn a_redemption_refused_for_want_of_the_key_is_redeemed_again_once_put_right() {
    let mut application = super::support::access_application();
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
    let ApplicationTransition::PrepareInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter prepares the invite");
    };
    application
        .handle_event(ApplicationEvent::InvitePrepared {
            request,
            prepared: PreparedInvite {
                hostname: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                grant: PeerGrantPreset::Operate.grant().into(),
                serving_share: Some(true),
                supports_network_sharing_review: true,
                retained_identity: false,
                existing_local_share: None,
                initial_local_share: true,
            },
        })
        .unwrap();
    let ApplicationTransition::RedeemInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter pairs");
    };
    application
        .handle_event(ApplicationEvent::InviteRedemptionFailed {
            request,
            error: "this server's identity key could not be got".to_owned(),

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
    let mut application = super::support::access_application();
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
    let mut application = super::support::access_application();
    hear(&mut application, standing);
    // The Notice the standing raised is put down by the first key.
    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: Vec::new(),
            addresses_unavailable: None,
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
        "2 peers, 1 remote, 3 relay logins will end; relay addresses and serve-through \
         settings are kept",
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
fn serve_offers_recovery_only_when_inviting_after_a_permanent_failure() {
    let mut application = super::support::access_application();
    let mut refused = standing(IdentityBacking::Hardware {
        backend: "TPM 2.0".to_owned(),
        fingerprint: "sha256:hard".to_owned(),
    });
    refused.runtime_permanent_failure =
        Some(problem(IdentityProblemDisposition::ConfirmedPermanentLoss));
    hear(&mut application, refused);
    type_terminal_text(&mut application, "/serve");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "opening the view reads saved state only"
    );
    assert!(modal_prose(&application).is_empty());
    assert_eq!(
        press(&mut application, KeyCode::Char('i')),
        ApplicationTransition::Continue
    );
    let modal = modal_prose(&application);
    assert!(
        modal.contains("This server's identity key is lost for good"),
        "{modal}"
    );
    assert!(
        modal.contains("2 peers, 1 remote, 3 relay logins will end"),
        "what a new identity ends is the standing's count: {modal}"
    );
    press(&mut application, KeyCode::Esc);
    assert!(
        shown(&application).contains("No peers paired yet"),
        "and the reader is left in /serve"
    );

    // A debug build is warned of nothing, so /serve opens as ever.
    let mut application = super::support::access_application();
    let mut quiet = standing(IdentityBacking::None);
    quiet.release_build = false;
    quiet.runtime_permanent_failure =
        Some(problem(IdentityProblemDisposition::ConfirmedPermanentLoss));
    hear(&mut application, quiet);
    begin_invite(&mut application);
    assert_eq!(modal_prose(&application), "");
}

#[test]
fn first_use_from_invite_review_keeps_the_selected_ways_until_a_fresh_confirmation() {
    let mut app = super::support::access_application();
    deliver_listener(&mut app, open_at(7777));
    let request = begin_invite(&mut app);
    app.handle_event(ApplicationEvent::ServingPrepared {
        request,
        candidates: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        addresses_unavailable: None,
    })
    .unwrap();
    let mut absent = standing(IdentityBacking::None);
    absent.record = Some(LocalIdentityRecordState::Absent);
    absent.blast_radius = Default::default();
    hear(&mut app, absent.clone());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::BeginFirstUseIdentity
    );
    absent.record = Some(LocalIdentityRecordState::Present {
        kind: IdentityKindId::HardwareMlDsa87,
        storage: "In hardware".into(),
        algorithm: "ML-DSA-87".into(),
        fingerprint: "ab".repeat(32),
        software_warning: None,
    });
    assert_eq!(
        app.handle_event(ApplicationEvent::Managed(ManagedEvent::IdentityStanding(
            absent
        )))
        .unwrap(),
        ApplicationTransition::Continue
    );
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::IssueInvite { .. }
    ));
}

#[test]
fn an_invite_refused_for_want_of_the_key_needs_new_confirmation_after_recovery() {
    let mut application = super::support::access_application();
    deliver_listener(&mut application, open_at(7777));
    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            addresses_unavailable: None,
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
            error: shaman_client_model::invite_ways::IssueFailure::Refused(Box::new(
                shaman::protocol::SessionError {
                    identity_problem: Some(Box::new(fallback(SoftwareFallbackTier::System))),
                    ..shaman::protocol::SessionError::new(
                        shaman::protocol::SessionErrorCode::InvalidInviteWays,
                        "this server's identity key could not be got".to_owned(),
                    )
                },
            )),
        })
        .expect("take the refusal");
    press(&mut application, KeyCode::Right);
    let (request, _) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::IssueInvite {
        issuance: again, ..
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("a fresh confirmation issues the invite");
    };
    assert_eq!(again, issuance, "of the very ways chosen before");
}

#[test]
fn a_kind_or_tier_this_build_does_not_know_offers_retry_alone() {
    for disposition in [
        IdentityProblemDisposition::Unknown,
        IdentityProblemDisposition::FallbackEligible {
            strongest_software_tier: SoftwareFallbackTier::Unknown,
        },
    ] {
        let mut application = serve_refused(problem(disposition));
        let modal = modal_prose(&application);
        assert!(
            modal.contains("This account cannot open /dev/tpmrm0."),
            "{modal}"
        );
        assert!(modal.contains("Retry"), "{modal}");
        for withheld in [
            "Use owner-only file",
            "Use platform credential store",
            "Replace identity",
            "plaintext",
        ] {
            assert!(!modal.contains(withheld), "{withheld:?} in {modal}");
        }
        assert!(matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue
        ));
        assert!(matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::BeginServing { .. }
        ));
    }
}

#[test]
fn an_act_awaiting_the_server_stands_through_esc_a_press_outside_and_another_refusal() {
    let mut application = serve_refused(fallback(SoftwareFallbackTier::System));
    press(&mut application, KeyCode::Right);
    let (request, _) = acting(press(&mut application, KeyCode::Enter));

    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    left_click_at(&mut application, (0, 0));
    assert!(modal_prose(&application).contains("Use platform credential store…"));

    // Its answer still lands, and the use it put right is tried again.
    assert!(matches!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::Continue
    ));
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginServing { .. }
    ));
}

#[test]
fn the_modals_buttons_take_a_press_as_their_keys_do() {
    let mut application = serve_refused(fallback(SoftwareFallbackTier::File));
    let buffer = rendered_application_buffer(&application, 160, 30);
    let at = text_position(&buffer, "Use owner-only file");
    let (request, act) = acting(left_click_at(&mut application, at));
    assert_eq!(act, IdentityAct::AllowSoftware(SoftwareFallbackTier::File));
    acted(&mut application, request, Err("refused".to_owned()));

    let buffer = rendered_application_buffer(&application, 160, 30);
    let at = text_position(&buffer, "Cancel");
    assert_eq!(
        left_click_at(&mut application, at),
        ApplicationTransition::Continue
    );
    assert_eq!(modal_prose(&application), "");
}

#[test]
fn serve_offers_its_identity_keys_only_while_it_draws_them() {
    let mut application = super::support::access_application();
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    begin_invite(&mut application);
    // Preparing serving draws no identity line, so its keys do nothing.
    assert!(shown(&application).contains("Preparing serving"));
    assert_eq!(
        press(&mut application, KeyCode::Char('h')),
        ApplicationTransition::Continue
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::Continue
    );
    assert_eq!(modal_prose(&application), "");
}

#[test]
fn serve_keeps_the_software_key_notice_dismissed_at_the_server_on_its_own_key() {
    let mut application = serving_with(standing(software(SoftwareFallbackTier::File, true)));
    let picker = shown(&application);
    assert!(
        prose(&application).contains("d don't remind me again"),
        "{picker}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::DismissIdentitySoftwareNotice {
            fingerprint: "sha256:soft".to_owned()
        }
    );
    // The Server says it keeps it so, and the key is no longer offered.
    let mut dismissed = standing(software(SoftwareFallbackTier::File, true));
    dismissed.backing = IdentityBacking::Software {
        tier: SoftwareFallbackTier::File,
        fingerprint: "sha256:soft".to_owned(),
        hardware_available: true,
        notice_dismissed: true,
    };
    hear(&mut application, dismissed);
    let picker = shown(&application);
    assert!(!picker.contains("don't remind me"), "{picker}");
    assert!(picker.contains("h move to hardware"), "{picker}");
    assert_eq!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::Continue
    );
}

#[test]
fn moving_to_hardware_from_an_invite_lists_the_peers_anew() {
    let mut application = super::support::access_application();
    hear(
        &mut application,
        standing(software(SoftwareFallbackTier::System, true)),
    );
    deliver_listener(&mut application, open_at(7777));
    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            addresses_unavailable: None,
        })
        .unwrap();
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
                invite: "shaman-v1-example".to_owned().into(),
                serial: 1,
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            },
        })
        .unwrap();
    deliver_peers(
        &mut application,
        vec![Peer {
            id: "peer-laptop".to_owned(),
            fingerprint: "laptop-fingerprint".to_owned(),
            name: "laptop".to_owned(),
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
        }],
    );
    assert!(shown(&application).contains("laptop-f"));
    press(&mut application, KeyCode::Char('h'));
    press(&mut application, KeyCode::Tab);
    let (request, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::MoveToHardware);
    assert_eq!(
        acted(&mut application, request, Ok(())),
        ApplicationTransition::Continue,
        "the server tells its clients of the peers it ended by itself"
    );
    deliver_peers(&mut application, Vec::new());
    let shown = shown(&application);
    assert!(!shown.contains("laptop-f"), "{shown}");
    assert!(shown.contains("No peers paired yet"), "{shown}");
}

#[test]
fn inline_first_use_step_in_pair_preserves_typed_invite_across_cancellation_and_resumes_on_success()
{
    let mut application = super::support::access_application();
    let _ = run_slash_command(&mut application, "/pair");
    type_terminal_text(&mut application, "shaman-v2-TYPEDINVITE");
    assert!(
        prose(&application).contains("Invite entered")
            && !prose(&application).contains("shaman-v2-TYPEDINVITE"),
        "invite text is typed in /pair"
    );

    let mut absent = standing(IdentityBacking::None);
    absent.record = Some(LocalIdentityRecordState::Absent);
    absent.blast_radius = Default::default();
    hear(&mut application, absent);
    let ApplicationTransition::PreviewInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("preview before identity setup")
    };
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v2-TYPEDINVITE".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".into(),
                fingerprint: "local-preview".into(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .unwrap();
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginFirstUseIdentity
    );
    let id = application.identity_attempt().unwrap();
    assert_eq!(modal_prose(&application), "");
    assert!(prose(&application).contains("This machine's identity"));

    for (seconds, message) in [
        (2, "Still checking this machine's hardware"),
        (8, "Nothing has been created or changed"),
    ] {
        application
            .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
                id,
                result: IdentityResult::Progress(std::time::Duration::from_secs(seconds)),
            }))
            .unwrap();
        assert!(prose(&application).contains(message));
    }
    // Hybrid strongest available -> hybrid preselected with no warning, software guarded on Cancel.
    application
        .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: application.identity_attempt().unwrap(),
            result: IdentityResult::Probed(FirstUseProbeResult::HybridStrongest {
                hybrid: HybridOption {
                    title: "Split between the TPM and Windows credential store".to_owned(),
                    hardware_name: "the TPM".to_owned(),
                },
                software: Some(SoftwareOption {
                    tier: SoftwareFallbackTier::System,
                    title: "In the Windows credential store alone".to_owned(),
                    risk: "Keys kept in the Windows credential store alone may be extracted."
                        .to_owned(),
                }),
                unavailable_summary: Some("TPM does not support hardware ML-DSA.".to_owned()),
                folded_summary: "Checked hardware: TPM found · no ML-DSA in hardware".to_owned(),
            }),
        }))
        .unwrap();
    let chooser = prose(&application);
    assert!(chooser.contains("Split between the TPM and Windows credential store"));
    assert!(chooser.contains("Two keys that must both sign"));
    assert!(chooser.contains("Checked hardware: TPM found · no ML-DSA in hardware"));

    // Esc cancels cleanly in place, keeping the typed invite intact!
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let after_cancel = prose(&application);
    assert!(after_cancel.contains(CANCELLED_IN_PLACE), "{after_cancel}");
    assert!(after_cancel.contains("local-preview"), "{after_cancel}");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginFirstUseIdentity
    );
    let retry = application.identity_attempt().unwrap();
    assert_ne!(id, retry);
    let answer = |id| {
        ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id,
            result: IdentityResult::Ready("In hardware".into()),
        })
    };
    assert_eq!(
        application.handle_event(answer(id)).unwrap(),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::PrepareInvite { prepare, .. } =
        application.handle_event(answer(retry)).unwrap()
    else {
        panic!("resumes verification only")
    };
    assert_eq!(prepare.invite, "shaman-v2-TYPEDINVITE");
}

#[test]
fn hardware_first_use_in_serve_shows_preparation_only_then_actual_store_and_algorithm() {
    let mut application = super::support::access_application();
    let _ = run_slash_command(&mut application, "/serve");
    let mut absent = standing(IdentityBacking::None);
    absent.record = Some(LocalIdentityRecordState::Absent);
    absent.blast_radius = Default::default();
    hear(&mut application, absent);
    assert_eq!(
        press(&mut application, KeyCode::Char('n')),
        ApplicationTransition::BeginFirstUseIdentity
    );
    let transition = application
        .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: application.identity_attempt().unwrap(),
            result: IdentityResult::Probed(FirstUseProbeResult::HardwareReady {
                target: FirstUseTarget::HardwareMlDsa87,
                storage_label: "the Secure Enclave".to_owned(),
                folded_summary: "Checked hardware: Secure Enclave supports ML-DSA-87".to_owned(),
            }),
        }))
        .unwrap();
    assert_eq!(
        transition,
        ApplicationTransition::PrepareFirstUseIdentity(FirstUseTarget::HardwareMlDsa87)
    );
    let prep = prose(&application);
    assert!(prep.contains("Preparing this machine's identity in the Secure Enclave (ML-DSA-87)"));
    assert!(!prep.contains("Use software alone?"));

    application
        .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: application.identity_attempt().unwrap(),
            result: IdentityResult::Ready("Identity kept in the Secure Enclave (ML-DSA-87)".into()),
        }))
        .unwrap();
    let done = prose(&application);
    assert!(
        done.contains("Identity kept in the Secure Enclave (ML-DSA-87)"),
        "{done}"
    );
}

#[test]
fn serve_shows_persistent_local_status_full_fingerprint_copy_peer_details_and_per_upgrade_dismissal()
 {
    let full_fp = "0123456789abcdef".repeat(4);
    let peer_fp = "fedcba9876543210".repeat(4);

    // Hybrid identity: quiet persistent status, NO software warning!
    let mut hybrid_standing = standing(IdentityBacking::None);
    hybrid_standing.record = Some(LocalIdentityRecordState::Present {
        kind: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
        storage: "Split between the TPM and Windows credential store".to_owned(),
        algorithm: "P-256 with ML-DSA-65".to_owned(),
        fingerprint: full_fp.clone(),
        software_warning: None,
    });
    hybrid_standing.upgrade_offer = Some(IdentityUpgradeOffer {
        current_fingerprint: full_fp.clone(),
        best_available: IdentityKindId::HardwareMlDsa87,
        target_label: "in the Secure Enclave (ML-DSA-87)".to_owned(),
        cli_command: "shaman server identity rotate --yes".to_owned(),
        dismissed: false,
    });
    let mut application = super::support::access_application();
    hear(&mut application, hybrid_standing);
    let _ = run_slash_command(&mut application, "/serve");
    deliver_peers(
        &mut application,
        vec![Peer {
            id: peer_fp.clone(),
            fingerprint: peer_fp.clone(),
            name: "workstation".to_owned(),
            behind: false,
            connected: false,
            paired_at: None,
            last_seen_at: None,
            grant: PeerGrantPreset::Operate.grant().into(),
            identity: Some(SavedIdentityDetails {
                strategy: IdentityStrategyTag::Hardware,
                algorithm: IdentityAlgorithmTag::MlDsa87,
                unknown_attempt: false,
            }),
            saved_grant: None,
            grant_revision: 0,
            active_paths: Vec::new(),
            network_sharing: Default::default(),
        }],
    );

    let initial = prose(&application);
    assert!(
        initial.contains(
            "Identity: Split between the TPM and Windows credential store (P-256 with ML-DSA-65)"
        ),
        "{initial}"
    );
    assert!(!initial.contains("! Identity:"), "{initial}");
    // Ordinary peer list shows NO storage claims, ratings, or warnings!
    assert!(
        !initial.contains("This machine reports keeping its key in hardware."),
        "{initial}"
    );
    assert!(
        initial.contains("Stronger identity available: in the Secure Enclave (ML-DSA-87)"),
        "{initial}"
    );

    // Reveal full local 64-hex fingerprint (`f`) and copy it (`y`).
    press(&mut application, KeyCode::Char('f'));
    assert!(prose(&application).contains(&full_fp));
    assert_eq!(
        press(&mut application, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard(full_fp.clone().into())
    );

    // A passive /serve read is enough. No map or outgoing check is involved.
    use shaman::protocol::{
        BackupEvidence, BackupPathObservation, ConnectionDirection, ConnectionWorkState,
        ConnectivityTransitionKind, IncomingPeerHistorySnapshot, LiveConnectionRecord,
        LocalConnectivitySnapshot, PathInstance, RedactedHistoryEntry, RemoteConnectivitySnapshot,
        RemoteDiagnosticReason, ServingPathKind,
    };
    let id = peer_fp.clone();
    let event = RedactedHistoryEntry {
        transition: ConnectivityTransitionKind::UdpSuppressed,
        reason: RemoteDiagnosticReason::UdpDidNotAnswer,
        connection_id: Some("secret-connection".into()),
        ..Default::default()
    };
    let expected =
        RemoteConnectivitySnapshot::format_redacted_history_copy(std::slice::from_ref(&event));
    let snapshot = LocalConnectivitySnapshot {
        revision: 10,
        incoming_history: vec![IncomingPeerHistorySnapshot {
            peer_id: id.clone(),
            history: vec![event],
        }],
        connections: vec![LiveConnectionRecord {
            connection_id: "secret-connection".into(),
            correlation_id: None,
            direction: ConnectionDirection::Incoming,
            peer_fingerprint: id.clone(),
            remote_alias: None,
            peer_id: Some(id.clone()),
            primary: Some(PathInstance::new("p", ServingPathKind::RelayQuic)),
            backups: vec![BackupPathObservation::ready(
                "b",
                ServingPathKind::DirectTcp,
            )],
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: vec![],
            missing_evidence: vec![],
        }],
        ..Default::default()
    };
    assert!(!expected.contains("secret-connection"));
    assert!(!expected.contains(&id));
    application
        .handle_event(ApplicationEvent::IncomingConnectivity(Box::new(snapshot)))
        .unwrap();
    // Reveal peer details (`v`) -> shows full 64-hex fingerprint + algorithm + attributed storage claim, copyable (`y`).
    press(&mut application, KeyCode::Char('v'));
    let peer_view = prose(&application);
    assert!(peer_view.contains(&peer_fp), "{peer_view}");
    let details = rendered_application_rows_at(&application, 160, 55).join("\n");
    for label in [
        "Relay · QUIC",
        "Backup ready",
        "UDP didn't answer",
        "c copy redacted history",
    ] {
        assert!(details.contains(label), "{details}");
    }
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(expected.into())
    );
    assert!(
        peer_view.contains("Outbound · workstation: Not paired"),
        "{peer_view}"
    );
    assert!(
        peer_view.contains("Inbound · workstation: Operate"),
        "{peer_view}"
    );
    assert!(peer_view.contains("Algorithm: ML-DSA-87"), "{peer_view}");
    assert!(
        peer_view.contains("This machine reports keeping its key in hardware."),
        "{peer_view}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard(peer_fp.into())
    );

    // Dismissing voluntary upgrade sends per-(fingerprint, best_available) dismissal!
    assert_eq!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::DismissIdentityUpgradeNotice(IdentityNoticeDismissal {
            fingerprint: full_fp.clone(),
            best_available: Some(IdentityKindId::HardwareMlDsa87),
        })
    );

    // Opening upgrade confirmation explains re-pairing & lingering authority; failed replacement leaves state intact.
    press(&mut application, KeyCode::Char('h'));
    let confirm = modal_prose(&application);
    assert!(confirm.contains("Upgrade identity"), "{confirm}");
    assert!(
        confirm.contains("pair devices and log in to relays again"),
        "{confirm}"
    );
    assert!(confirm.contains("suspect compromise"), "{confirm}");
    press(&mut application, KeyCode::Tab);
    let (req, act) = acting(press(&mut application, KeyCode::Enter));
    assert_eq!(act, IdentityAct::MoveToHardware);
    assert_eq!(
        acted(
            &mut application,
            req,
            Err("hardware verification failed".to_owned())
        ),
        ApplicationTransition::Continue
    );
    assert!(modal_prose(&application).contains("hardware verification failed"));
    press(&mut application, KeyCode::Esc);
    assert!(prose(&application).contains(&full_fp));
}

#[test]
fn connect_remote_details_show_attributed_storage_full_fingerprint_and_unknown_identity_message() {
    let remote_fp = "aabbccdd11223344".repeat(4);
    let mut application = super::support::access_application();
    let _ = run_slash_command(&mut application, "/connect");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            Remote {
                edit_revision: Default::default(),
                name: "future-box".to_owned(),
                fingerprint: remote_fp.clone(),
                ways: vec![Way::Direct("10.0.0.9:7777".parse().unwrap())],
                status: RemoteStatus::Unavailable,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: Some(SavedIdentityDetails {
                    strategy: IdentityStrategyTag::Unknown,
                    algorithm: IdentityAlgorithmTag::Unknown,
                    unknown_attempt: false,
                }),
                network_sharing: Default::default(),
            },
            Remote {
                edit_revision: Default::default(),
                name: "saved-studio".to_owned(),
                fingerprint: "1122334455667788".repeat(4),
                ways: vec![Way::Direct("10.0.0.10:7777".parse().unwrap())],
                status: RemoteStatus::Unavailable,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: Some(SavedIdentityDetails {
                    strategy: IdentityStrategyTag::Hardware,
                    algorithm: IdentityAlgorithmTag::MlDsa87,
                    unknown_attempt: true,
                }),
                network_sharing: Default::default(),
            },
        ]))
        .unwrap();
    // Move from Local to `future-box`.
    press(&mut application, KeyCode::Down);
    // Ordinary remote list keeps protection details out!
    assert!(
        !prose(&application).contains("Update Shaman on this machine to recognise this identity.")
    );
    // Toggle remote details (`v`) -> shows full 64-hex pin + unknown identity message, offline!
    press(&mut application, KeyCode::Char('v'));
    let detail = prose(&application);
    assert!(detail.contains(&remote_fp), "{detail}");
    assert!(
        detail.contains("Update Shaman on this machine to recognise this identity."),
        "{detail}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard(remote_fp.into())
    );

    // Move to `saved-studio` which had an unsupported proof attempt -> preserves and labels saved pairing.
    press(&mut application, KeyCode::Down);
    let preserved = prose(&application);
    assert!(
        preserved.contains(
            "Saved pairing: ML-DSA-87 · This machine reports keeping its key in hardware."
        ),
        "{preserved}"
    );
    assert!(
        preserved.contains("Update Shaman on this machine to recognise this identity."),
        "{preserved}"
    );
}

#[test]
fn serve_ways_mode_reveals_and_copies_full_local_fingerprint_when_serving_is_off() {
    let full_fp = "a1b2c3d4e5f60718".repeat(4);
    let mut standing_off = standing(IdentityBacking::None);
    standing_off.record = Some(LocalIdentityRecordState::Present {
        kind: IdentityKindId::HardwareMlDsa87,
        storage: "In the Secure Enclave".to_owned(),
        algorithm: "ML-DSA-87".to_owned(),
        fingerprint: full_fp.clone(),
        software_warning: None,
    });
    // serving_with opens `/serve` directly in ServeInputMode::Ways ("Choose invite addresses").
    let mut application = serving_with(standing_off);
    assert!(prose(&application).contains("Choose invite addresses"));
    assert!(!prose(&application).contains(&full_fp));

    press(&mut application, KeyCode::Char('f'));
    assert!(
        prose(&application).contains(&full_fp),
        "f must reveal full 64-hex fingerprint in ServeInputMode::Ways"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard(full_fp.into())
    );
}

#[test]
fn opening_overlays_with_absent_identity_is_passive_until_inviting_and_maps_ml_dsa_65_and_hybrid() {
    let mut absent_standing = standing(IdentityBacking::None);
    absent_standing.blast_radius = Default::default();
    absent_standing.record = Some(LocalIdentityRecordState::Absent);

    for command in ["/serve", "/pair", "/connect", "/relay"] {
        let mut app = super::support::access_application();
        hear(&mut app, absent_standing.clone());
        let transition = run_slash_command(&mut app, command);
        assert!(
            !matches!(transition, ApplicationTransition::BeginFirstUseIdentity),
            "{command} must be passive"
        );
        assert!(!prose(&app).contains("Checking what this machine"));
        assert_eq!(
            modal_prose(&app),
            "",
            "{command} must not open a separate modal for first-use step"
        );
    }

    // 2. Probed HardwareMlDsa65 maps to FirstUseTarget::HardwareMlDsa65 (not 87)
    //    and skips any chooser.
    let status_65 = IdentityStatus {
        backing: IdentityBacking::None,
        allow_software: None,
        dismissed_software_notice_fingerprint: None,
        blast_radius: IdentityBlastRadius::default(),
        shaman_identity_store_override: None,
        hardware_probe: None,
        release_build: true,
        strongest_software_tier: None,
        record: Some(LocalIdentityRecordState::Absent),
        upgrade_offer: None,
        software_consent: None,
        pq_probe: Some(PqCapabilityProbeStatus::HardwareMlDsa65 {
            storage_label: "the TPM 2.0".to_owned(),
            folded_summary: "Checked hardware: TPM supports ML-DSA-65".to_owned(),
        }),
    };
    let mut app65 = super::support::access_application();
    hear(&mut app65, absent_standing.clone());
    let _ = run_slash_command(&mut app65, "/serve");
    assert!(matches!(
        press(&mut app65, KeyCode::Char('i')),
        ApplicationTransition::BeginFirstUseIdentity
    ));
    let prepare = app65
        .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: app65.identity_attempt().unwrap(),
            result: IdentityResult::Probed(probe_result_from_status(&status_65)),
        }))
        .unwrap();
    assert_eq!(
        prepare,
        ApplicationTransition::PrepareFirstUseIdentity(FirstUseTarget::HardwareMlDsa65)
    );
    assert!(
        prose(&app65).contains("ML-DSA-65"),
        "expected ML-DSA-65 preparation text"
    );

    // 3. Probed HybridChoice opens chooser with Hybrid preselected, and selecting
    //    software opens "Use software alone?" defaulting to Cancel.
    let status_hybrid = IdentityStatus {
        pq_probe: Some(PqCapabilityProbeStatus::HybridChoice {
            hybrid_storage_label: "the TPM and Windows credential store".to_owned(),
            hardware_name: "the TPM".to_owned(),
            software_tier: Some(SoftwareFallbackTier::System),
            software_storage_label: Some("the Windows credential store".to_owned()),
            unavailable_summary: Some("TPM does not support hardware ML-DSA.".to_owned()),
            folded_summary: "Checked hardware: TPM found · no ML-DSA in hardware".to_owned(),
        }),
        ..status_65
    };
    let mut app_hybrid = super::support::access_application();
    hear(&mut app_hybrid, absent_standing);
    let _ = run_slash_command(&mut app_hybrid, "/serve");
    assert!(matches!(
        press(&mut app_hybrid, KeyCode::Char('i')),
        ApplicationTransition::BeginFirstUseIdentity
    ));
    let after_probe = app_hybrid
        .handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: app_hybrid.identity_attempt().unwrap(),
            result: IdentityResult::Probed(probe_result_from_status(&status_hybrid)),
        }))
        .unwrap();
    assert_eq!(after_probe, ApplicationTransition::Continue);
    let chooser = prose(&app_hybrid);
    assert!(chooser.contains("Split between the TPM and Windows credential store"));
    assert!(chooser.contains("Two keys that must both sign"));

    // Move to software alone and press Enter -> opens "Use software alone?" defaulting to Cancel.
    assert_eq!(
        press(&mut app_hybrid, KeyCode::Down),
        ApplicationTransition::Continue
    );
    assert_eq!(
        press(&mut app_hybrid, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(prose(&app_hybrid).contains(SOFTWARE_QUESTION));
    // Pressing Enter immediately activates Cancel (returning to Hybrid chooser, NOT preparing software).
    assert_eq!(
        press(&mut app_hybrid, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(
        !prose(&app_hybrid).contains(SOFTWARE_QUESTION),
        "default Enter on guarded software confirmation beside hybrid must cancel back to chooser"
    );
    // Pressing Enter now confirms the preselected Hybrid option.
    assert_eq!(
        press(&mut app_hybrid, KeyCode::Enter),
        ApplicationTransition::PrepareFirstUseIdentity(FirstUseTarget::Hybrid)
    );
}

fn saved_identity(key: &str) -> IdentityStanding {
    let mut current = standing(software(SoftwareFallbackTier::System, true));
    current.record = Some(LocalIdentityRecordState::Present {
        kind: IdentityKindId::SoftwareMlDsa87,
        storage: "In the login keychain".into(),
        algorithm: "ML-DSA-87".into(),
        fingerprint: key.repeat(64),
        software_warning: None,
    });
    current.upgrade_offer = Some(shaman_protocol::IdentityUpgradeOffer {
        current_fingerprint: key.repeat(64),
        best_available: IdentityKindId::HardwareMlDsa87,
        target_label: "in hardware".into(),
        cli_command: String::new(),
        dismissed: false,
    });
    current
}

fn unreadable() -> IdentityStanding {
    let mut temporary = standing(IdentityBacking::None);
    temporary.record = Some(LocalIdentityRecordState::Unreadable {
        detail: "Store locked".into(),
    });
    temporary.review = None;
    temporary
}

#[test]
fn replacement_review_closes_on_equal_count_changes_and_ignores_the_old_reply() {
    let mut current = saved_identity("a");
    let mut app = serving_with(current.clone());
    press(&mut app, KeyCode::Char('h'));
    assert!(modal_prose(&app).contains("Upgrade identity"));
    press(&mut app, KeyCode::Tab);
    let (id, _) = acting(press(&mut app, KeyCode::Enter));
    current.review = Some([9; 32]);
    hear(&mut app, current);
    assert!(!shown(&app).contains("Upgrade identity"));
    press(&mut app, KeyCode::Char('h'));
    assert_eq!(
        acted(&mut app, id, Err("obsolete answer".into())),
        ApplicationTransition::Continue
    );
    let fresh = modal_prose(&app);
    assert!(
        fresh.contains("Upgrade identity") && !fresh.contains("obsolete answer"),
        "{fresh}"
    );
}

#[test]
fn only_a_replacement_discards_a_live_invite_and_offer() {
    let mut app = super::support::access_application();
    hear(&mut app, saved_identity("a"));
    deliver_listener(&mut app, open_at(7777));
    let request = begin_invite(&mut app);
    app.handle_event(ApplicationEvent::ServingPrepared {
        request,
        candidates: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        addresses_unavailable: None,
    })
    .unwrap();
    let ApplicationTransition::IssueInvite { request, .. } = press(&mut app, KeyCode::Enter) else {
        panic!("issue invite")
    };
    app.handle_event(ApplicationEvent::InviteIssued {
        request,
        invite: IssuedInvite {
            direct: vec![],
            expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
            invite: "shaman-v1-example".to_owned().into(),
            serial: 1,
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        },
    })
    .unwrap();
    let mut offer = super::pairing_back::held("desk", None);
    offer.notice = true;
    super::pairing_back::offers(&mut app, vec![offer], vec![]);
    hear(&mut app, unreadable());
    press(&mut app, KeyCode::Char('t'));
    assert!(shown(&app).contains("shaman-v1-example"), "{}", shown(&app));
    hear(&mut app, saved_identity("b"));
    assert!(!shown(&app).contains("shaman-v1-example"));
    assert!(app.take_offer_notice_claims().is_empty());
}

#[test]
fn only_a_replacement_drops_pending_login_instructions() {
    let mut app = super::relays::login_for_identity_test();
    hear(&mut app, saved_identity("a"));
    hear(&mut app, unreadable());
    assert!(shown(&app).contains("WDJB-MJHT"));
    hear(&mut app, saved_identity("b"));
    assert!(!shown(&app).contains("WDJB-MJHT"));
}

#[test]
fn temporary_reads_preserve_peer_and_relay_removal_confirmations_but_replacement_ends_them() {
    for mut app in [
        super::paired_peers::opened(true, super::paired_peers::two_peers()),
        super::relays::relay_for_identity_test(),
    ] {
        let mut current = saved_identity("a");
        current.release_build = false;
        hear(&mut app, current);
        press(&mut app, KeyCode::Char('x'));
        hear(&mut app, unreadable());
        assert!(prose(&app).contains("x confirm removal"), "{}", prose(&app));
        hear(&mut app, saved_identity("b"));
        assert!(!prose(&app).contains("x confirm removal"));
    }
}
