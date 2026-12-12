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
        manual: None,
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
        db_existed: None,
        rollback_notice: None,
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

fn claims(standing: &mut UpdateStanding) -> Vec<Uuid> {
    standing
        .take_asks(true)
        .into_iter()
        .filter_map(|ask| match ask {
            UpdateAsk::ClaimRollback(notice) => Some(notice),
            _ => None,
        })
        .collect()
}

fn claimed(standing: &mut UpdateStanding, notice: u128, claimed: bool) -> UpdateHeard {
    standing.hear_answer(UpdateAnswer::RollbackClaimed {
        notice: Uuid::from_u128(notice),
        claimed,
    })
}

fn journal_read(phase: Option<ApplyPhase>, helper_running: bool) -> UpdateAnswer {
    UpdateAnswer::Journal(Box::new(JournalReading {
        journal: phase.map(journal),
        helper_running,
    }))
}

fn applying() -> UpdateState {
    UpdateState::Applying {
        target_version: "0.6.0".to_owned(),
    }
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
    assert!(
        standing.take_asks(false).is_empty(),
        "nothing is claimed where no Notice could be shown"
    );
    assert_eq!(claims(&mut standing), vec![Uuid::from_u128(1)]);
    assert!(claims(&mut standing).is_empty());
    standing.hear(pushed);
    assert!(
        claims(&mut standing).is_empty(),
        "the same rollback pushed again is claimed no more"
    );
    assert_eq!(
        claimed(&mut standing, 1, true),
        UpdateHeard::RolledBack(rollback(1))
    );
    assert_eq!(claimed(&mut standing, 1, true), UpdateHeard::Nothing);

    standing.hear(UpdateSnapshot {
        rollback_notice: Some(rollback(2)),
        ..snapshot(ready("0.6.0"))
    });
    assert_eq!(claims(&mut standing), vec![Uuid::from_u128(2)]);
    assert_eq!(
        claimed(&mut standing, 2, false),
        UpdateHeard::Nothing,
        "a Notice given to another Client is raised by none here"
    );
}

#[test]
fn routine_availability_raises_nothing_to_claim() {
    let mut standing = heard(ready("0.6.0"));
    standing.hear(snapshot(manual("0.6.1")));
    assert!(claims(&mut standing).is_empty());
}

#[test]
fn release_notes_are_read_once_for_the_release_in_view() {
    let mut standing = heard(ready("0.6.0"));
    standing.want_release_notes();
    standing.want_release_notes();
    assert_eq!(
        standing.take_asks(false),
        vec![UpdateAsk::ReleaseNotes("0.6.0".to_owned())]
    );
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
    standing.hear_answer(UpdateAnswer::ReleaseNotes {
        target: "0.5.9".to_owned(),
        notes: Ok(notes.clone()),
    });
    assert_eq!(
        standing.release_notes(),
        Some(&ReleaseNotesReading::Reading)
    );
    standing.hear_answer(UpdateAnswer::ReleaseNotes {
        target: "0.6.0".to_owned(),
        notes: Ok(notes.clone()),
    });
    assert_eq!(
        standing.release_notes(),
        Some(&ReleaseNotesReading::Read(notes))
    );
    // A newer release wants its own.
    standing.hear(snapshot(ready("0.6.1")));
    assert_eq!(standing.release_notes(), None);
    standing.want_release_notes();
    assert_eq!(
        standing.take_asks(false),
        vec![UpdateAsk::ReleaseNotes("0.6.1".to_owned())]
    );
}

