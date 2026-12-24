use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use super::*;
use crate::protocol::{
    SessionTimestamp,
    update::{
        ExternalManager, ManualReason, ReleaseNoteEntry, ReleaseTrack, UpdateFailurePhase,
        VerificationSummary,
    },
};

fn release() -> ReleaseSummary {
    ReleaseSummary {
        version: "0.2.0".to_owned(),
        tag: "v0.2.0".to_owned(),
        published_at: None,
        release_url: "https://example.invalid/releases/tag/v0.2.0".to_owned(),
    }
}

fn ready() -> UpdateState {
    UpdateState::Ready {
        release: release(),
        staged_at: SessionTimestamp(1),
        checks: VerificationSummary {
            manifest_signature: true,
            archive_digest: true,
            code_signature: None,
            smoke_check: true,
        },
    }
}

fn available() -> UpdateState {
    UpdateState::Available {
        release: release(),
        manual_only: None,
    }
}

fn snapshot(eligibility: UpdateEligibility, state: UpdateState) -> UpdateSnapshot {
    UpdateSnapshot {
        current_version: "0.1.0".to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: InstallKind::Bare,
        install_path: PathBuf::from("shaman"),
        eligibility,
        snoozed_version: None,
        state,
        rollback_notice: None,
    }
}

fn notes(versions: &[&str]) -> ReleaseNotesResponse {
    ReleaseNotesResponse {
        entries: versions
            .iter()
            .map(|version| ReleaseNoteEntry {
                version: (*version).to_owned(),
                tag: format!("v{version}"),
                published_at: None,
                markdown: format!("- what {version} brings"),
            })
            .collect(),
        release_url: "https://example.invalid/releases/tag/v0.2.0".to_owned(),
        compare_url: "https://example.invalid/compare/v0.1.0...v0.2.0".to_owned(),
        truncated: false,
    }
}

/// An updater a test poses, recording what was asked of it.
struct Posed {
    attached: bool,
    desktop: bool,
    found: Result<UpdateSnapshot, String>,
    notes: Result<ReleaseNotesResponse, String>,
    staged: Result<UpdateSnapshot, String>,
    applied: Option<Applied>,
    busy: usize,
    asked: Arc<Mutex<Vec<&'static str>>>,
}

impl Posed {
    fn found(state: UpdateState) -> Self {
        Self {
            attached: false,
            desktop: false,
            found: Ok(snapshot(UpdateEligibility::Eligible, state)),
            notes: Ok(notes(&["0.2.0"])),
            staged: Ok(snapshot(UpdateEligibility::Eligible, ready())),
            applied: Some(Applied::Updated),
            busy: 0,
            asked: Arc::default(),
        }
    }

    fn attached(mut self) -> Self {
        self.attached = true;
        self
    }

    fn asked(&self) -> Vec<&'static str> {
        self.asked.lock().unwrap().clone()
    }

    fn note(&self, what: &'static str) {
        self.asked.lock().unwrap().push(what);
    }
}

impl Updating for Posed {
    fn server_attached(&self) -> bool {
        self.attached
    }

    async fn check(&mut self) -> Result<Checked, String> {
        self.note("check");
        self.found.clone().map(Checked::of)
    }

    async fn release_notes(&mut self) -> Result<ReleaseNotesResponse, String> {
        self.note("notes");
        self.notes.clone()
    }

    async fn busy_sessions(&mut self) -> usize {
        self.busy
    }

    fn desktop_running(&self, _snapshot: &UpdateSnapshot) -> bool {
        self.desktop
    }

    async fn stage(
        &mut self,
        progress: &mut (dyn FnMut(&UpdateState) + Send),
    ) -> Result<UpdateSnapshot, String> {
        self.note("stage");
        for received in [0, 50, 100] {
            progress(&UpdateState::Downloading {
                release: release(),
                bytes_downloaded: received,
                total_bytes: 100,
            });
        }
        progress(&UpdateState::Verifying { release: release() });
        self.staged.clone()
    }

    async fn apply(&mut self, _interrupt: &mut Interrupt) -> Applied {
        self.note("apply");
        self.applied.take().expect("applied once")
    }
}

/// What a run printed and exited with.
struct Ran {
    status: u8,
    out: String,
    err: String,
}

impl Ran {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.out).expect("one JSON object on standard output")
    }
}

