use std::path::PathBuf;

use shaman_protocol::{
    Outlook, SessionTimestamp,
    update::{
        ApplyJournal, ApplyPhase, ExternalManager, InstallKind, ManualGuidance, ManualReason,
        NewServer, ReleaseNotesResponse, ReleaseSummary, ReleaseTrack, RollbackNotice,
        UpdateEligibility, UpdateFailurePhase, UpdateSnapshot, UpdateState, VerificationSummary,
    },
};
use uuid::Uuid;

use super::*;

fn release(version: &str) -> ReleaseSummary {
    ReleaseSummary {
        version: version.to_owned(),
        tag: format!("v{version}"),
        published_at: None,
        release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/v{version}"),
    }
}

fn snapshot(state: UpdateState) -> UpdateSnapshot {
    UpdateSnapshot {
        current_version: "0.5.3".to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: InstallKind::Bare,
        install_path: PathBuf::from("shaman"),
        eligibility: UpdateEligibility::Eligible,
        snoozed_version: None,
        state,
        rollback_notice: None,
    }
}

fn ready(version: &str) -> UpdateState {
    UpdateState::Ready {
        release: release(version),
        staged_at: SessionTimestamp(0),
        checks: VerificationSummary {
            manifest_signature: true,
            archive_digest: true,
            code_signature: None,
            smoke_check: true,
        },
    }
}

fn manual(version: &str) -> UpdateState {
    UpdateState::Available {
        release: release(version),
        manual_only: Some(ManualGuidance {
            reason: ManualReason::ExternallyManaged,
            message: "Installed via Homebrew.".to_owned(),
            suggested_command: Some("brew upgrade".to_owned()),
            release_url: None,
        }),
    }
}

fn failed(user_initiated: bool) -> UpdateState {
    UpdateState::Failed {
        phase: UpdateFailurePhase::Check,
        message: "network".to_owned(),
        retry_at: None,
        release: None,
        user_initiated,
    }
}

fn heard(state: UpdateState) -> UpdateStanding {
    let mut standing = UpdateStanding::default();
    standing.hear(snapshot(state));
    standing
}

fn journal(phase: ApplyPhase) -> ApplyJournal {
    ApplyJournal {
        from_version: "0.5.3".to_owned(),
        target_version: "0.6.0".to_owned(),
        phase,
        install_kind: InstallKind::Bare,
        started_at: SessionTimestamp(0),
        replacements: Vec::new(),
        db_backup_path: None,
        target_identity: None,
        new_server: NewServer::NotStarted,
    }
}

fn rollback(id: u128) -> RollbackNotice {
    RollbackNotice {
        id: Uuid::from_u128(id),
        attempted_version: "0.6.0".to_owned(),
        restored_version: "0.5.3".to_owned(),
        reason: "health".to_owned(),
        log_path: PathBuf::from("update.log"),
    }
}

#[test]
fn the_indicator_says_each_standing_worth_telling_and_none_other() {
    assert_eq!(
        heard(ready("0.6.0")).indicator(),
        Some(UpdateIndicator::Ready {
            version: "0.6.0".to_owned()
        })
    );
    assert_eq!(
        heard(UpdateState::Available {
            release: release("0.6.0"),
            manual_only: None
        })
        .indicator(),
        Some(UpdateIndicator::Available {
            version: "0.6.0".to_owned()
        })
    );
    assert_eq!(
        heard(manual("0.6.0")).indicator(),
        Some(UpdateIndicator::ManualOnly {
            version: "0.6.0".to_owned()
        })
    );
    assert_eq!(
        heard(UpdateState::Downloading {
            release: release("0.6.0"),
            bytes_downloaded: 1,
            total_bytes: 3,
        })
        .indicator(),
        Some(UpdateIndicator::Downloading {
            version: "0.6.0".to_owned(),
            percent: 33
        })
    );
    assert_eq!(
        heard(UpdateState::Verifying {
            release: release("0.6.0")
        })
        .indicator(),
        Some(UpdateIndicator::Verifying {
            version: "0.6.0".to_owned()
        })
    );
    assert_eq!(
        heard(failed(true)).indicator(),
        Some(UpdateIndicator::Failed)
    );
    for quiet in [
        failed(false),
        UpdateState::Checking,
        UpdateState::UpToDate {
            checked_at: SessionTimestamp(0),
        },
        UpdateState::Idle {
            last_checked_at: None,
        },
        UpdateState::Applying {
            target_version: "0.6.0".to_owned(),
        },
    ] {
        assert_eq!(heard(quiet.clone()).indicator(), None, "{quiet:?}");
    }
    assert_eq!(UpdateStanding::default().indicator(), None);
}

