//! What frames a Session its Remote limits this phone on: the quiet tag, the
//! line in its composer's place, the acts it offers no longer, the banner that
//! lowers it, and a Subagent held to less than its spawner.

use shaman_client_model::{model_picker::posture_plain_words, remote_access::RemoteAccess};
use shaman_protocol::{
    ApprovalId, ApprovalPosture, ApprovalPostureApplication, ClaudePermissionMode, PeerCapability,
    PeerGrant, PeerGrantPreset, PostureCeiling, SessionApprovalPosture, SessionId,
};

use super::{
    tests::{approving, listed, prompt, snapshot, working},
    *,
};

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

/// `snapshot`, running under `mode`.
fn under(mut snapshot: SessionSnapshot, mode: ClaudePermissionMode) -> SessionSnapshot {
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: claude(mode),
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    snapshot
}

fn framed(grant: PeerGrant, snapshot: Option<&SessionSnapshot>, cut: Option<Cut>) -> SessionFrame {
    framed_in(grant, snapshot, cut, &InTree::default())
}

fn framed_in(
    grant: PeerGrant,
    snapshot: Option<&SessionSnapshot>,
    cut: Option<Cut>,
    tree: &InTree,
) -> SessionFrame {
    frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&Listed {
            access: RemoteAccess::new("desk", Some(grant)),
            ..listed(Some("desk"))
        }),
        snapshot,
        None,
        &Local::default(),
        cut,
        tree,
    )
}

const READ_ONLY: &str = "Read-only access on desk — ask its owner to allow operating sessions";

#[test]
fn a_session_that_may_only_be_read_offers_no_act_and_shows_what_waits_without_presenting_it() {
    let mut approving = approving(ApprovalId::new());
    approving.prompts = vec![prompt("Then tidy the docs", PromptDelivery::Queue, 1)];
    let frame = framed(PeerGrantPreset::Observe.grant(), Some(&approving), None);
    assert_eq!(frame.tags, ["read-only"]);
    assert_eq!(frame.composer, None);
    assert_eq!(frame.withheld.as_deref(), Some(READ_ONLY));
    assert_eq!(frame.intervention, None, "nothing presents itself");
    let bar = frame.bar.expect("what waits is still said");
    assert_eq!(
        (bar.kind, bar.words.as_str(), bar.stop, bar.review),
        (BarKind::Waiting, "Approval waiting", None, None)
    );
    assert_eq!(frame.waiting.len(), 1, "and what was half given is kept");
    let [queued] = frame.queued.as_slice() else {
        panic!("one queued: {:?}", frame.queued);
    };
    assert_eq!((&queued.steer_now, &queued.cancel), (&None, &None));

    let mut monitoring = snapshot();
    monitoring.session.monitoring_since = Some(SessionTimestamp(30_000));
    let frame = framed(PeerGrantPreset::Observe.grant(), Some(&monitoring), None);
    assert_eq!(
        frame.bar.map(|bar| bar.stop),
        Some(None),
        "its Watches are not stopped either"
    );
}

#[test]
fn what_waits_in_a_subagent_still_leads_there_where_it_may_only_be_read() {
    let mut above = working();
    let explorer = SessionId::new();
    above.subagent_interventions = vec![shaman_protocol::SubagentInterventions {
        session_id: explorer,
        via_session_id: explorer,
        revision: shaman_protocol::SessionRevision(3),
        pending_questionnaires: Vec::new(),
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![ApprovalId::new()],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }];
    let review = framed(PeerGrantPreset::Observe.grant(), Some(&above), None)
        .bar
        .and_then(|bar| bar.review)
        .expect("it may be read there");
    assert_eq!(
        review.opens,
        ReviewOpens::Session {
            session: format!("desk-key/{explorer}")
        }
    );
}

#[test]
fn a_session_read_no_more_stands_as_it_was_read_and_says_so() {
    let paused = PeerGrant::new([], PostureCeiling::Ask);
    let frame = framed(paused.clone(), Some(&working()), None);
    assert_eq!(frame.tags, ["paused"]);
    assert_eq!(frame.composer, None);
    assert_eq!(
        frame.withheld.as_deref(),
        Some("Access to desk is paused, so this session is no longer kept up to date here")
    );
    assert_eq!(frame.bar.map(|bar| bar.stop), Some(None));

    let unread = framed(paused.clone(), None, None);
    assert_eq!(
        unread.withheld, None,
        "where its conversation would be says why"
    );

    let mut subagent = working();
    subagent.session.parent = Some(SessionId::new());
    assert!(
        framed(paused, Some(&subagent), None).withheld.is_some(),
        "a Subagent's Transcript says so too"
    );
    let read_only = framed(PeerGrantPreset::Observe.grant(), Some(&subagent), None);
    assert_eq!(
        read_only.withheld, None,
        "it took no Prompt in any case, so there is no composer to stand in for"
    );
}

