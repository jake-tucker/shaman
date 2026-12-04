//! `shaman update` with no Server running: the updater a Server runs, run in this command's own process (ADR-0099).
//! It starts no Server, so a Manual stop stays one, and it checks whatever `updates.mode` says, being asked to.
//!
//! What it stages it records in `<data_dir>/updates/state.json` as a Server would, so the next Server reads it, and it
//! applies through the apply helper's own steps, in this process, logging to `<state_dir>/update.log`.

use std::path::PathBuf;

use super::{Applied, Interrupt, Updating, gui_env};
use crate::{
    managed_client::{ManagedClientConfig, channel::Channel},
    protocol::update::{
        ReleaseNotesResponse, ReleaseTrack, UpdateFailurePhase, UpdateSnapshot, UpdateState,
    },
    updater::{
        ApplyHandoff, ApplyOutcome, CheckOutcome, DiscoveredRelease, StageProgress, StagedRelease,
        UPDATE_LOG_FILE, Updater, UpdaterAccess,
    },
};

pub(super) struct Standalone {
    config: ManagedClientConfig,
    updater: Updater,
    /// The release the check found.
    release: Option<DiscoveredRelease>,
    /// The release staged and ready to apply.
    staged: Option<StagedRelease>,
}

impl Standalone {
    pub(super) fn new(config: ManagedClientConfig) -> Result<Self, String> {
        // Made as a launcher makes them, private to this user, should no Server have run here yet: the updater keeps
        // what it stages in the one, and an apply logs to the other.
        config
            .runtime()
            .create_private_runtime_dir()
            .map_err(|error| format!("{error:#}"))?;
        let updater = Updater::new(
            UpdaterAccess::for_this_build(),
            config.data_dir(),
            config.channel() == Channel::RELEASE,
        )
        .map_err(|error| format!("could not open what the updater keeps: {error}"))?;
        Ok(Self {
            config,
            updater,
            release: None,
            staged: None,
        })
    }

    fn snapshot(&self, state: UpdateState) -> UpdateSnapshot {
        let install = self.updater.install();
        UpdateSnapshot {
            current_version: self.updater.running_version().to_string(),
            track: ReleaseTrack::Stable,
            install_kind: install.kind,
            install_path: install.path.clone(),
            eligibility: install.eligibility.clone(),
            snoozed_version: None,
            state,
            rollback_notice: None,
        }
    }

    fn updates_dir(&self) -> PathBuf {
        self.config.data_dir().join("updates")
    }

    /// The release staged before, by a Server or by this command, where it is `release` and still verifies.
    fn staged_before(&self, release: &DiscoveredRelease) -> Option<StagedRelease> {
        let staged = self.updater.store()?.load().staged?;
        (staged.version == release.version && self.updater.restore(&staged).is_some())
            .then_some(staged)
    }

    /// Changes what `state.json` records by `change`, where this install keeps one.
    fn record(&self, change: impl FnOnce(&mut crate::updater::StoredState)) {
        let Some(store) = self.updater.store() else {
            return;
        };
        let mut stored = store.load();
        change(&mut stored);
        if let Err(error) = store.save(&stored) {
            tracing::warn!("the updater's state could not be stored: {error}");
        }
    }
}

fn ready(staged: &StagedRelease) -> UpdateState {
    UpdateState::Ready {
        release: staged.release.clone(),
        staged_at: staged.staged_at,
        checks: staged.checks,
    }
}

impl Updating for Standalone {
    fn server_attached(&self) -> bool {
        false
    }

    async fn check(&mut self) -> Result<UpdateSnapshot, String> {
        if !self.updater.checks() {
            return Ok(self.snapshot(UpdateState::Idle {
                last_checked_at: None,
            }));
        }
        let updates_dir = self.updates_dir();
        if let Some(target) = crate::updater::apply_under_way(&updates_dir) {
            return Ok(self.snapshot(UpdateState::Applying {
                target_version: target.unwrap_or_else(|| "a newer version".to_owned()),
            }));
        }
        // What an apply that never finished left is resolved before another begins, as a Server resolves it as it
        // starts.
        let data_dir = self.config.data_dir().to_path_buf();
        let swept = tokio::task::spawn_blocking(move || {
            crate::updater::sweep_unfinished_apply(&updates_dir, &data_dir)
        })
        .await
        .map_err(|error| error.to_string())?;
        if let Err(why) = swept {
            return Ok(self.snapshot(UpdateState::Failed {
                phase: UpdateFailurePhase::Apply,
                message: format!("an earlier update never finished and is not yet resolved: {why}"),
                retry_at: None,
                release: None,
                user_initiated: true,
            }));
        }
        let state = match self.updater.check().await {
            Ok(CheckOutcome::UpToDate) => UpdateState::UpToDate {
                checked_at: crate::updater::now(),
            },
            Ok(CheckOutcome::Available(release)) => {
                let state = match (&release.manual, self.staged_before(&release)) {
                    (None, Some(staged)) => {
                        let state = ready(&staged);
                        self.staged = Some(staged);
                        state
                    }
                    (manual, _) => UpdateState::Available {
                        release: release.summary.clone(),
                        manual_only: manual.clone(),
                    },
                };
                self.release = Some(*release);
                state
            }
            Err(error) => UpdateState::Failed {
                phase: UpdateFailurePhase::Check,
                message: error.to_string(),
                retry_at: None,
                release: None,
                user_initiated: true,
            },
        };
        let running = self.updater.running_version();
        let latest = self.release.as_ref().map(|release| release.version);
        self.record(|stored| {
            stored.last_checked_at = Some(crate::updater::now());
            stored.clear_moot(running, latest);
        });
        Ok(self.snapshot(state))
    }