#[test]
fn a_build_that_asks_nothing_of_the_network_shows_no_indicator() {
    for eligibility in [
        UpdateEligibility::DevBuild,
        UpdateEligibility::NonLastingPath,
    ] {
        let mut standing = UpdateStanding::default();
        standing.hear(UpdateSnapshot {
            eligibility,
            ..snapshot(ready("0.6.0"))
        });
        assert_eq!(standing.indicator(), None);
    }
    let mut managed = UpdateStanding::default();
    managed.hear(UpdateSnapshot {
        eligibility: UpdateEligibility::ExternallyManaged {
            manager: ExternalManager::Homebrew,
        },
        ..snapshot(manual("0.6.0"))
    });
    assert!(managed.indicator().is_some());
}

#[test]
fn a_snoozed_release_hides_the_indicator_until_a_newer_one() {
    let mut standing = UpdateStanding::default();
    standing.hear(UpdateSnapshot {
        snoozed_version: Some("0.6.0".to_owned()),
        ..snapshot(ready("0.6.0"))
    });
    assert!(standing.is_snoozed());
    assert_eq!(standing.indicator(), None);
    // `/update` still says what stands.
    assert_eq!(
        standing.command_description().as_deref(),
        Some("Review & install Shaman v0.6.0 (ready)")
    );

    standing.hear(UpdateSnapshot {
        snoozed_version: Some("0.6.0".to_owned()),
        ..snapshot(ready("0.6.1"))
    });
    assert!(!standing.is_snoozed());
    assert!(standing.indicator().is_some());
}

#[test]
fn update_describes_itself_as_the_updater_stands() {
    assert_eq!(
        heard(manual("0.6.0")).command_description().as_deref(),
        Some("Shaman v0.6.0 available (manual upgrade)")
    );
    assert_eq!(
        heard(UpdateState::Available {
            release: release("0.6.0"),
            manual_only: None
        })
        .command_description()
        .as_deref(),
        Some("Download & install Shaman v0.6.0")
    );
    assert_eq!(
        heard(failed(true)).command_description().as_deref(),
        Some("Update failed · view details or retry")
    );
    assert_eq!(heard(UpdateState::Checking).command_description(), None);
}

#[test]
fn a_rollback_is_claimed_once_and_raised_only_where_given() {
    let mut standing = UpdateStanding::default();
    let pushed = UpdateSnapshot {
        rollback_notice: Some(rollback(1)),
        ..snapshot(ready("0.6.0"))
    };
    standing.hear(pushed.clone());
    standing.hear(pushed.clone());
    assert_eq!(standing.take_rollback_claims(), vec![Uuid::from_u128(1)]);
    assert!(standing.take_rollback_claims().is_empty());
    standing.hear(pushed);
    assert!(
        standing.take_rollback_claims().is_empty(),
        "the same rollback pushed again is claimed no more"
    );
    assert_eq!(
        standing
            .rollback_claimed(Uuid::from_u128(1), true)
            .as_deref(),
        Some("Update to v0.6.0 failed and was rolled back to v0.5.3")
    );
    assert_eq!(standing.rollback_claimed(Uuid::from_u128(1), true), None);

    standing.hear(UpdateSnapshot {
        rollback_notice: Some(rollback(2)),
        ..snapshot(ready("0.6.0"))
    });
    assert_eq!(standing.take_rollback_claims(), vec![Uuid::from_u128(2)]);
    assert_eq!(
        standing.rollback_claimed(Uuid::from_u128(2), false),
        None,
        "a Notice given to another Client is raised by none here"
    );
}

#[test]
fn routine_availability_raises_nothing_to_claim() {
    let mut standing = heard(ready("0.6.0"));
    standing.hear(snapshot(manual("0.6.1")));
    assert!(standing.take_rollback_claims().is_empty());
}

#[test]
fn release_notes_are_read_once_for_the_release_in_view() {
    let mut standing = heard(ready("0.6.0"));
    assert_eq!(standing.wanted_release_notes().as_deref(), Some("0.6.0"));
    assert_eq!(standing.wanted_release_notes(), None);
    assert_eq!(
        standing.release_notes(),
        Some(&ReleaseNotesReading::Reading)
    );
    let notes = ReleaseNotesResponse {
        entries: Vec::new(),
        release_url: release("0.6.0").release_url,
        compare_url: "https://github.com/jake-tucker/shaman/compare/v0.5.3...v0.6.0".to_owned(),
        truncated: false,
    };
    standing.hear_release_notes("0.5.9", Ok(notes.clone()));
    assert_eq!(
        standing.release_notes(),
        Some(&ReleaseNotesReading::Reading)
    );
    standing.hear_release_notes("0.6.0", Ok(notes.clone()));
    assert_eq!(
        standing.release_notes(),
        Some(&ReleaseNotesReading::Read(notes))
    );
    // A newer release wants its own.
    standing.hear(snapshot(ready("0.6.1")));
    assert_eq!(standing.release_notes(), None);
    assert_eq!(standing.wanted_release_notes().as_deref(), Some("0.6.1"));
}

