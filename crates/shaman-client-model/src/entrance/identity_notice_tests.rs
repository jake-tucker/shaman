//! How this machine's own Server's identity key stands, as its lifecycle
//! stream says, raises the three identity Notices (ADR-0096): Serving that
//! could not start for want of the key, a key the hardware refused for good
//! while the Server ran, and a software-backed key where hardware could keep
//! it instead — the last dismissed for good, for that key's fingerprint, by
//! asking the Server to keep the dismissal.

use shaman_protocol::{
    IdentityBacking, IdentityBlastRadius, IdentityKeyProblem, IdentityKindId,
    IdentityNoticeDismissal, IdentityProblemDisposition, IdentityStanding, IdentityUpgradeOffer,
    SoftwareFallbackTier,
};

use crate::{
    events::ManagedEvent,
    fixtures::{model, own_lifecycle},
    notice::{NoticeIdentity, NoticeKind, NoticeSeverity},
};

use super::*;

fn software(hardware_available: bool, notice_dismissed: bool) -> IdentityBacking {
    IdentityBacking::Software {
        tier: SoftwareFallbackTier::System,
        fingerprint: "sha256:soft".to_owned(),
        hardware_available,
        notice_dismissed,
    }
}

fn standing(backing: IdentityBacking) -> IdentityStanding {
    IdentityStanding {
        review: Some([1; 32]),
        backing,
        allow_software: None,
        release_build: true,
        blast_radius: IdentityBlastRadius::default(),
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
        record: None,
        upgrade_offer: None,
        software_consent: None,
    }
}

fn problem(disposition: IdentityProblemDisposition, cause: &str) -> IdentityKeyProblem {
    IdentityKeyProblem {
        disposition,
        hardware_backend: Some("TPM 2.0".to_owned()),
        cause: cause.to_owned(),
        remediation: "Turn the TPM on in the firmware settings.".to_owned(),
        blast_radius: None,
    }
}

fn hear(model: &mut ClientModel, standing: IdentityStanding) {
    own_lifecycle(model, ManagedEvent::IdentityStanding(standing));
}

fn kinds(model: &ClientModel) -> Vec<NoticeKind> {
    model
        .notices()
        .active()
        .iter()
        .map(|notice| notice.kind.clone())
        .collect()
}

#[test]
fn a_software_key_hardware_could_keep_raises_one_warning_pointing_at_serve() {
    let mut model = model();
    hear(&mut model, standing(software(true, false)));
    let notice = model.notices().showing().expect("a notice of the key");
    assert_eq!(
        notice.kind,
        NoticeKind::IdentitySoftwareKeyHardwareAvailable
    );
    assert_eq!(
        notice.identity,
        NoticeIdentity::IdentitySoftwareKeyHardwareAvailable("sha256:soft".to_owned())
    );
    assert_eq!(notice.severity, NoticeSeverity::Warning);
    assert_eq!(
        notice.text,
        "This server's identity key is software-backed, and hardware security is available — \
         run `shaman` and open /serve to move to hardware."
    );
}

#[test]
fn no_identity_notice_is_raised_for_a_key_that_warns_of_nothing() {
    // Opted into software on a machine with no hardware to keep it.
    let mut model = model();
    hear(&mut model, standing(software(false, false)));
    assert_eq!(kinds(&model), []);
    // Its notice dismissed for good already.
    hear(&mut model, standing(software(true, true)));
    assert_eq!(kinds(&model), []);
    // Hardware-backed, or no key yet.
    hear(
        &mut model,
        standing(IdentityBacking::Hardware {
            backend: "Secure Enclave".to_owned(),
            fingerprint: "sha256:hard".to_owned(),
        }),
    );
    hear(&mut model, standing(IdentityBacking::None));
    assert_eq!(kinds(&model), []);
}

#[test]
fn a_debug_or_cargo_run_server_raises_no_identity_notice_at_all() {
    let mut model = model();
    let mut quiet = standing(software(true, false));
    quiet.release_build = false;
    quiet.startup_serving_blocked = Some(problem(
        IdentityProblemDisposition::RemediationOnly,
        "the TPM is locked out",
    ));
    quiet.runtime_permanent_failure = Some(problem(
        IdentityProblemDisposition::ConfirmedPermanentLoss,
        "the TPM was cleared",
    ));
    hear(&mut model, quiet);
    assert_eq!(kinds(&model), []);
}

