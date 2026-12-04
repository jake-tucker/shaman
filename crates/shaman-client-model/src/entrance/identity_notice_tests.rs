//! How this machine's own Server's identity key stands, as its lifecycle
//! stream says, raises the three identity Notices (ADR-0096): Serving that
//! could not start for want of the key, a key the hardware refused for good
//! while the Server ran, and a software-backed key where hardware could keep
//! it instead — the last dismissed for good, for that key's fingerprint, by
//! asking the Server to keep the dismissal.

use shaman_protocol::{
    IdentityBacking, IdentityBlastRadius, IdentityKeyProblem, IdentityNoticeDismissal,
    IdentityProblemDisposition, IdentityStanding, SoftwareFallbackTier,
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
        backing,
        allow_software: None,
        release_build: true,
        blast_radius: IdentityBlastRadius::default(),
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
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
            fingerprint: "sha256:soft".to_owned()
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