#[test]
fn an_apply_asked_for_steps_through_the_helpers_journal() {
    let mut standing = heard(ready("0.6.0"));
    standing.apply_asked();
    let apply = standing.apply().unwrap();
    assert!(apply.initiated);
    assert_eq!(apply.step, ApplyStep::Stopping);
    // A snapshot older than the asking ends nothing.
    standing.hear(snapshot(ready("0.6.0")));
    assert!(standing.apply().is_some());
    standing.apply_answered(None);
    standing.hear(snapshot(UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }));
    standing.hear_journal(Some(&journal(ApplyPhase::Snapshotting)));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Snapshotting);
    standing.hear_journal(Some(&journal(ApplyPhase::Starting)));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Starting);
    // A phase never steps back, and one unknown leaves the step alone.
    standing.hear_journal(Some(&journal(ApplyPhase::Stopping)));
    standing.hear_journal(Some(&journal(ApplyPhase::Unknown)));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Starting);
    standing.hear_journal(Some(&journal(ApplyPhase::RollingBack)));
    assert!(standing.apply().unwrap().rolling_back);
    standing.hear_journal(None);
    assert!(standing.apply().is_some());
}

#[test]
fn a_refused_apply_ends_its_watch_with_why() {
    let mut standing = heard(ready("0.6.0"));
    standing.apply_asked();
    standing.apply_answered(Some("An update is already being applied".to_owned()));
    assert!(standing.apply().is_none());
    assert_eq!(
        standing.refusal(),
        Some("An update is already being applied")
    );
}

#[test]
fn a_server_answering_as_another_build_hands_over_and_as_the_same_ends_the_watch() {
    let mut initiating = heard(ready("0.6.0"));
    assert_eq!(initiating.hear_connected("v1", false), None);
    initiating.apply_asked();
    initiating.apply_answered(None);
    assert_eq!(
        initiating.hear_connected("v2", true),
        Some(UpdateHandoff { initiated: true })
    );

    let mut peer = UpdateStanding::default();
    peer.hear_connected("v1", false);
    peer.hear(snapshot(UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }));
    assert!(!peer.apply().unwrap().initiated);
    assert_eq!(
        peer.hear_connected("v2", true),
        Some(UpdateHandoff { initiated: false })
    );

    let mut unwatched = UpdateStanding::default();
    unwatched.hear_connected("v1", false);
    assert_eq!(
        unwatched.hear_connected("v2", true),
        None,
        "another build with no apply watched is none of this Client's update"
    );

    let mut rolled_back = UpdateStanding::default();
    rolled_back.hear_connected("v1", false);
    rolled_back.hear(snapshot(UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }));
    // The same instance answering again, its stream cut, ends nothing.
    assert_eq!(rolled_back.hear_connected("v1", false), None);
    assert!(rolled_back.apply().is_some());
    assert_eq!(rolled_back.hear_connected("v1", true), None);
    assert!(rolled_back.apply().is_none());
}

#[test]
fn a_watched_apply_the_server_says_is_over_is_let_go_of() {
    let mut standing = UpdateStanding::default();
    standing.hear(snapshot(UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }));
    assert!(standing.apply().is_some());
    standing.hear(snapshot(UpdateState::Failed {
        phase: UpdateFailurePhase::Apply,
        message: "the helper never began".to_owned(),
        retry_at: None,
        release: Some(release("0.6.0")),
        user_initiated: true,
    }));
    assert!(standing.apply().is_none());
}

#[test]
fn the_confirmation_speaks_of_this_machine_alone() {
    assert_eq!(
        scope_sentence(&Outlook::Local),
        "This updates and restarts Shaman on this machine. Every session is kept."
    );
    assert_eq!(
        scope_sentence(&Outlook::Remote("studio".to_owned())),
        "This updates and restarts Shaman on this machine. Sessions on studio aren't affected."
    );
    assert_eq!(
        working_sentence(0),
        "No sessions on this machine are working right now."
    );
    assert_eq!(
        working_sentence(1),
        "1 session on this machine has a working turn and will be interrupted."
    );
    assert_eq!(
        working_sentence(2),
        "2 sessions on this machine have a working turn and will be interrupted."
    );
}

#[test]
fn local_work_is_read_afresh_after_a_reconnect() {
    let mut standing = UpdateStanding::default();
    standing.read_local_work();
    standing.hear_local_work(Some(vec!["Refactor".to_owned()]));
    assert_eq!(
        standing.local_work(),
        &LocalWork::Read(vec!["Refactor".to_owned()])
    );
    standing.hear_connected("v1", false);
    assert_eq!(standing.local_work(), &LocalWork::Unread);
}

#[test]
fn release_notes_read_as_tagged_items() {
    let items = release_note_items(
        "### Features\n\n- Automated updates\n- Usage metrics\n\n### Bug Fixes\n* Keep the aside steady\n\n### Performance\n- Faster\nA closing line.",
    );
    let tagged: Vec<(Option<&str>, &str)> = items
        .iter()
        .map(|item| (item.tag.as_deref(), item.text.as_str()))
        .collect();
    assert_eq!(
        tagged,
        [
            (Some("Added"), "Automated updates"),
            (Some("Added"), "Usage metrics"),
            (Some("Fixed"), "Keep the aside steady"),
            (Some("Performance"), "Faster"),
            (None, "A closing line."),
        ]
    );
}