async fn run_with(updater: &mut Posed, arguments: UpdateArguments, mut asking: Asking) -> Ran {
    let mut interrupt = Interrupt { signal: None };
    let mut err = Vec::new();
    let mut out = Vec::new();
    let report = run(
        updater,
        &arguments,
        &mut asking,
        &mut interrupt,
        &mut out,
        &mut err,
    )
    .await;
    let status = report.finish(&mut out, &mut err);
    Ran {
        status,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn apply() -> UpdateArguments {
    UpdateArguments::default()
}

fn check() -> UpdateArguments {
    UpdateArguments {
        check: true,
        ..UpdateArguments::default()
    }
}

#[tokio::test]
async fn with_nothing_running_an_update_is_downloaded_and_installed_without_asking() {
    let mut updater = Posed::found(available());
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS, "{}", ran.err);
    assert_eq!(updater.asked(), ["check", "notes", "stage", "apply"]);
    assert!(
        ran.out.contains("Shaman was updated to v0.2.0."),
        "{}",
        ran.out
    );
    assert!(ran.out.contains("- what 0.2.0 brings"), "{}", ran.out);
    assert!(
        ran.err.contains("Downloading Shaman v0.2.0: 50%"),
        "{}",
        ran.err
    );
    assert!(ran.err.contains("Verifying Shaman v0.2.0"), "{}", ran.err);
    assert!(!ran.out.contains("Downloading"), "progress is no output");
}

#[tokio::test]
async fn a_running_server_is_never_restarted_unasked_where_nobody_can_be_asked() {
    let mut updater = Posed::found(available()).attached();
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, NOT_UPDATED);
    assert_eq!(
        updater.asked(),
        ["check", "notes"],
        "nothing is downloaded or applied"
    );
    assert!(ran.err.contains("--yes"), "{}", ran.err);
}

#[tokio::test]
async fn a_running_desktop_app_is_asked_about_too() {
    let mut updater = Posed::found(available());
    updater.desktop = true;
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, NOT_UPDATED);
    assert!(ran.err.contains("the desktop app"), "{}", ran.err);
}

#[tokio::test]
async fn yes_installs_over_a_running_server_without_asking() {
    let mut updater = Posed::found(ready()).attached();
    let arguments = UpdateArguments {
        yes: true,
        ..UpdateArguments::default()
    };
    let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS, "{}", ran.err);
    assert_eq!(
        updater.asked(),
        ["check", "notes", "apply"],
        "what is ready is not staged again"
    );
}

#[tokio::test]
async fn declining_before_the_download_downloads_nothing() {
    let mut updater = Posed::found(available()).attached();
    updater.busy = 2;
    updater.desktop = true;
    let ran = run_with(&mut updater, apply(), Asking::Answer("n\n")).await;
    assert_eq!(ran.status, NOT_UPDATED);
    assert_eq!(updater.asked(), ["check", "notes"]);
    for said in [
        "restarts the Shaman server on this machine",
        "2 sessions on this machine are working or monitoring and will be interrupted.",
        "Open TUIs will exit.",
        "The desktop app will close and open again.",
        "Update Shaman to v0.2.0? [y/N]",
        "Not updated.",
    ] {
        assert!(ran.err.contains(said), "{said}: {}", ran.err);
    }
}

#[tokio::test]
async fn confirming_downloads_and_installs() {
    let mut updater = Posed::found(available()).attached();
    let ran = run_with(&mut updater, apply(), Asking::Answer("y\n")).await;
    assert_eq!(ran.status, SUCCESS, "{}", ran.err);
    assert_eq!(updater.asked(), ["check", "notes", "stage", "apply"]);
    assert!(
        !ran.err.contains("working or monitoring"),
        "no busy sessions is not said: {}",
        ran.err
    );
}

#[tokio::test]
async fn an_apply_already_in_progress_fails_an_update_and_is_reported_by_a_check() {
    let applying = UpdateState::Applying {
        target_version: "0.2.0".to_owned(),
    };
    let mut updater = Posed::found(applying.clone()).attached();
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, FAILED);
    assert!(
        ran.err
            .contains("An update to v0.2.0 is already in progress."),
        "{}",
        ran.err
    );
    let mut updater = Posed::found(applying).attached();
    let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS);
    assert!(
        ran.out
            .contains("An update to v0.2.0 is already in progress."),
        "{}",
        ran.out
    );
}

#[tokio::test]
async fn an_apply_refused_as_already_under_way_fails_fast() {
    let mut updater = Posed::found(ready());
    updater.applied = Some(Applied::InProgress(UnderWay {
        target_version: Some("0.2.0".to_owned()),
    }));
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, FAILED);
    assert!(
        ran.err
            .contains("Error: An update to v0.2.0 is already in progress."),
        "{}",
        ran.err
    );
}

