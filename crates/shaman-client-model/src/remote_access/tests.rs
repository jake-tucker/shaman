use shaman_protocol::{
    AgentSelection, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
    ModelAvailability, ModelDescriptor, ModelDetails, ModelId, ModelOptionDescriptor,
    ModelOptionId, ModelOptionKind, ModelOptionRole, ModelOptionSelection, ModelOptionValue,
    PeerCapability, PeerGrant, PeerGrantPreset, PeerRefusal, PostureCeiling, ProviderId,
    SessionError, SessionErrorCode,
};

use super::{Barred, RemoteAccess, capped_posture_words, subagent_capped_tooltip};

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
    let unlimited = RemoteAccess::new("desk", None);
    let full = desk(PeerGrantPreset::Full.grant());
    for (access, allows_network_read) in [(&unlimited, false), (&full, true)] {
        assert_eq!(access.tag(), None);
        assert_eq!(access.barred(), None);
        assert_eq!(access.ceiling(), None);
        assert_eq!(access.why_modes_not_allowed(), None);
        for capability in PeerCapability::ALL {
            if capability == PeerCapability::NetworkRead && !allows_network_read {
                assert_eq!(
                    access.why_not_allowed(capability).as_deref(),
                    Some("Reading network observations is not allowed on desk"),
                    "missing grant never implicitly allows network:read"
                );
            } else {
                assert_eq!(access.why_not_allowed(capability), None, "{capability:?}");
            }
        }
        let unbounded = claude(ClaudePermissionMode::BypassPermissions);
        assert_eq!(access.why_posture_not_allowed(&unbounded), None);
        assert_eq!(access.above_ceiling(&unbounded), None);
    }
    assert_eq!(unlimited.summary(), None);
    assert!(!unlimited.reads_network());
    assert_eq!(full.summary().as_deref(), Some("Full"));
    assert!(full.reads_network());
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
    assert_eq!(reading.why_not_allowed(SessionsRead), None);
    assert_eq!(
        reading.why_not_allowed(SessionsOperate).as_deref(),
        Some("Read-only access on desk — ask its owner to allow operating sessions")
    );
    assert_eq!(
        reading.why_not_allowed(FilesystemRead).as_deref(),
        Some("Directory browsing is not allowed on desk")
    );
    assert_eq!(
        reading.why_not_allowed(UsageRead).as_deref(),
        Some("Usage metrics are not allowed on desk")
    );

    let paused = holding(&[], PostureCeiling::Ask);
    assert_eq!(paused.barred(), Some(Barred::Paused));
    for capability in PeerCapability::ALL {
        assert_eq!(
            paused.why_not_allowed(capability).as_deref(),
            Some("Access to desk is paused. Its owner can resume it there."),
            "a paused Remote allows nothing, whatever is asked"
        );
    }
    let unread = holding(&[UsageRead], PostureCeiling::Ask);
    assert_eq!(unread.barred(), Some(Barred::SessionsNotAllowed));
    assert_eq!(
        unread.why_not_allowed(SessionsOperate),
        unread.why_not_allowed(SessionsRead),
        "not read-only, where nothing is read"
    );
    // Operating Sessions that may not be read is no working with them.
    let unseen = holding(&[SessionsOperate], PostureCeiling::Routine);
    assert_eq!(unseen.why_not_allowed(SessionsOperate), None);
    assert_eq!(
        unseen.why_not_operated().as_deref(),
        Some("Reading sessions is not allowed on desk. Its owner can allow it there.")
    );
    assert_eq!(
        reading.why_not_operated(),
        reading.why_not_allowed(SessionsOperate)
    );
    assert_eq!(limited(PostureCeiling::Ask).why_not_operated(), None);
    assert_eq!(Barred::Paused.tag(), "paused");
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
        routine.why_posture_not_allowed(&claude(ClaudePermissionMode::AcceptEdits)),
        None
    );
    assert_eq!(
        routine
            .why_posture_not_allowed(&claude(ClaudePermissionMode::BypassPermissions))
            .as_deref(),
        Some("Capped at routine by desk")
    );
    assert_eq!(
        limited(PostureCeiling::Contained)
            .why_posture_not_allowed(&ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::Untrusted,
                sandbox_mode: CodexSandboxMode::DangerFullAccess,
            })
            .as_deref(),
        Some("Capped at contained by desk"),
        "no sandbox takes unrestricted, however much is asked first"
    );
    assert_eq!(
        limited(PostureCeiling::Unknown)
            .why_posture_not_allowed(&claude(ClaudePermissionMode::AcceptEdits))
            .as_deref(),
        Some("Update Shaman here to read this remote's posture limit"),
        "one this build does not know allows only asking"
    );
    assert_eq!(
        routine.why_modes_not_allowed().as_deref(),
        Some("Requires unrestricted access on desk")
    );
    assert_eq!(
        subagent_capped_tooltip("desk"),
        "Capped by desk's posture limit"
    );
}