#[test]
fn what_keeps_a_read_only_session_apart_is_said_in_its_composers_place() {
    let frame = framed(
        PeerGrantPreset::Observe.grant(),
        Some(&snapshot()),
        Some(Cut::Unreachable),
    );
    assert_eq!(frame.composer, None);
    assert_eq!(
        frame.withheld.as_deref(),
        Some("desk is unreachable. Nothing sent goes anywhere until it answers.")
    );
}

#[test]
fn a_session_past_the_ceiling_takes_no_prompt_until_lowered_and_does_the_rest() {
    let mut above = under(
        approving(ApprovalId::new()),
        ClaudePermissionMode::BypassPermissions,
    );
    above.prompts = vec![prompt("Then tidy the docs", PromptDelivery::Queue, 1)];
    let frame = framed(PeerGrantPreset::Operate.grant(), Some(&above), None);
    assert_eq!(frame.tags, ["routine limit"]);
    assert_eq!(frame.withheld, None);
    let composer = frame.composer.expect("its draft stands");
    assert!(!composer.can_send);
    let banner = composer.above_ceiling.expect("it says why");
    assert_eq!(
        banner.words,
        format!(
            "This session's approval posture ({}) exceeds your routine limit on desk. Lower it \
             to send prompts.",
            posture_plain_words(&claude(ClaudePermissionMode::BypassPermissions))
        )
    );
    assert_eq!(
        banner.lower,
        Some(format!(
            "Lower this session to {}",
            posture_plain_words(&claude(ClaudePermissionMode::AcceptEdits))
        ))
    );
    assert!(frame.intervention.is_some(), "it may still be answered");
    assert_eq!(
        frame.bar.and_then(|bar| bar.stop).as_deref(),
        Some("Stop"),
        "and stopped"
    );
    assert_eq!(frame.queued[0].steer_now, None, "a steer is work past it");
    assert_eq!(frame.queued[0].cancel.as_deref(), Some("Cancel"));

    let within = under(snapshot(), ClaudePermissionMode::AcceptEdits);
    let composer = framed(PeerGrantPreset::Operate.grant(), Some(&within), None)
        .composer
        .expect("a composer");
    assert!(composer.can_send);
    assert_eq!(composer.above_ceiling, None);
}

#[test]
fn a_limit_this_build_does_not_know_holds_a_session_to_asking() {
    let grant = || {
        PeerGrant::new(
            PeerGrantPreset::Operate.capabilities().iter().copied(),
            PostureCeiling::Unknown,
        )
    };
    let edits = under(snapshot(), ClaudePermissionMode::AcceptEdits);
    let frame = framed(grant(), Some(&edits), None);
    assert_eq!(frame.tags, ["unknown limit"]);
    let composer = frame.composer.expect("its draft stands");
    assert!(!composer.can_send);
    let asking = claude(ClaudePermissionMode::Default);
    let banner = composer.above_ceiling.expect("it says why");
    assert!(
        banner.words.contains("may exceed your limit on desk"),
        "{}",
        banner.words
    );
    assert_eq!(
        banner.lower,
        Some(format!(
            "Lower this session to {}",
            posture_plain_words(&asking)
        ))
    );
    // What the act the banner offers sets it to.
    let listed = Listed {
        access: RemoteAccess::new("desk", Some(grant())),
        ..listed(Some("desk"))
    };
    let lower = above_ceiling(&listed, Some(&edits)).and_then(|above| above.lower);
    assert_eq!(lower.map(|lower| lower.posture), Some(asking));

    let asks = under(snapshot(), ClaudePermissionMode::Default);
    assert!(can_send(&framed(grant(), Some(&asks), None)));
}

fn can_send(frame: &SessionFrame) -> bool {
    frame
        .composer
        .as_ref()
        .is_some_and(|composer| composer.can_send)
}

#[test]
fn only_a_subagent_held_to_less_than_its_spawner_says_its_posture() {
    let mut subagent = under(working(), ClaudePermissionMode::AcceptEdits);
    subagent.session.parent = Some(SessionId::new());
    let tree = InTree {
        subagent: true,
        named: Some("Explorer · Fable 5.2".to_owned()),
        ..InTree::default()
    };
    let framed = |grant: PeerGrant, subagent: &SessionSnapshot| {
        framed_in(grant, Some(subagent), None, &tree)
    };
    let full = framed(PeerGrantPreset::Full.grant(), &subagent);
    assert_eq!(full.place, "Explorer · Fable 5.2");
    assert!(full.tags.is_empty());

    if let Some(posture) = &mut subagent.session.approval_posture {
        posture.clamped = true;
    }
    let capped = format!(
        "{} (capped)",
        posture_plain_words(&claude(ClaudePermissionMode::AcceptEdits))
    );
    assert_eq!(
        framed(PeerGrantPreset::Full.grant(), &subagent).tags,
        [capped.as_str()]
    );
    assert_eq!(
        framed(PeerGrantPreset::Observe.grant(), &subagent).tags,
        [capped.as_str(), "read-only"],
        "beside what the phone itself is held to there"
    );
}