#[tokio::test]
async fn a_rollback_says_why_and_where_the_log_is() {
    let mut updater = Posed::found(ready());
    updater.applied = Some(Applied::RolledBack {
        reason: "the new version never became ready".to_owned(),
        log: PathBuf::from("update.log"),
    });
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, FAILED);
    assert!(
        ran.err.contains(
            "The update to v0.2.0 failed and was rolled back to v0.1.0: the new version never \
             became ready"
        ),
        "{}",
        ran.err
    );
    assert!(ran.err.contains("See the log: update.log"), "{}", ran.err);
    assert_eq!(
        ran.out.lines().last(),
        Some("Full release notes: https://example.invalid/releases/tag/v0.2.0")
    );
}

#[tokio::test]
async fn a_check_installs_nothing_and_says_what_it_found() {
    let mut updater = Posed::found(available()).attached();
    let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS);
    assert_eq!(updater.asked(), ["check", "notes"]);
    assert!(
        ran.out
            .starts_with("Shaman v0.2.0 is available; v0.1.0 is installed.\n"),
        "{}",
        ran.out
    );
}

#[tokio::test]
async fn no_notes_reads_none() {
    let mut updater = Posed::found(available());
    let arguments = UpdateArguments {
        check: true,
        no_notes: true,
        ..UpdateArguments::default()
    };
    let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
    assert_eq!(updater.asked(), ["check"]);
    assert!(!ran.out.contains("Full release notes"), "{}", ran.out);
}

#[tokio::test]
async fn notes_that_cannot_be_read_are_warned_of_and_the_update_goes_on() {
    let mut updater = Posed::found(available());
    updater.notes = Err("release-notes.json does not match its digest".to_owned());
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS);
    assert!(
        ran.err.contains(
            "Warning: the release notes could not be read: release-notes.json does not match its \
             digest. They are at https://example.invalid/releases/tag/v0.2.0"
        ),
        "{}",
        ran.err
    );
}

#[tokio::test]
async fn a_build_that_follows_no_release_reports_it_and_cannot_update() {
    for (eligibility, outcome) in [
        (UpdateEligibility::DevBuild, "dev_build"),
        (UpdateEligibility::NonLastingPath, "non_lasting_path"),
    ] {
        let mut updater = Posed::found(UpdateState::Idle {
            last_checked_at: None,
        });
        updater.found = Ok(snapshot(
            eligibility.clone(),
            UpdateState::Idle {
                last_checked_at: None,
            },
        ));
        let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
        assert_eq!(ran.status, SUCCESS);
        let mut updater = Posed::found(UpdateState::Idle {
            last_checked_at: None,
        });
        updater.found = Ok(snapshot(
            eligibility,
            UpdateState::Idle {
                last_checked_at: None,
            },
        ));
        let arguments = UpdateArguments {
            json: true,
            ..UpdateArguments::default()
        };
        let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
        assert_eq!(ran.status, NOT_UPDATED);
        assert_eq!(ran.json()["outcome"], outcome);
        assert_eq!(updater.asked(), ["check"]);
    }
}

#[tokio::test]
async fn an_install_kept_by_hand_is_told_how_and_not_updated() {
    let guidance = ManualGuidance {
        reason: ManualReason::ExternallyManaged,
        message: "Installed via Homebrew. Upgrade with Homebrew (e.g., brew upgrade).".to_owned(),
        suggested_command: Some("brew upgrade".to_owned()),
        release_url: Some("https://example.invalid/releases/tag/v0.2.0".to_owned()),
    };
    let found = snapshot(
        UpdateEligibility::ExternallyManaged {
            manager: ExternalManager::Homebrew,
        },
        UpdateState::Available {
            release: release(),
            manual_only: Some(guidance),
        },
    );
    let mut updater = Posed::found(available());
    updater.found = Ok(found.clone());
    let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS);
    assert!(ran.out.contains("Installed via Homebrew."), "{}", ran.out);
    let mut updater = Posed::found(available());
    updater.found = Ok(found);
    let arguments = UpdateArguments {
        json: true,
        yes: true,
        ..UpdateArguments::default()
    };
    let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
    assert_eq!(ran.status, NOT_UPDATED);
    assert_eq!(updater.asked(), ["check", "notes"]);
    let json = ran.json();
    assert_eq!(json["outcome"], "manual_only");
    assert_eq!(json["eligibility"], "externally_managed");
    assert_eq!(json["manual_guidance"]["reason"], "externally_managed");
    assert_eq!(json["manual_guidance"]["suggested_command"], "brew upgrade");
}