#[test]
fn an_apply_asked_for_reads_the_journal_at_once_and_then_polls_it() {
    let mut standing = heard(ready("0.6.0"));
    assert!(standing.ask_apply());
    let apply = standing.apply().unwrap();
    assert!(apply.initiated());
    assert_eq!(apply.step, ApplyStep::Stopping);
    assert_eq!(
        standing.take_asks(false),
        vec![UpdateAsk::Apply, UpdateAsk::ReadJournal],
        "the journal is read once before any pause"
    );
    // A snapshot older than the asking ends nothing.
    standing.hear(snapshot(ready("0.6.0")));
    assert!(standing.apply().is_some());
    standing.hear_answer(UpdateAnswer::Applying);
    standing.hear(snapshot(applying()));
    standing.hear_answer(journal_read(Some(ApplyPhase::Snapshotting), true));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Snapshotting);
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::PollJournal]);
    standing.hear_answer(journal_read(Some(ApplyPhase::Starting), true));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Starting);
    // A phase never steps back, and one unknown leaves the step alone.
    standing.hear_answer(journal_read(Some(ApplyPhase::Stopping), true));
    standing.hear_answer(journal_read(Some(ApplyPhase::Unknown), true));
    assert_eq!(standing.apply().unwrap().step, ApplyStep::Starting);
    standing.hear_answer(journal_read(Some(ApplyPhase::RollingBack), true));
    assert!(standing.apply().unwrap().rolling_back);
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::PollJournal]);
}

#[test]
fn a_helper_seen_running_and_then_gone_lets_the_clients_own_recovery_stand() {
    let mut standing = heard(ready("0.6.0"));
    standing.ask_apply();
    standing.take_asks(false);
    // Before the helper has taken its lock, none running says nothing.
    standing.hear_answer(journal_read(None, false));
    assert!(standing.applying_overlay().is_some());
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::PollJournal]);
    standing.hear_answer(journal_read(Some(ApplyPhase::Replacing), true));
    standing.take_asks(false);
    // A helper that died leaves its journal behind, holding nothing.
    standing.hear_answer(journal_read(Some(ApplyPhase::Replacing), false));
    assert_eq!(standing.applying_overlay(), None);
    assert!(
        standing.apply().is_some(),
        "a new build answering still hands over"
    );
    assert!(
        standing.take_asks(false).is_empty(),
        "a helper gone is polled no more"
    );
}

#[test]
fn a_client_that_missed_the_apply_finds_it_in_the_journal_as_its_server_goes() {
    let mut standing = heard(ready("0.6.0"));
    standing.hear_connected("v1", false);
    standing.take_asks(false);
    standing.server_lost();
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::ReadJournal]);
    standing.hear_answer(journal_read(Some(ApplyPhase::Stopping), true));
    let apply = standing
        .apply()
        .expect("the apply is watched from the journal");
    assert_eq!(apply.origin, ApplyOrigin::Heard);
    assert_eq!(
        standing.hear_connected("v2", true),
        Some(UpdateHandoff {
            origin: ApplyOrigin::Heard,
            install_kind: InstallKind::Bare,
        })
    );

    let mut idle = heard(ready("0.6.0"));
    idle.server_lost();
    idle.take_asks(false);
    idle.hear_answer(journal_read(None, false));
    assert!(
        idle.apply().is_none(),
        "a Server that merely went is no apply"
    );
    assert!(idle.take_asks(false).is_empty());
}

#[test]
fn a_refused_apply_ends_its_watch_with_why() {
    let mut standing = heard(ready("0.6.0"));
    standing.ask_apply();
    assert_eq!(
        standing.hear_answer(UpdateAnswer::Refused {
            ask: UpdateAsk::Apply,
            message: "An update is already being applied".to_owned(),
        }),
        UpdateHeard::ApplyRefused("An update is already being applied".to_owned())
    );
    assert!(standing.apply().is_none());
    assert_eq!(
        standing.refusal(),
        Some("An update is already being applied")
    );
}

#[test]
fn only_what_the_updater_allows_is_asked_and_awaited_as_pending() {
    let mut dev = UpdateStanding::default();
    dev.hear(UpdateSnapshot {
        eligibility: UpdateEligibility::DevBuild,
        ..snapshot(UpdateState::Idle {
            last_checked_at: None,
        })
    });
    assert!(!dev.ask_check(), "a development build never checks");
    assert!(dev.take_asks(false).is_empty());

    let mut downloading = heard(UpdateState::Downloading {
        release: release("0.6.0"),
        bytes_downloaded: 1,
        total_bytes: 2,
    });
    assert!(!downloading.ask_check());
    assert!(!downloading.ask_stage());
    assert!(!downloading.ask_apply());

    let mut available = heard(UpdateState::Available {
        release: release("0.6.0"),
        manual_only: None,
    });
    assert!(available.ask_check());
    assert_eq!(available.pending(), Some(Pending::Checking));
    assert!(!available.ask_check(), "one check at a time");
    available.hear_answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Check,
        snapshot: Box::new(snapshot(UpdateState::Available {
            release: release("0.6.0"),
            manual_only: None,
        })),
    });
    assert_eq!(available.pending(), None);
    assert!(available.ask_stage());
    available.hear_answer(UpdateAnswer::Refused {
        ask: UpdateAsk::Stage,
        message: "no room".to_owned(),
    });
    assert_eq!(available.pending(), None);
    assert_eq!(available.refusal(), Some("no room"));
    assert!(!heard(manual("0.6.0")).can_stage());
}