#[test]
fn serving_blocked_at_startup_warns_until_it_clears() {
    let mut model = model();
    let mut blocked = standing(IdentityBacking::None);
    blocked.startup_serving_blocked = Some(problem(
        IdentityProblemDisposition::FallbackEligible {
            strongest_software_tier: SoftwareFallbackTier::File,
        },
        "no TPM 2.0 is available here",
    ));
    hear(&mut model, blocked);
    let notice = model.notices().showing().expect("a notice of serving");
    assert_eq!(notice.kind, NoticeKind::IdentityStartupBlocked);
    assert_eq!(notice.severity, NoticeSeverity::Warning);
    assert_eq!(
        notice.text,
        "Serving could not start because hardware identity is unavailable — run `shaman` and \
         open /serve to resolve."
    );

    hear(&mut model, standing(IdentityBacking::None));
    assert_eq!(
        kinds(&model),
        [],
        "withdrawn once serving is no longer blocked"
    );
}

#[test]
fn serving_blocked_at_startup_by_a_software_key_lost_for_good_says_it_is_lost() {
    let mut model = model();
    let mut blocked = standing(IdentityBacking::None);
    let mut lost = problem(
        IdentityProblemDisposition::ConfirmedPermanentLoss,
        "the key kept in the file is not this server's identity key",
    );
    lost.hardware_backend = None;
    blocked.startup_serving_blocked = Some(lost);
    hear(&mut model, blocked);
    let notice = model.notices().showing().expect("a notice of serving");
    assert_eq!(notice.kind, NoticeKind::IdentityStartupBlocked);
    assert_eq!(
        notice.text,
        "Serving could not start because this server's identity key is lost — run `shaman` and \
         open /serve to resolve."
    );
    assert!(
        !notice.text.contains("hardware"),
        "nothing of it is hardware"
    );
}

#[test]
fn a_key_refused_for_good_while_running_is_an_error_until_the_identity_is_replaced() {
    let mut model = model();
    let mut refused = standing(IdentityBacking::Hardware {
        backend: "TPM 2.0".to_owned(),
        fingerprint: "sha256:hard".to_owned(),
    });
    refused.runtime_permanent_failure = Some(problem(
        IdentityProblemDisposition::ConfirmedPermanentLoss,
        "the TPM was cleared",
    ));
    hear(&mut model, refused);
    let notice = model.notices().showing().expect("a notice of the key");
    assert_eq!(notice.kind, NoticeKind::IdentityRuntimeFailed);
    assert_eq!(notice.severity, NoticeSeverity::Error);
    assert_eq!(
        notice.text,
        "This server's hardware identity key can no longer sign — run `shaman` and open /serve \
         to recover."
    );

    hear(&mut model, standing(IdentityBacking::None));
    assert_eq!(
        kinds(&model),
        [],
        "withdrawn once the identity starts again"
    );
}

#[test]
fn dismissing_the_software_key_notice_asks_the_server_to_keep_it_dismissed_and_another_client_withdraws_it()
 {
    let mut model = model();
    hear(&mut model, standing(software(true, false)));
    let identity = model.notices().showing().unwrap().identity.clone();
    assert_eq!(
        identity.persisted_dismissal(),
        Some(IdentityNoticeDismissal {
            fingerprint: "sha256:soft".to_owned(),
            best_available: None,
        })
    );
    assert!(model.notices_mut().dismiss(&identity));
    assert_eq!(kinds(&model), []);
    // Heard again before the Server says it kept the dismissal, it stays down.
    hear(&mut model, standing(software(true, false)));
    assert_eq!(kinds(&model), []);

    // Another Client, which dismissed it: the Server says so, and it goes.
    let mut other = crate::fixtures::model();
    hear(&mut other, standing(software(true, false)));
    assert_eq!(
        kinds(&other),
        [NoticeKind::IdentitySoftwareKeyHardwareAvailable]
    );
    hear(&mut other, standing(software(true, true)));
    assert_eq!(kinds(&other), []);

    // Only that notice's dismissal is kept by the Server.
    assert_eq!(
        NoticeIdentity::IdentityStartupBlocked("cause".to_owned()).persisted_dismissal(),
        None
    );
}