#[tokio::test]
async fn a_failed_check_or_download_fails() {
    let mut updater = Posed::found(UpdateState::Failed {
        phase: UpdateFailurePhase::Check,
        message: "the network is down".to_owned(),
        retry_at: None,
        release: None,
        user_initiated: true,
        manual: None,
    });
    let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
    assert_eq!(ran.status, FAILED);
    assert!(ran.err.contains("the network is down"), "{}", ran.err);
    let mut updater = Posed::found(available());
    updater.staged = Err("the archive does not match its digest".to_owned());
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, FAILED);
    assert_eq!(updater.asked(), ["check", "notes", "stage"]);
}

#[tokio::test]
async fn json_is_the_one_thing_on_standard_output() {
    let mut updater = Posed::found(available()).attached();
    let arguments = UpdateArguments {
        json: true,
        yes: true,
        ..UpdateArguments::default()
    };
    let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
    assert_eq!(ran.status, SUCCESS);
    assert_eq!(ran.out.lines().count(), 1, "{}", ran.out);
    let json = ran.json();
    assert_eq!(
        json,
        serde_json::json!({
            "action": "apply",
            "outcome": "updated",
            "current_version": "0.1.0",
            "target_version": "0.2.0",
            "track": "stable",
            "install_kind": "bare",
            "eligibility": "eligible",
            "staged": true,
            "server_attached": true,
            "release_url": "https://example.invalid/releases/tag/v0.2.0",
            "compare_url": "https://example.invalid/compare/v0.1.0...v0.2.0",
            "notes": [{ "version": "0.2.0", "body": "- what 0.2.0 brings" }],
            "manual_guidance": null,
            "error": null,
        })
    );
}

#[test]
fn long_notes_are_cut_and_point_at_the_comparison() {
    let mut many = notes(&["0.4.0", "0.3.0", "0.2.0"]);
    many.entries[0].markdown = "- a line\n".repeat(60);
    let lines = notes_lines(&many);
    assert_eq!(lines.len(), NOTES_LINES + 3);
    assert_eq!(lines[0], "Shaman v0.4.0");
    assert_eq!(lines[NOTES_LINES], "…");
    assert_eq!(
        lines.last().unwrap(),
        "Full release notes: https://example.invalid/compare/v0.1.0...v0.2.0"
    );
}

#[test]
fn an_answer_says_yes_only_as_yes() {
    for yes in ["y\n", "Y", " yes \n"] {
        assert!(says_yes(yes), "{yes:?}");
    }
    for no in ["", "\n", "n", "no", "yep"] {
        assert!(!says_yes(no), "{no:?}");
    }
}

#[test]
fn the_exit_statuses_help_says_are_the_ones_the_command_uses() {
    let help = update_exit_status_help();
    for (status, meaning) in UPDATE_EXIT_STATUSES {
        assert!(help.contains(&format!("{status:<4} {meaning}")), "{help}");
    }
    let statuses: Vec<u8> = UPDATE_EXIT_STATUSES
        .iter()
        .map(|(status, _)| *status)
        .collect();
    assert_eq!(statuses, [0, 1, 2, 3, 130]);
}

#[tokio::test]
async fn a_check_that_never_finished_says_nothing_is_up_to_date() {
    for state in [
        UpdateState::Idle {
            last_checked_at: None,
        },
        UpdateState::Checking,
    ] {
        let mut updater = Posed::found(state);
        let ran = run_with(&mut updater, check(), Asking::NotInteractive).await;
        assert_eq!(ran.status, FAILED);
        assert!(!ran.out.contains("up to date"), "{}", ran.out);
        assert!(ran.err.contains("did not finish"), "{}", ran.err);
    }
}

#[test]
fn an_apply_under_way_to_an_unknown_version_is_said_without_one() {
    assert_eq!(
        UnderWay {
            target_version: None
        }
        .said(),
        "An update is already in progress."
    );
}