#[test]
fn a_server_answering_as_another_build_hands_over_and_as_the_same_ends_the_watch() {
    let mut initiating = heard(ready("0.6.0"));
    assert_eq!(initiating.hear_connected("v1", false), None);
    initiating.ask_apply();
    initiating.hear_answer(UpdateAnswer::Applying);
    assert_eq!(
        initiating.hear_connected("v2", true),
        Some(UpdateHandoff {
            origin: ApplyOrigin::Asked,
            install_kind: InstallKind::Bare,
        })
    );

    let mut peer = UpdateStanding::default();
    peer.hear_connected("v1", false);
    peer.hear(snapshot(applying()));
    assert!(!peer.apply().unwrap().initiated());
    assert_eq!(
        peer.hear_connected("v2", true),
        Some(UpdateHandoff {
            origin: ApplyOrigin::Heard,
            install_kind: InstallKind::Bare,
        })
    );

    let mut unwatched = UpdateStanding::default();
    unwatched.hear_connected("v1", false);
    assert_eq!(
        unwatched.hear_connected("v2", true),
        None,
        "another build with no apply watched is none of this Client's update"
    );
    assert_eq!(unwatched.updated_under(), None);

    let mut rolled_back = UpdateStanding::default();
    rolled_back.hear_connected("v1", false);
    rolled_back.hear(snapshot(applying()));
    // The same instance answering again, its stream cut, ends nothing.
    assert_eq!(rolled_back.hear_connected("v1", false), None);
    assert!(rolled_back.apply().is_some());
    assert_eq!(rolled_back.hear_connected("v1", true), None);
    assert!(rolled_back.apply().is_none());
}

#[test]
fn a_watched_apply_the_server_says_is_over_is_let_go_of() {
    let mut standing = UpdateStanding::default();
    standing.hear(snapshot(applying()));
    assert!(standing.apply().is_some());
    standing.hear(snapshot(UpdateState::Failed {
        phase: UpdateFailurePhase::Apply,
        message: "the helper never began".to_owned(),
        retry_at: None,
        release: Some(release("0.6.0")),
        user_initiated: true,
        manual: None,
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
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::ReadLocalWork]);
    standing.hear_answer(UpdateAnswer::LocalWork(Some(vec!["Refactor".to_owned()])));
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

fn failed_at(phase: UpdateFailurePhase, release: Option<ReleaseSummary>) -> UpdateState {
    UpdateState::Failed {
        phase,
        message: "it failed".to_owned(),
        retry_at: None,
        release,
        user_initiated: true,
        manual: None,
    }
}

#[test]
fn a_retry_follows_what_failed_a_download_staged_again_and_a_check_checked_again() {
    let mut standing = UpdateStanding::default();
    for phase in [
        UpdateFailurePhase::Download,
        UpdateFailurePhase::Verify,
        UpdateFailurePhase::Extract,
        UpdateFailurePhase::SmokeCheck,
        UpdateFailurePhase::Stage,
    ] {
        standing.hear(snapshot(failed_at(phase, Some(release("0.6.0")))));
        assert_eq!(standing.retry(), Some(Retry::Download), "{phase:?}");
        assert_eq!(
            standing.offers().first(),
            Some(&UpdateOffer::RetryDownload),
            "{phase:?}"
        );
    }
    assert!(standing.ask_retry());
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::Stage]);
    assert_eq!(standing.pending(), Some(Pending::Staging));
    standing.hear_answer(UpdateAnswer::Refused {
        ask: UpdateAsk::Stage,
        message: "no".to_owned(),
    });

    standing.hear(snapshot(failed_at(UpdateFailurePhase::Check, None)));
    assert_eq!(standing.retry(), Some(Retry::Check));
    assert_eq!(standing.offers(), vec![UpdateOffer::RetryCheck]);
    assert!(standing.ask_retry());
    assert_eq!(standing.take_asks(false), vec![UpdateAsk::Check]);

    // A download that failed with no release left to it, or for an install that never stages, is checked for again.
    let mut standing = UpdateStanding::default();
    standing.hear(snapshot(failed_at(UpdateFailurePhase::Download, None)));
    assert_eq!(standing.retry(), Some(Retry::Check));
    let mut never_stages = snapshot(failed_at(
        UpdateFailurePhase::Download,
        Some(release("0.6.0")),
    ));
    never_stages.eligibility = UpdateEligibility::NotWritable {
        directory: PathBuf::from("/usr/bin"),
    };
    standing.hear(never_stages);
    assert_eq!(standing.retry(), Some(Retry::Check));
}