#[test]
fn voluntary_upgrade_notice_is_keyed_per_fingerprint_and_best_available_upgrade() {
    let mut model = model();
    let fp = "ab".repeat(32);

    let mut hybrid_offer = standing(IdentityBacking::None);
    hybrid_offer.upgrade_offer = Some(IdentityUpgradeOffer {
        current_fingerprint: fp.clone(),
        best_available: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
        target_label: "split between the TPM and Windows credential store (P-256 with ML-DSA-65)"
            .to_owned(),
        cli_command: "shaman server identity rotate --yes".to_owned(),
        dismissed: false,
    });
    hear(&mut model, hybrid_offer.clone());
    let notice = model
        .notices()
        .showing()
        .expect("hybrid upgrade notice shown");
    assert_eq!(
        notice.identity.persisted_dismissal(),
        Some(IdentityNoticeDismissal {
            fingerprint: fp.clone(),
            best_available: Some(IdentityKindId::HybridMlDsa65EcdsaP256Sha512),
        })
    );

    // Dismissing hybrid keeps hybrid down...
    let dismissed_id = notice.identity.clone();
    assert!(model.notices_mut().dismiss(&dismissed_id));
    hear(&mut model, hybrid_offer);
    assert_eq!(kinds(&model), []);

    // ...but a later stronger hardware ML-DSA-87 upgrade for the SAME fingerprint still appears!
    let mut hw_offer = standing(IdentityBacking::None);
    hw_offer.upgrade_offer = Some(IdentityUpgradeOffer {
        current_fingerprint: fp.clone(),
        best_available: IdentityKindId::HardwareMlDsa87,
        target_label: "in the Secure Enclave (ML-DSA-87)".to_owned(),
        cli_command: "shaman server identity rotate --yes".to_owned(),
        dismissed: false,
    });
    hear(&mut model, hw_offer);
    let notice = model
        .notices()
        .showing()
        .expect("stronger hardware upgrade still offered");
    assert_eq!(
        notice.identity.persisted_dismissal(),
        Some(IdentityNoticeDismissal {
            fingerprint: fp,
            best_available: Some(IdentityKindId::HardwareMlDsa87),
        })
    );
}

#[test]
fn serving_retries_a_damaged_identity_before_confirming() {
    use crate::identity_step::{IdentityStepAction, IdentityUse, RequestingOverlay, StepPhase};
    use shaman_protocol::LocalIdentityRecordState;
    for record in [
        LocalIdentityRecordState::Unreadable {
            detail: "Locked".into(),
        },
        LocalIdentityRecordState::Unusable {
            detail: "Locked".into(),
            storage: None,
            algorithm: None,
            fingerprint: None,
        },
    ] {
        let mut model = crate::fixtures::model();
        let mut saved = standing(IdentityBacking::None);
        saved.record = Some(record);
        hear(&mut model, saved);
        assert!(model.needs_first_use_identity());
        assert_eq!(
            model.start_identity_step(RequestingOverlay::Settings, IdentityUse::EnableServing),
            IdentityStepAction::Nothing
        );
        assert!(
            matches!(model.identity_step.phase(), Some(StepPhase::Blocked {cause,..}) if cause == "Locked")
        );
        assert!(model.identity_step.ask().is_none());
        assert_eq!(
            model.identity_step.retry_probe(false),
            IdentityStepAction::RetryProbe
        );
    }
}

#[test]
fn replacement_reviews_do_not_revive_and_identity_change_retires_access() {
    let mut model = model();
    let mut current = standing(software(true, false));
    current.record = Some(shaman_protocol::LocalIdentityRecordState::Unusable {
        storage: None,
        algorithm: None,
        fingerprint: None,
        detail: "Lost".into(),
    });
    hear(&mut model, current.clone());
    model.review_identity_replacement();
    assert_eq!(model.reviewed_identity(), current.review);
    current.review = Some([2; 32]);
    hear(&mut model, current.clone());
    current.review = Some([1; 32]);
    hear(&mut model, current.clone());
    assert_eq!(model.reviewed_identity(), None);
    model.access_reading.invite.serial = 8;
    model.access_reading.interactive_busy = true;
    current.record = Some(shaman_protocol::LocalIdentityRecordState::Absent);
    hear(&mut model, current);
    assert_eq!(model.access_reading().invite.serial, 0);
    assert!(!model.access_reading().interactive_busy);
}