#[tokio::test]
async fn the_comparison_and_track_are_reported_without_the_notes() {
    let mut updater = Posed::found(available());
    let arguments = UpdateArguments {
        check: true,
        json: true,
        no_notes: true,
        ..UpdateArguments::default()
    };
    let ran = run_with(&mut updater, arguments, Asking::NotInteractive).await;
    let json = ran.json();
    assert_eq!(
        json["compare_url"],
        format!(
            "https://github.com/{}/compare/v0.1.0...v0.2.0",
            shaman_release_manifest::REPOSITORY
        )
    );
    assert_eq!(
        json["release_url"],
        "https://example.invalid/releases/tag/v0.2.0"
    );
    assert_eq!(json["track"], "stable");
    assert_eq!(json["notes"], serde_json::json!([]));
}

#[tokio::test]
async fn the_log_is_named_after_the_rollback_it_explains() {
    let mut updater = Posed::found(ready());
    updater.applied = Some(Applied::RolledBack {
        reason: "it crashed".to_owned(),
        log: PathBuf::from("update.log"),
    });
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    let error = ran.err.find("Error: The update to v0.2.0").unwrap();
    let log = ran.err.find("See the log: update.log").unwrap();
    assert!(error < log, "{}", ran.err);
}

#[tokio::test]
async fn an_apply_macos_refused_from_this_terminal_says_how_to_install_it_by_hand() {
    let mut updater = Posed::found(ready());
    updater.applied = Some(Applied::Manual(
        crate::updater::apply_guidance(
            ManualReason::AppManagementDenied,
            Some("https://example.invalid/releases/tag/v0.2.0".to_owned()),
        )
        .unwrap(),
    ));
    let ran = run_with(
        &mut updater,
        UpdateArguments {
            json: true,
            ..apply()
        },
        Asking::NotInteractive,
    )
    .await;
    assert_eq!(ran.status, NOT_UPDATED, "{}", ran.err);
    let json = ran.json();
    assert_eq!(json["outcome"], "manual_only");
    assert_eq!(json["manual_guidance"]["reason"], "app_management_denied");
    assert!(
        json["manual_guidance"]["suggested_command"]
            .as_str()
            .is_some_and(|command| command.contains("install.sh"))
    );

    let mut updater = Posed::found(ready());
    updater.applied = Some(Applied::Manual(
        crate::updater::apply_guidance(ManualReason::AppManagementDenied, None).unwrap(),
    ));
    let ran = run_with(&mut updater, apply(), Asking::NotInteractive).await;
    assert_eq!(ran.status, NOT_UPDATED, "{}", ran.err);
    assert!(
        ran.out.contains("macOS blocked modifying Shaman.app"),
        "{}",
        ran.out
    );
}

/// Standard output and standard error written into one stream, as a terminal shows them.
#[derive(Clone, Default)]
struct Terminal(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Terminal {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn what_was_found_and_its_notes_are_shown_before_it_asks() {
    let mut updater = Posed::found(available()).attached();
    let terminal = Terminal::default();
    let (mut out, mut err) = (terminal.clone(), terminal.clone());
    let arguments = apply();
    let report = run(
        &mut updater,
        &arguments,
        &mut Asking::Answer("n\n"),
        &mut Interrupt { signal: None },
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(report.finish(&mut out, &mut err), NOT_UPDATED);
    let shown = String::from_utf8(terminal.0.lock().unwrap().clone()).unwrap();
    let at = |text: &str| {
        shown
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} is not shown: {shown}"))
    };
    assert!(
        at("Shaman v0.2.0 is available") < at("Full release notes"),
        "{shown}"
    );
    assert!(at("Full release notes") < at("[y/N]"), "{shown}");
    assert!(at("[y/N]") < at("Not updated."), "{shown}");
}

#[tokio::test]
async fn with_json_nothing_but_the_one_object_is_written_on_standard_output() {
    let mut updater = Posed::found(available()).attached();
    let arguments = UpdateArguments {
        json: true,
        ..apply()
    };
    let ran = run_with(&mut updater, arguments, Asking::Answer("n\n")).await;
    assert_eq!(ran.status, NOT_UPDATED, "{}", ran.err);
    assert_eq!(ran.out.lines().count(), 1, "{}", ran.out);
    assert_eq!(ran.json()["outcome"], "declined");
}

#[test]
fn a_server_never_attached_to_is_reported_unattached() {
    let mut out = Vec::new();
    let arguments = UpdateArguments {
        json: true,
        ..apply()
    };
    let status =
        Report::unattached(&arguments, "not ready".to_owned()).finish(&mut out, &mut Vec::new());
    assert_eq!(status, FAILED);
    let reported: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reported["server_attached"], false);
    assert_eq!(reported["error"], "not ready");
}