#[test]
fn a_session_past_the_ceiling_is_brought_down_to_it_in_one_step() {
    let past = limited(PostureCeiling::Routine)
        .above_ceiling(&claude(ClaudePermissionMode::BypassPermissions))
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
        .above_ceiling(&claude(ClaudePermissionMode::AcceptEdits))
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
        .above_ceiling(&ApprovalPosture::Unknown)
        .expect("what cannot be read is past any limit");
    assert_eq!(unreadable.lower, None, "there is nothing to lower it to");
    assert!(!unreadable.words.contains("Lower it"));
}

/// `error` as a stream or an act hands back a refusal of what this side may
/// not do.
fn refused(error: &SessionError) -> PeerRefusal {
    error.peer_refusal().expect("a refusal of this side")
}

#[test]
fn a_refusal_is_said_as_it_would_have_been_before_asking() {
    // What it last said was wider than what it refuses by now.
    let access = desk(PeerGrantPreset::Full.grant());
    let wanting = |capability| {
        access.refusal(
            &refused(&SessionError::capability_required(capability)),
            None,
        )
    };
    assert_eq!(
        wanting(PeerCapability::SessionsOperate),
        "Read-only access on desk — ask its owner to allow operating sessions"
    );
    assert_eq!(
        wanting(PeerCapability::FilesystemRead),
        "Directory browsing is not allowed on desk"
    );

    let above = claude(ClaudePermissionMode::BypassPermissions);
    let exceeded = refused(&SessionError::posture_ceiling_exceeded(
        PostureCeiling::Routine,
        "above it",
    ));
    assert_eq!(
        access.refusal(&exceeded, Some(&above)),
        limited(PostureCeiling::Routine)
            .above_ceiling(&above)
            .unwrap()
            .words
    );
}

#[test]
fn a_refusal_only_the_server_can_explain_is_said_in_its_own_words() {
    let access = limited(PostureCeiling::Routine);
    let within = claude(ClaudePermissionMode::AcceptEdits);
    let under_way = refused(&SessionError::posture_ceiling_exceeded(
        PostureCeiling::Routine,
        "This session is still working under an approval posture above the `routine` limit.",
    ));
    assert_eq!(
        access.refusal(&under_way, Some(&within)),
        under_way.message,
        "lowered already, its work under way is what is above the limit"
    );
    assert_eq!(access.refusal(&under_way, None), under_way.message);

    let mut newer = refused(&SessionError::new(
        SessionErrorCode::PeerCapabilityRequired,
        "No terminals",
    ));
    assert_eq!(
        access.refusal(&newer, None),
        "No terminals",
        "a capability this build does not know"
    );
    newer.required = Some(PeerCapability::Unknown);
    assert_eq!(access.refusal(&newer, None), "No terminals");

    let mut unknown_limit = under_way.clone();
    unknown_limit.posture_ceiling = Some(PostureCeiling::Unknown);
    let above = claude(ClaudePermissionMode::BypassPermissions);
    assert_eq!(
        access.refusal(&unknown_limit, Some(&above)),
        unknown_limit.message
    );
}

#[test]
fn a_landing_says_the_posture_a_session_begun_with_none_chosen_runs_under() {
    let everything = claude(ClaudePermissionMode::BypassPermissions);
    let edits = claude(ClaudePermissionMode::AcceptEdits);
    let held = limited(PostureCeiling::Routine).landing_posture(&everything);
    assert_eq!((held.posture, held.capped), (edits.clone(), true));
    assert_eq!(held.words, capped_posture_words(&edits));
    assert!(held.words.ends_with(" (capped)"), "{}", held.words);

    for access in [
        limited(PostureCeiling::Unrestricted),
        RemoteAccess::unnamed(None),
    ] {
        let free = access.landing_posture(&everything);
        assert_eq!((free.posture, free.capped), (everything.clone(), false));
        assert_eq!(
            free.words,
            crate::model_picker::posture_plain_words(&everything)
        );
    }
    let within = limited(PostureCeiling::Routine).landing_posture(&edits);
    assert!(!within.capped && !within.words.contains("capped"));
    assert!(
        !limited(PostureCeiling::Routine)
            .landing_posture(&ApprovalPosture::Unknown)
            .capped,
        "one this build cannot read is not said to have been lowered"
    );
}