    async fn release_notes(&mut self) -> Result<ReleaseNotesResponse, String> {
        let release = self
            .release
            .as_ref()
            .ok_or_else(|| "there is no update to read the notes of".to_owned())?;
        self.updater
            .release_notes(release)
            .await
            .map_err(|error| error.to_string())
    }

    async fn busy_sessions(&mut self) -> usize {
        0
    }

    fn desktop_running(&self, snapshot: &UpdateSnapshot) -> bool {
        crate::updater::desktop_running(snapshot.install_kind, &snapshot.install_path)
    }

    async fn stage(
        &mut self,
        progress: &mut (dyn FnMut(&UpdateState) + Send),
    ) -> Result<UpdateSnapshot, String> {
        let release = self
            .release
            .clone()
            .ok_or_else(|| "there is no update to download".to_owned())?;
        let summary = release.summary.clone();
        let staged = self
            .updater
            .stage(&release, |step| {
                progress(&match step {
                    StageProgress::Downloading { received, total } => UpdateState::Downloading {
                        release: summary.clone(),
                        bytes_downloaded: received,
                        total_bytes: total,
                    },
                    StageProgress::Verifying => UpdateState::Verifying {
                        release: summary.clone(),
                    },
                });
            })
            .await;
        match staged {
            Ok(staged) => {
                // Recorded, so what was staged is applied without downloading it again should this apply fail or
                // the next one be a Server's.
                self.record(|stored| stored.staged = Some(staged.clone()));
                let snapshot = self.snapshot(ready(&staged));
                self.staged = Some(staged);
                Ok(snapshot)
            }
            Err(failure) => {
                if !failure.transient {
                    // Refused as no release should be: a Server never stages it again of its own accord.
                    self.record(|stored| {
                        stored.failed_version = Some(release.version);
                        stored.failed_reason = Some(failure.message.clone());
                    });
                }
                Err(failure.message)
            }
        }
    }

    async fn apply(&mut self, _interrupt: &mut Interrupt) -> Applied {
        let Some(staged) = self.staged.clone() else {
            return Applied::Failed("no update is staged".to_owned());
        };
        let install = self.updater.install().clone();
        let runtime = self.config.runtime();
        let handoff = ApplyHandoff {
            apply_id: uuid::Uuid::new_v4(),
            from_version: self.updater.running_version(),
            target_version: staged.version,
            install_kind: install.kind,
            install_path: install.path,
            payload_root: staged.payload_root.clone(),
            staged_shaman: staged.shaman.clone(),
            channel: self.config.channel().to_owned(),
            state_base_dir: runtime.state_base_dir().to_path_buf(),
            data_base_dir: runtime.data_base_dir().to_path_buf(),
            config_dir: runtime.config_dir().map(ToOwned::to_owned),
            identity_store: runtime.identity_store().map(|store| store.to_string()),
            data_dir: self.config.data_dir().to_path_buf(),
            // None runs, and none is started: a Manual stop stays one.
            server_instance: None,
            server_env: Vec::new(),
            gui_env: gui_env(),
            caller_spawn: false,
        };
        // Not interrupted: an apply is never left half done. Ctrl+C is listened for, so it no longer ends this process.
        match crate::updater::apply_logged(&handoff).await {
            ApplyOutcome::Committed => {
                // What was staged is installed now; nothing of it is kept.
                self.record(|stored| stored.staged = None);
                if let Some(store) = self.updater.store() {
                    store.sweep(&[]);
                }
                Applied::Updated
            }
            ApplyOutcome::NotApplied(reason) => Applied::Failed(reason),
            ApplyOutcome::RolledBack(reason) => Applied::RolledBack {
                reason,
                log: self.config.state_dir().join(UPDATE_LOG_FILE),
            },
            ApplyOutcome::Unresolved(reason) => Applied::Failed(format!(
                "{reason}; see {}",
                self.config.state_dir().join(UPDATE_LOG_FILE).display()
            )),
        }
    }
}