#[test]
fn a_session_begun_where_none_may_be_offers_nothing_to_write_instead_nor_to_try() {
    let mut provisional = Provisional::new(
        SessionId::new(),
        std::path::PathBuf::from("shaman"),
        "Draw the invite".to_owned(),
        "shaman".to_owned(),
    );
    provisional.progress = Progress::Forbidden(READ_ONLY.to_owned());
    let items = provisional_items(&provisional);
    assert_eq!(
        items[1].kind,
        ItemKind::Refused {
            words: format!("Could not create session: {READ_ONLY}"),
            may_have_begun: false,
            try_again: None,
        }
    );
    let frame = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&Listed {
            access: RemoteAccess::new("desk", Some(PeerGrantPreset::Observe.grant())),
            ..listed(Some("desk"))
        }),
        None,
        None,
        &Local {
            provisional: Some(provisional),
            ..Local::default()
        },
        None,
        &InTree::default(),
    );
    assert_eq!(frame.composer, None);
    assert_eq!(frame.withheld.as_deref(), Some(READ_ONLY));
}

#[test]
fn a_remote_that_limits_nothing_frames_a_session_as_one_that_says_nothing_does() {
    let above = under(working(), ClaudePermissionMode::BypassPermissions);
    for grant in [
        PeerGrantPreset::Full.grant(),
        PeerGrant::new(PeerCapability::ALL, PostureCeiling::Unrestricted),
    ] {
        let frame = framed(grant, Some(&above), None);
        assert!(frame.tags.is_empty() && frame.withheld.is_none());
        assert!(frame.composer.is_some_and(|composer| composer.can_send));
    }
}

#[test]
fn a_workflow_watch_can_be_stopped_without_permission_to_start_one() {
    let top = working();
    let controls = |grant| framed(grant, Some(&top), None).watch_controls;
    let observe = controls(PeerGrantPreset::Observe.grant()).expect("may inspect");
    assert!(!observe.can_stop && observe.start.is_none());
    let operate = PeerGrant::new(
        PeerCapability::ALL
            .into_iter()
            .filter(|c| *c != PeerCapability::ForgeRead),
        PostureCeiling::Unrestricted,
    );
    let stop_only = controls(operate).expect("may inspect");
    assert!(stop_only.can_stop && stop_only.start.is_none());
    let full = controls(PeerGrantPreset::Full.grant()).expect("may inspect");
    assert!(full.can_stop);
    let start = full.start.expect("may watch a workflow run");
    assert_eq!(start.heading, "Watch a workflow run");
    assert_eq!(start.placeholder, "GitHub Actions run URL");
    let beneath = InTree {
        subagent: true,
        ..InTree::default()
    };
    assert!(
        framed_in(PeerGrantPreset::Full.grant(), Some(&top), None, &beneath)
            .watch_controls
            .is_none()
    );
}

#[test]
fn frame_reports_server_reachability_and_session_readability_for_every_session_shape() {
    let top = working();
    let paused = framed(PeerGrant::new([], PostureCeiling::Ask), Some(&top), None);
    assert!(paused.server_reachable);
    assert!(!paused.sessions_readable);

    let read_only = framed(PeerGrantPreset::Observe.grant(), Some(&top), None);
    assert!(read_only.server_reachable);
    assert!(read_only.sessions_readable);
    assert!(read_only.withheld.is_some());

    let read_only_cut = framed(
        PeerGrantPreset::Observe.grant(),
        Some(&top),
        Some(Cut::Unreachable),
    );
    assert!(!read_only_cut.server_reachable);
    assert!(read_only_cut.sessions_readable);

    let beneath = InTree {
        subagent: true,
        ..InTree::default()
    };
    let subagent_cut = framed_in(
        PeerGrantPreset::Full.grant(),
        Some(&top),
        Some(Cut::Unreachable),
        &beneath,
    );
    assert!(subagent_cut.composer.is_none());
    assert!(!subagent_cut.server_reachable);
    assert!(subagent_cut.sessions_readable);

    let subagent_back = framed_in(PeerGrantPreset::Full.grant(), Some(&top), None, &beneath);
    assert!(subagent_back.composer.is_none());
    assert!(subagent_back.server_reachable);
    assert!(subagent_back.sessions_readable);
}
