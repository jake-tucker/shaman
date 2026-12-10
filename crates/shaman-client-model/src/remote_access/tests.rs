use shaman_protocol::{
    ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode, PeerCapability,
    PeerGrant, PeerGrantPreset, PostureCeiling, SessionError, SessionErrorCode,
};

use super::{Barred, RemoteAccess, capped, capped_by};

fn desk(grant: PeerGrant) -> RemoteAccess {
    RemoteAccess::new("desk", Some(grant))
}

fn holding(capabilities: &[PeerCapability], ceiling: PostureCeiling) -> RemoteAccess {
    desk(PeerGrant::new(capabilities.iter().copied(), ceiling))
}

fn limited(ceiling: PostureCeiling) -> RemoteAccess {
    holding(PeerGrantPreset::Operate.capabilities(), ceiling)
}

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

#[test]
fn a_remote_that_limits_nothing_is_quiet() {
    for access in [
        RemoteAccess::new("desk", None),
        desk(PeerGrantPreset::Full.grant()),
    ] {
        assert_eq!(access.tag(), None);
        assert_eq!(access.barred(), None);
        assert_eq!(access.ceiling(), None);
        assert_eq!(access.refuses_modes(), None);
        for capability in PeerCapability::ALL {
            assert_eq!(access.wants(capability), None, "{capability:?}");
        }
        let unbounded = claude(ClaudePermissionMode::BypassPermissions);
        assert_eq!(access.caps(&unbounded), None);
        assert_eq!(access.past_ceiling(&unbounded), None);
    }
    assert_eq!(RemoteAccess::new("desk", None).summary(), None);
    assert_eq!(
        desk(PeerGrantPreset::Full.grant()).summary().as_deref(),
        Some("Full")
    );
}

#[test]
fn the_tag_says_what_matters_most_of_what_is_not_allowed() {
    use PeerCapability::{SessionsOperate, SessionsRead, UsageRead};
    for (access, tag) in [
        (holding(&[], PostureCeiling::Ask), "paused"),
        (
            holding(&[UsageRead], PostureCeiling::Routine),
            "sessions not allowed",
        ),
        (holding(&[SessionsRead], PostureCeiling::Ask), "read-only"),
        (
            holding(&[SessionsRead], PostureCeiling::Unknown),
            "read-only",
        ),
        (limited(PostureCeiling::Routine), "routine limit"),
        (
            holding(&[SessionsRead, SessionsOperate], PostureCeiling::Contained),
            "contained limit",
        ),
        (limited(PostureCeiling::Unknown), "unknown limit"),
    ] {
        assert_eq!(access.tag().as_deref(), Some(tag), "{access:?}");
    }
    assert_eq!(
        limited(PostureCeiling::Unrestricted).tag(),
        None,
        "its sessions are worked with to no limit"
    );
}

#[test]
fn what_is_not_allowed_says_why_before_it_is_asked() {
    use PeerCapability::{FilesystemRead, SessionsOperate, SessionsRead, UsageRead};
    let reading = holding(&[SessionsRead], PostureCeiling::Ask);
    assert_eq!(reading.wants(SessionsRead), None);
    assert_eq!(
        reading.wants(SessionsOperate).as_deref(),
        Some("Read-only access on desk — ask its owner to allow operating sessions")
    );
    assert_eq!(
        reading.wants(FilesystemRead).as_deref(),
        Some("Directory browsing is not allowed on desk")
    );
    assert_eq!(
        reading.wants(UsageRead).as_deref(),
        Some("Usage metrics are not allowed on desk")
    );

    let paused = holding(&[], PostureCeiling::Ask);
    assert_eq!(paused.barred(), Some(Barred::Paused));
    for capability in PeerCapability::ALL {
        assert_eq!(
            paused.wants(capability).as_deref(),
            Some("Access to desk is paused. Its owner can resume it there."),
            "a paused Remote allows nothing, whatever is asked"
        );
    }
    let unread = holding(&[UsageRead], PostureCeiling::Ask);
    assert_eq!(unread.barred(), Some(Barred::SessionsNotAllowed));
    assert_eq!(
        unread.wants(SessionsOperate),
        unread.wants(SessionsRead),
        "not read-only, where nothing is read"
    );
    // Operating Sessions that may not be read is no working with them.
    let unseen = holding(&[SessionsOperate], PostureCeiling::Routine);
    assert_eq!(unseen.wants(SessionsOperate), None);
    assert_eq!(
        unseen.withheld().as_deref(),
        Some("Reading sessions is not allowed on desk. Its owner can allow it there.")
    );
    assert_eq!(reading.withheld(), reading.wants(SessionsOperate));
    assert_eq!(limited(PostureCeiling::Ask).withheld(), None);
    assert_eq!(Barred::Paused.marker(), "[access paused]");
    assert_eq!(
        Barred::SessionsNotAllowed.marker(),
        "[sessions not allowed]"
    );
}