#[test]
fn what_may_be_done_is_offered_as_the_updater_stands_the_primary_first() {
    let mut standing = UpdateStanding::default();
    assert_eq!(standing.offers(), vec![UpdateOffer::Check]);
    standing.hear(snapshot(ready("0.6.0")));
    assert_eq!(
        standing.offers(),
        vec![
            UpdateOffer::Apply,
            UpdateOffer::Snooze,
            UpdateOffer::Check,
            UpdateOffer::CopyReleaseUrl
        ]
    );
    standing.hear(snapshot(UpdateState::Available {
        release: release("0.6.0"),
        manual_only: None,
    }));
    assert_eq!(standing.offers()[0], UpdateOffer::Download);
    standing.hear(snapshot(manual("0.6.0")));
    assert_eq!(standing.offers()[0], UpdateOffer::CopyCommand);
    let mut snoozed = snapshot(ready("0.6.0"));
    snoozed.snoozed_version = Some("0.6.0".to_owned());
    standing.hear(snoozed);
    assert!(!standing.offers().contains(&UpdateOffer::Snooze));
    standing.hear(snapshot(UpdateState::UpToDate {
        checked_at: SessionTimestamp(1),
    }));
    assert_eq!(standing.offers(), vec![UpdateOffer::Check]);
    standing.hear(snapshot(UpdateState::Checking));
    assert_eq!(standing.offers(), vec![UpdateOffer::Close]);
    let mut dev = snapshot(UpdateState::Idle {
        last_checked_at: None,
    });
    dev.eligibility = UpdateEligibility::DevBuild;
    standing.hear(dev);
    assert_eq!(standing.offers(), Vec::new());
}

#[test]
fn how_the_updater_stands_is_said_in_words_and_a_tone() {
    let mut standing = UpdateStanding::default();
    let said = |standing: &UpdateStanding| {
        let status = standing.status();
        (status.words, status.tone)
    };
    assert_eq!(said(&standing), (NOT_CHECKED.to_owned(), None));
    standing.hear(snapshot(ready("0.6.0")));
    assert_eq!(
        said(&standing),
        ("v0.6.0 ready to install".to_owned(), Some(StatusRole::Info))
    );
    standing.hear(snapshot(failed_at(
        UpdateFailurePhase::Download,
        Some(release("0.6.0")),
    )));
    assert_eq!(
        said(&standing),
        (
            "The last download failed".to_owned(),
            Some(StatusRole::Error)
        )
    );
    standing.hear(snapshot(failed_at(UpdateFailurePhase::Check, None)));
    assert_eq!(
        said(&standing),
        ("The last check failed".to_owned(), Some(StatusRole::Error))
    );
    standing.hear(snapshot(UpdateState::UpToDate {
        checked_at: SessionTimestamp(1),
    }));
    assert_eq!(
        said(&standing),
        ("Up to date".to_owned(), Some(StatusRole::Success))
    );
    let mut dev = snapshot(UpdateState::Idle {
        last_checked_at: None,
    });
    dev.eligibility = UpdateEligibility::DevBuild;
    standing.hear(dev);
    assert_eq!(said(&standing).0, "Development build");
    assert_eq!(standing.never_checks_words(), Some(DEV_BUILD));
}

