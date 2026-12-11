//! `shaman update` with no Server running: the updater a Server runs, run in this command's own process (ADR-0099).
//! It starts no Server, so a Manual stop stays one, and it checks whatever `updates.mode` says, being asked to.
//!
//! Until its reader has let it install — `--check` throughout — it only looks: it makes no directory, keeps no release
//! notes, and leaves what an earlier apply left for whatever comes next to resolve. Once let, it makes the Channel's
//! directories as a launcher would, resolves what an apply that never finished left, as a Server does as it starts,
//! records what it stages in `<data_dir>/updates/state.json` for the next Server to read, and applies through the
//! apply helper's own steps in this process, logging to `<state_dir>/update.log`.

use super::{Applied, Checked, Interrupt, UnderWay, Updating, gui_env, update_log};
use crate::{
    managed_client::{ManagedClientConfig, channel::Channel},
    protocol::update::{
        ReleaseNotesResponse, ReleaseTrack, UpdateFailurePhase, UpdateSnapshot, UpdateState,
    },
    updater::{
        ApplyHandoff, ApplyOutcome, CheckOutcome, DiscoveredRelease, StageProgress, StagedRelease,
        StoredState, UpdateStore, Updater, UpdaterAccess,
    },
};

pub(super) struct Standalone {
    config: ManagedClientConfig,
    /// The updater as it only looks, which checks and reads release notes.
    looking: Updater,
    /// The updater as it writes, opened once the reader has let this install.
    writing: Option<Updater>,
    /// The release the check found.
    release: Option<DiscoveredRelease>,
    /// The release staged and ready to apply.
    staged: Option<StagedRelease>,
}

impl Standalone {
    pub(super) fn new(config: ManagedClientConfig) -> Self {
        let looking = Updater::looking(
            UpdaterAccess::for_this_build(),
            config.data_dir(),
            Self::release_channel(&config),
        );
        Self {
            config,
            looking,
            writing: None,
            release: None,
            staged: None,
        }
    }

    fn release_channel(config: &ManagedClientConfig) -> bool {
        config.channel() == Channel::RELEASE
    }

    fn snapshot(&self, state: UpdateState) -> UpdateSnapshot {
        let install = self.looking.install();
        UpdateSnapshot {
            current_version: self.looking.running_version().to_string(),
            track: ReleaseTrack::Stable,
            install_kind: install.kind,
            install_path: install.path.clone(),
            eligibility: install.eligibility.clone(),
            snoozed_version: None,
            state,
            rollback_notice: None,
        }
    }

    /// The release staged before, by a Server or by this command, where it is `release` and still verifies.
    fn staged_before(&self, release: &DiscoveredRelease) -> Option<StagedRelease> {
        let staged = self.looking.store()?.load().ok()?.staged?;
        (staged.version == release.version && self.looking.restore(&staged).is_some())
            .then_some(staged)
    }

    /// The updater as it writes, readied as the module describes the first time it is asked for.
    async fn writing(&mut self) -> Result<&Updater, String> {
        if self.writing.is_none() {
            self.config
                .runtime()
                .create_private_runtime_dir()
                .map_err(|error| format!("{error:#}"))?;
            let updates_dir = UpdateStore::at(self.config.data_dir())
                .directory()
                .to_path_buf();
            let data_dir = self.config.data_dir().to_path_buf();
            tokio::task::spawn_blocking(move || {
                crate::updater::sweep_unfinished_apply(&updates_dir, &data_dir)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|why| {
                format!("an earlier update never finished and could not be resolved: {why}")
            })?;
            let writing = Updater::new(
                UpdaterAccess::for_this_build(),
                self.config.data_dir(),
                Self::release_channel(&self.config),
            )
            .map_err(|error| format!("could not open what the updater keeps: {error}"))?;
            self.writing = Some(writing);
        }
        Ok(self.writing.as_ref().expect("readied above"))
    }

    /// Changes what `state.json` records by `change`, through the updater as it writes.
    fn record(&self, change: impl FnOnce(&mut StoredState)) {
        let Some(store) = self.writing.as_ref().and_then(Updater::store) else {
            return;
        };
        // One that cannot be read is written over by nothing.
        let recorded = store.load().and_then(|mut stored| {
            change(&mut stored);
            store.save(&stored)
        });
        if let Err(error) = recorded {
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

    async fn check(&mut self) -> Result<Checked, String> {
        let idle = || UpdateState::Idle {
            last_checked_at: None,
        };
        if !self.looking.checks() {
            return Ok(Checked::of(self.snapshot(idle())));
        }
        let updates_dir = UpdateStore::at(self.config.data_dir());
        if let Some(under_way) = crate::updater::apply_under_way(updates_dir.directory()) {
            return Ok(Checked {
                snapshot: self.snapshot(idle()),
                under_way: Some(UnderWay {
                    target_version: under_way.target_version.map(|version| version.to_string()),
                }),
            });
        }
        let state = match self.looking.check().await {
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
                manual: None,
            },
        };
        Ok(Checked::of(self.snapshot(state)))
    }

    async fn release_notes(&mut self) -> Result<ReleaseNotesResponse, String> {
        let release = self
            .release
            .as_ref()
            .ok_or_else(|| "there is no update to read the notes of".to_owned())?;
        self.looking
            .release_notes(release)
            .await
            .map_err(|error| error.to_string())
    }

    async fn busy_sessions(&mut self) -> usize {
        0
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
            .writing()
            .await?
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
        if let Err(message) = self.writing().await {
            return Applied::Failed(message);
        }
        let install = self.looking.install().clone();
        let runtime = self.config.runtime();
        let handoff = ApplyHandoff {
            apply_id: uuid::Uuid::new_v4(),
            from_version: self.looking.running_version(),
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
                if let Some(store) = self.writing.as_ref().and_then(Updater::store) {
                    store.sweep(&[]);
                }
                Applied::Updated
            }
            ApplyOutcome::NotApplied(reason, manual) => {
                match manual.and_then(|manual| {
                    crate::updater::apply_guidance(manual, Some(staged.release.release_url.clone()))
                }) {
                    Some(guidance) => Applied::Manual(guidance),
                    None => Applied::Failed(reason),
                }
            }
            ApplyOutcome::RolledBack(reason) => Applied::RolledBack {
                reason,
                log: update_log(&self.config),
            },
            ApplyOutcome::Unresolved(reason) => Applied::Failed(format!(
                "{reason}; see {}",
                update_log(&self.config).display()
            )),
        }
    }
}