#[test]
fn a_posture_past_the_ceiling_is_capped_and_says_at_what() {
    let routine = limited(PostureCeiling::Routine);
    assert_eq!(
        routine.caps(&claude(ClaudePermissionMode::AcceptEdits)),
        None
    );
    assert_eq!(
        routine
            .caps(&claude(ClaudePermissionMode::BypassPermissions))
            .as_deref(),
        Some("Capped at routine by desk")
    );
    assert_eq!(
        limited(PostureCeiling::Contained)
            .caps(&ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::Untrusted,
                sandbox_mode: CodexSandboxMode::DangerFullAccess,
            })
            .as_deref(),
        Some("Capped at contained by desk"),
        "no sandbox takes unrestricted, however much is asked first"
    );
    assert_eq!(
        limited(PostureCeiling::Unknown)
            .caps(&claude(ClaudePermissionMode::AcceptEdits))
            .as_deref(),
        Some("Update Shaman here to read this remote's posture limit"),
        "one this build does not know allows only asking"
    );
    assert_eq!(
        routine.refuses_modes().as_deref(),
        Some("Requires unrestricted access on desk")
    );
    assert_eq!(capped("Accept edits"), "Accept edits (capped)");
    assert_eq!(capped_by("desk"), "Capped by desk's posture limit");
}

#[test]
fn a_session_past_the_ceiling_is_brought_down_to_it_in_one_step() {
    let past = limited(PostureCeiling::Routine)
        .past_ceiling(&claude(ClaudePermissionMode::BypassPermissions))
        .expect("it runs past the ceiling");
    let words = |mode| crate::model_picker::posture_plain_words(&claude(mode));
    assert_eq!(
        past.words,
        format!(
            "This session's approval posture ({}) exceeds your routine limit on desk. Lower it \
             to send prompts.",
            words(ClaudePermissionMode::BypassPermissions)
        )
    );
    let lower = past.lower.expect("it can be lowered");
    assert_eq!(lower.posture, claude(ClaudePermissionMode::AcceptEdits));
    assert_eq!(
        lower.label,
        format!(
            "Lower this session to {}",
            words(ClaudePermissionMode::AcceptEdits)
        )
    );

    let unknown = limited(PostureCeiling::Unknown)
        .past_ceiling(&claude(ClaudePermissionMode::AcceptEdits))
        .expect("held to the lowest there is");
    assert!(
        unknown.words.contains("may exceed your limit on desk"),
        "{}",
        unknown.words
    );
    assert_eq!(
        unknown.lower.map(|lower| lower.posture),
        Some(claude(ClaudePermissionMode::Default))
    );

    let unreadable = limited(PostureCeiling::Contained)
        .past_ceiling(&ApprovalPosture::Unknown)
        .expect("what cannot be read is past any limit");
    assert_eq!(unreadable.lower, None, "there is nothing to lower it to");
    assert!(!unreadable.words.contains("Lower it"));
}

#[test]
fn a_refusal_is_said_as_it_would_have_been_before_asking() {
    // What it last said was wider than what it refuses by now.
    let access = desk(PeerGrantPreset::Full.grant());
    let wanting = |capability| access.refusal(&SessionError::capability_required(capability), None);
    assert_eq!(
        wanting(PeerCapability::SessionsOperate),
        "Read-only access on desk — ask its owner to allow operating sessions"
    );
    assert_eq!(
        wanting(PeerCapability::FilesystemRead),
        "Directory browsing is not allowed on desk"
    );

    let above = claude(ClaudePermissionMode::BypassPermissions);
    let exceeded = SessionError::posture_ceiling_exceeded(PostureCeiling::Routine, "above it");
    assert_eq!(
        access.refusal(&exceeded, Some(&above)),
        limited(PostureCeiling::Routine)
            .past_ceiling(&above)
            .unwrap()
            .words
    );
}

#[test]
fn a_refusal_only_the_server_can_explain_is_said_in_its_own_words() {
    let access = limited(PostureCeiling::Routine);
    let within = claude(ClaudePermissionMode::AcceptEdits);
    let under_way = SessionError::posture_ceiling_exceeded(
        PostureCeiling::Routine,
        "This session is still working under an approval posture above the `routine` limit.",
    );
    assert_eq!(
        access.refusal(&under_way, Some(&within)),
        under_way.message,
        "lowered already, its work under way is what is past the limit"
    );
    assert_eq!(access.refusal(&under_way, None), under_way.message);

    let mut newer = SessionError::new(SessionErrorCode::PeerCapabilityRequired, "No terminals");
    assert_eq!(
        access.refusal(&newer, None),
        "No terminals",
        "a capability this build does not know"
    );
    newer.required_capability = Some(PeerCapability::Unknown);
    assert_eq!(access.refusal(&newer, None), "No terminals");

    let mut unknown_limit = under_way.clone();
    unknown_limit.posture_ceiling = Some(PostureCeiling::Unknown);
    assert_eq!(
        access.refusal(&unknown_limit, Some(&within)),
        unknown_limit.message
    );
    let other = SessionError::new(SessionErrorCode::Other, "Something newer");
    assert_eq!(access.refusal(&other, Some(&within)), "Something newer");
}

#[test]
fn no_words_name_a_version_or_a_floor_and_none_leads_with_the_remote() {
    let access = limited(PostureCeiling::Routine);
    let mut words = PeerCapability::ALL
        .into_iter()
        .map(|capability| access.wanting(capability))
        .collect::<Vec<_>>();
    for barred in [Barred::Paused, Barred::SessionsNotAllowed] {
        words.push(barred.words("desk"));
        words.push(barred.over_a_transcript("desk"));
    }
    words.extend(
        access
            .past_ceiling(&ApprovalPosture::Unknown)
            .map(|past| past.words),
    );
    for words in words {
        let lowered = words.to_lowercase();
        assert!(
            !lowered.contains("version") && !lowered.contains("floor"),
            "{words}"
        );
        assert!(!words.starts_with("desk"), "{words}");
    }
}