#[test]
fn only_a_release_newer_than_the_one_running_is_one_to_update_to() {
    let mut standing = UpdateStanding::default();
    standing.hear(snapshot(failed_at(UpdateFailurePhase::Check, None)));
    assert_eq!(standing.newer_release(), None);
    standing.hear(snapshot(UpdateState::Available {
        release: release("0.5.3"),
        manual_only: None,
    }));
    assert_eq!(standing.newer_release(), None, "the version running");
    standing.hear(snapshot(ready("0.6.0")));
    assert_eq!(
        standing
            .newer_release()
            .map(|release| release.version.as_str()),
        Some("0.6.0")
    );
}

#[test]
fn an_apply_macos_refused_offers_its_guidance_and_the_command_to_copy() {
    let guidance = ManualGuidance {
        reason: ManualReason::AppManagementDenied,
        message: "macOS blocked modifying Shaman.app from this terminal.".to_owned(),
        suggested_command: Some("curl … | bash".to_owned()),
        release_url: None,
    };
    let standing = heard(UpdateState::Failed {
        phase: UpdateFailurePhase::Apply,
        message: "macOS blocked modifying Shaman.app from this terminal.".to_owned(),
        retry_at: None,
        release: None,
        user_initiated: true,
        manual: Some(guidance.clone()),
    });
    assert_eq!(standing.manual_guidance(), Some(&guidance));
    assert!(standing.offers().contains(&UpdateOffer::CopyCommand));
    assert_eq!(heard(failed(true)).manual_guidance(), None);
}

#[test]
fn a_handoff_says_whether_its_helper_opens_the_desktop_app_again_by_what_the_journal_replaced() {
    let mut desktop = UpdateStanding::default();
    desktop.hear_connected("v1", false);
    desktop.hear(snapshot(applying()));
    desktop.hear_answer(UpdateAnswer::Journal(Box::new(JournalReading {
        journal: Some(ApplyJournal {
            install_kind: InstallKind::Desktop,
            ..journal(ApplyPhase::Replacing)
        }),
        helper_running: true,
    })));
    let handoff = desktop.hear_connected("v2", true).expect("a handoff");
    assert!(handoff.reopens_desktop_app());

    let mut bare = UpdateStanding::default();
    bare.hear_connected("v1", false);
    bare.hear(snapshot(applying()));
    let handoff = bare.hear_connected("v2", true).expect("a handoff");
    assert!(
        !handoff.reopens_desktop_app(),
        "a bare install reopens no app"
    );
    bare.let_go_of_apply();
    assert!(bare.apply().is_none());
    assert!(bare.applying_overlay().is_none());
}

#[test]
fn the_verification_checklist_names_the_developer_id_check_where_macos_makes_it() {
    let checks = |code_signature, smoke_check| VerificationSummary {
        manifest_signature: true,
        archive_digest: true,
        code_signature,
        smoke_check,
    };
    assert_eq!(
        verification_items(&checks(Some(true), true))[2],
        (true, "Apple Developer ID + smoke test")
    );
    assert_eq!(
        verification_items(&checks(Some(false), true))[2],
        (false, "Apple Developer ID + smoke test"),
        "a signature that did not hold fails the line"
    );
    assert_eq!(
        verification_items(&checks(Some(true), false))[2],
        (false, "Apple Developer ID + smoke test"),
        "nor does a smoke test that failed pass it"
    );
    assert_eq!(
        verification_items(&checks(None, true))[2],
        (true, "Pre-swap --version smoke test")
    );
}

/// A journal reading naming `target` as the apply's new build, its helper running, at `phase`.
fn landed_at(phase: ApplyPhase, target: &str) -> UpdateAnswer {
    UpdateAnswer::Journal(Box::new(JournalReading {
        journal: Some(ApplyJournal {
            target_identity: Some(target.to_owned()),
            install_kind: InstallKind::Desktop,
            ..journal(phase)
        }),
        helper_running: true,
    }))
}

