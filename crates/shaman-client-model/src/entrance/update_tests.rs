//! How this machine's Server's updater stands, through the model's one
//! entrance: taken from its `update_status` event, an apply watched through the Server going and another
//! answering, and a rollback's Notice raised only once the Server gives it.

use std::path::PathBuf;

use shaman_protocol::{
    Health, LifecycleState, PROTOCOL_VERSION, ServerIdentity, SessionId,
    update::{
        InstallKind, ReleaseTrack, RollbackNotice, UpdateEligibility, UpdateSnapshot, UpdateState,
    },
};

use crate::{
    events::ManagedEvent,
    fixtures::{lose_own_server, model, own_lifecycle},
    notice::NoticeKind,
    update::{ApplyOrigin, UpdateAnswer, UpdateAsk, UpdateHandoff, UpdateHeard},
};

fn answers_as(model: &mut crate::client::ClientModel, build: &str) -> super::Applied {
    own_lifecycle(
        model,
        ManagedEvent::Connected(Health::new(
            ServerIdentity {
                instance_id: SessionId::new().as_uuid(),
                pid: 1,
                protocol_version: PROTOCOL_VERSION,
                build_identity: build.to_owned(),
            },
            LifecycleState::Ready,
        )),
    )
}

fn status(state: UpdateState, rollback_notice: Option<RollbackNotice>) -> ManagedEvent {
    ManagedEvent::UpdateStatus(Box::new(UpdateSnapshot {
        current_version: "0.5.3".to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: InstallKind::Bare,
        install_path: PathBuf::from("shaman"),
        eligibility: UpdateEligibility::Eligible,
        snoozed_version: None,
        state,
        rollback_notice,
    }))
}

fn applying() -> UpdateState {
    UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }
}

#[test]
fn an_apply_heard_hands_over_to_the_new_build_without_a_restart_notice() {
    let mut model = model();
    answers_as(&mut model, "v1");
    own_lifecycle(&mut model, status(applying(), None));
    assert!(model.update().apply().is_some());

    lose_own_server(&mut model);
    let applied = answers_as(&mut model, "v2");
    assert_eq!(
        applied.update_handoff,
        Some(UpdateHandoff {
            origin: ApplyOrigin::Heard,
            install_kind: InstallKind::Bare,
        })
    );
    assert!(
        model.notices().showing().is_none(),
        "the restart an apply makes is no news"
    );
}

#[test]
fn a_rolled_back_apply_raises_its_notice_once_given_and_never_the_restart() {
    let mut model = model();
    answers_as(&mut model, "v1");
    own_lifecycle(&mut model, status(applying(), None));
    lose_own_server(&mut model);
    let applied = answers_as(&mut model, "v1");
    assert_eq!(applied.update_handoff, None);
    assert!(model.update().apply().is_none());
    assert!(model.notices().showing().is_none());

    let notice = RollbackNotice {
        id: uuid::Uuid::from_u128(7),
        attempted_version: "0.6.0".to_owned(),
        restored_version: "0.5.3".to_owned(),
        reason: "the new version never became ready".to_owned(),
        log_path: PathBuf::from("update.log"),
    };
    own_lifecycle(
        &mut model,
        status(
            UpdateState::Idle {
                last_checked_at: None,
            },
            Some(notice),
        ),
    );
    assert!(
        model
            .update_mut()
            .take_asks(true)
            .contains(&UpdateAsk::ClaimRollback(uuid::Uuid::from_u128(7)))
    );
    assert!(matches!(
        model.hear_update_answer(UpdateAnswer::RollbackClaimed {
            notice: uuid::Uuid::from_u128(7),
            claimed: true,
        }),
        UpdateHeard::RolledBack(_)
    ));
    let showing = model.notices().showing().expect("the rollback is told");
    assert_eq!(showing.kind, NoticeKind::UpdateRolledBack);
    assert_eq!(
        showing.log.as_deref(),
        Some(std::path::Path::new("update.log")),
        "it points at the helper's log"
    );
}