#[test]
fn whether_something_is_allowed_is_the_same_asked_of_the_grant_alone() {
    use PeerCapability::{SessionsOperate, SessionsRead, UsageRead};
    for (capabilities, reads, operates) in [
        (&[][..], false, false),
        (&[UsageRead][..], false, false),
        (&[SessionsOperate][..], false, false),
        (&[SessionsRead][..], true, false),
        (&[SessionsRead, SessionsOperate][..], true, true),
    ] {
        let grant = PeerGrant::new(capabilities.iter().copied(), PostureCeiling::Ask);
        assert_eq!((grant.reads(), grant.operates()), (reads, operates));
        let access = desk(grant);
        assert_eq!((access.reads(), access.operates()), (reads, operates));
        assert_eq!(access.barred().is_none(), reads);
        assert_eq!(access.why_unreadable().is_none(), reads);
        assert_eq!(access.why_stale().is_none(), reads);
        assert_eq!(access.why_not_operated().is_none(), operates);
    }
    let older = RemoteAccess::unnamed(None);
    assert!(older.reads() && older.operates());
}

#[test]
fn no_words_name_a_version_or_a_floor_and_none_leads_with_the_remote() {
    let access = limited(PostureCeiling::Routine);
    let mut words = PeerCapability::ALL
        .into_iter()
        .map(|capability| access.denial(capability))
        .collect::<Vec<_>>();
    for barred in [
        holding(&[], PostureCeiling::Ask),
        holding(&[PeerCapability::UsageRead], PostureCeiling::Ask),
    ] {
        words.extend(barred.why_unreadable());
        words.extend(barred.why_stale());
    }
    words.extend(
        access
            .above_ceiling(&ApprovalPosture::Unknown)
            .map(|above| above.words),
    );
    assert_eq!(words.len(), PeerCapability::ALL.len() + 5);
    for words in words {
        let lowered = words.to_lowercase();
        assert!(
            !lowered.contains("version") && !lowered.contains("floor"),
            "{words}"
        );
        assert!(!words.starts_with("desk"), "{words}");
    }
}

#[test]
fn a_client_that_names_no_remote_says_the_server() {
    let paused = RemoteAccess::unnamed(Some(PeerGrant::new([], PostureCeiling::Ask)));
    assert_eq!(
        paused.why_unreadable().as_deref(),
        Some("Access to the server is paused. Its owner can resume it there.")
    );
}

#[test]
fn a_selection_is_asked_for_without_its_modes_where_none_may_be_chosen() {
    let option = |id: &str, role| ModelOptionDescriptor {
        id: ModelOptionId::new(id),
        label: id.to_owned(),
        description: None,
        role,
        kind: ModelOptionKind::Toggle { default: false },
    };
    let model = ModelDescriptor {
        provider: ProviderId::new("gemini"),
        id: ModelId::new("pro"),
        display_name: "Gemini 3 Pro".to_owned(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        // Told by its role, whatever its Provider calls it.
        options: vec![
            option("plan", ModelOptionRole::Mode),
            option("sandbox", ModelOptionRole::Other),
        ],
        details: ModelDetails::default(),
    };
    let chosen = |options: &[&str]| AgentSelection {
        provider: model.provider.clone(),
        model: model.id.clone(),
        options: options
            .iter()
            .map(|id| ModelOptionSelection {
                id: ModelOptionId::new(*id),
                value: ModelOptionValue::Toggle { enabled: true },
            })
            .collect(),
    };
    let both = chosen(&["plan", "sandbox"]);

    let routine = limited(PostureCeiling::Routine);
    assert_eq!(
        routine.why_option_not_allowed(&model.options[0]),
        routine.why_modes_not_allowed()
    );
    assert_eq!(routine.why_option_not_allowed(&model.options[1]), None);
    assert_eq!(
        routine.without_refused_modes(both.clone(), &model),
        chosen(&["sandbox"])
    );
    for access in [
        RemoteAccess::new("desk", None),
        desk(PeerGrantPreset::Full.grant()),
    ] {
        assert_eq!(access.why_option_not_allowed(&model.options[0]), None);
        assert_eq!(access.without_refused_modes(both.clone(), &model), both);
    }
}