#[test]
fn a_journal_read_after_the_new_build_answered_hands_over_once() {
    // Lost and answering as the new build before the journal its loss asked for arrives: nothing is watched yet.
    let mut standing = UpdateStanding::default();
    assert_eq!(standing.hear_connected("v1", false), None);
    standing.server_lost();
    assert_eq!(standing.hear_connected("v2", true), None);
    assert_eq!(
        standing.hear_answer(landed_at(ApplyPhase::Committing, "v2")),
        UpdateHeard::HandedOver(UpdateHandoff {
            origin: ApplyOrigin::Heard,
            install_kind: InstallKind::Desktop,
        })
    );
    assert_eq!(
        standing.hear_answer(landed_at(ApplyPhase::Relaunching, "v2")),
        UpdateHeard::Nothing,
        "once"
    );
}

#[test]
fn a_journal_hands_over_only_to_the_build_answering_after_another_and_never_rolling_back() {
    // Its target is not the build answering.
    let mut elsewhere = UpdateStanding::default();
    elsewhere.hear_connected("v1", false);
    elsewhere.hear_connected("v2", true);
    assert_eq!(
        elsewhere.hear_answer(landed_at(ApplyPhase::Starting, "v3")),
        UpdateHeard::Nothing
    );
    // Rolling back from it.
    let mut rolling_back = UpdateStanding::default();
    rolling_back.hear_connected("v1", false);
    rolling_back.hear_connected("v2", true);
    assert_eq!(
        rolling_back.hear_answer(landed_at(ApplyPhase::RollingBack, "v2")),
        UpdateHeard::Nothing
    );
    // A Client that started on the new build, as the app the helper opens again does, saw no update under it.
    let mut reopened = UpdateStanding::default();
    reopened.hear_connected("v2", false);
    assert_eq!(
        reopened.hear_answer(landed_at(ApplyPhase::Relaunching, "v2")),
        UpdateHeard::Nothing
    );
}

#[test]
fn an_apply_let_go_of_once_handed_over_is_never_watched_or_handed_over_again() {
    let mut standing = UpdateStanding::default();
    standing.hear_connected("v1", false);
    standing.server_lost();
    standing.hear_connected("v2", true);
    assert!(matches!(
        standing.hear_answer(landed_at(ApplyPhase::Starting, "v2")),
        UpdateHeard::HandedOver(_)
    ));
    standing.let_go_of_apply();
    // The poll the reading asked for answers while the helper still runs.
    for phase in [ApplyPhase::Committing, ApplyPhase::Relaunching] {
        assert_eq!(
            standing.hear_answer(landed_at(phase, "v2")),
            UpdateHeard::Nothing
        );
        assert!(standing.apply().is_none(), "{phase:?}");
        assert!(standing.applying_overlay().is_none(), "{phase:?}");
    }
}

/// An answer carries how the updater stood as it was answered: where the
/// Server pushed how it stands since the Client asked, the answer moves the
/// Client nowhere, as a staging begun past a check's answer is never undone
/// by it; and where nothing was pushed, the answer is what the Client holds.
#[test]
fn an_answer_never_moves_a_client_back_past_what_was_pushed_since_it_asked() {
    let available = || UpdateState::Available {
        release: release("0.6.0"),
        manual_only: None,
    };
    let downloading = UpdateState::Downloading {
        release: release("0.6.0"),
        bytes_downloaded: 1,
        total_bytes: 2,
    };
    let mut standing = heard(UpdateState::Idle {
        last_checked_at: None,
    });
    assert!(standing.ask_check());
    standing.hear(snapshot(downloading.clone()));
    standing.hear_answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Check,
        snapshot: Box::new(snapshot(available())),
    });
    assert_eq!(standing.pending(), None);
    assert_eq!(
        standing.snapshot().map(|snapshot| &snapshot.state),
        Some(&downloading)
    );

    let mut quiet = heard(UpdateState::Idle {
        last_checked_at: None,
    });
    assert!(quiet.ask_check());
    quiet.hear_answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Check,
        snapshot: Box::new(snapshot(available())),
    });
    assert_eq!(
        quiet.snapshot().map(|snapshot| &snapshot.state),
        Some(&available())
    );
}
