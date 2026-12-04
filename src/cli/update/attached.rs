//! `shaman update` as a Client of the Channel's running Server, whose updater it asks through `/v1/update*` and hears
//! through `/v1/events`.

use std::time::Duration;

use super::{Applied, Interrupt, Updating, gui_env, unless_interrupted};
use crate::{
    managed_client::{
        Administration, ManagedClient, ManagedClientConfig, ManagedEvent, ServerStatus,
        server_status,
    },
    protocol::{
        Health,
        update::{
            ApplyUpdateRequest, ReleaseNotesResponse, UpdateFailurePhase, UpdateRefusal,
            UpdateRefusalCode, UpdateSnapshot, UpdateState,
        },
    },
    updater::{UPDATE_LOG_FILE, UpdaterAccess},
};

/// How often the Channel's Server is looked at while an update is applied.
const LOOK_INTERVAL: Duration = Duration::from_millis(50);

/// How much longer than an apply's own steps may take it is waited on before it is given up on: the helper's start,
/// the desktop app's, and the time between.
const APPLY_MARGIN: Duration = Duration::from_secs(60);

pub(super) struct Attached {
    config: ManagedClientConfig,
    client: ManagedClient,
    administration: Administration,
    /// The Server as it was found, which an update replaces.
    found: Health,
    /// How its updater stood when last asked.
    snapshot: Option<UpdateSnapshot>,
}

impl Attached {
    pub(super) fn new(config: ManagedClientConfig, client: ManagedClient, found: Health) -> Self {
        Self {
            administration: client.administration(),
            config,
            client,
            found,
            snapshot: None,
        }
    }

    /// How long an apply is waited on: as long as its helper may take to stop this Server, start the new one and wait
    /// on it, and, failing that, start this one again.
    fn apply_deadline() -> Duration {
        let timings = UpdaterAccess::for_this_build().timings;
        timings.stop_timeout
            + timings.election_handoff
            + timings.health_timeout.saturating_mul(2)
            + timings.desktop_exit_wait
            + timings.desktop_close_wait
            + APPLY_MARGIN
    }

    fn target_version(&self) -> Option<String> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.state.release())
            .map(|release| release.version.clone())
    }

    /// Waits for the apply under way to come out, as the Channel's Server shows it: a new Server ready as another
    /// build is the update committed; one ready as this build again, the update rolled back; this Server still
    /// running with its apply failed, an apply that never stopped it.
    async fn wait_for_apply(&self, interrupt: &mut Interrupt) -> Applied {
        let deadline = tokio::time::Instant::now() + Self::apply_deadline();
        let old = &self.found.identity;
        loop {
            let looked = unless_interrupted(interrupt, async {
                match server_status(&self.config).await {
                    Ok(ServerStatus::Ready(health))
                        if health.identity.instance_id != old.instance_id =>
                    {
                        Some(if health.identity.build_identity != old.build_identity {
                            Applied::Updated
                        } else {
                            self.rolled_back().await
                        })
                    }
                    Ok(ServerStatus::Ready(_)) => match self.administration.update().await {
                        Ok(UpdateSnapshot {
                            state:
                                UpdateState::Failed {
                                    phase: UpdateFailurePhase::Apply,
                                    message,
                                    ..
                                },
                            ..
                        }) => Some(Applied::Failed(message)),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .await;
            match looked {
                None => return Applied::Interrupted,
                Some(Some(applied)) => return applied,
                Some(None) => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Applied::Failed(format!(
                    "it did not finish in time; see {}",
                    self.config.state_dir().join(UPDATE_LOG_FILE).display()
                ));
            }
            if unless_interrupted(interrupt, tokio::time::sleep(LOOK_INTERVAL))
                .await
                .is_none()
            {
                return Applied::Interrupted;
            }
        }
    }

    /// The rollback the Server started again tells of, its Notice claimed as this command's so no other Client raises
    /// it too.
    async fn rolled_back(&self) -> Applied {
        let default_log = self.config.state_dir().join(UPDATE_LOG_FILE);
        let notice = match ManagedClient::attach_if_running(self.config.clone()).await {
            Ok(Some((client, _))) => {
                let administration = client.administration();
                let notice = administration
                    .update()
                    .await
                    .ok()
                    .and_then(|snapshot| snapshot.rollback_notice);
                if let Some(notice) = &notice
                    && let Err(error) = administration
                        .claim_rollback_notice(notice.id, uuid::Uuid::new_v4())
                        .await
                {
                    tracing::debug!("the rollback's notice could not be claimed: {error:#}");
                }
                notice
            }
            _ => None,
        };
        match notice {
            Some(notice) => Applied::RolledBack {
                reason: notice.reason,
                log: notice.log_path,
            },
            None => Applied::RolledBack {
                reason: "the new version did not start".to_owned(),
                log: default_log,
            },
        }
    }
}

impl Updating for Attached {
    fn server_attached(&self) -> bool {
        true
    }

    async fn check(&mut self) -> Result<UpdateSnapshot, String> {
        let standing = self
            .administration
            .update()
            .await
            .map_err(|error| format!("{error:#}"))?;
        let snapshot = if !standing.eligibility.checks()
            || matches!(standing.state, UpdateState::Applying { .. })
        {
            standing
        } else {
            self.administration
                .check_for_update()
                .await
                .map_err(|error| format!("{error:#}"))?
        };
        self.snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    async fn release_notes(&mut self) -> Result<ReleaseNotesResponse, String> {
        self.administration
            .update_release_notes()
            .await
            .map_err(|error| format!("{error:#}"))
    }

    async fn busy_sessions(&mut self) -> usize {
        self.client
            .list_sessions(None)
            .await
            .map(|sessions| {
                sessions
                    .iter()
                    .filter(|session| {
                        session.working_since().is_some() || session.monitoring_since().is_some()
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn desktop_running(&self, snapshot: &UpdateSnapshot) -> bool {
        crate::updater::desktop_running(snapshot.install_kind, &snapshot.install_path)
    }

    async fn stage(
        &mut self,
        progress: &mut (dyn FnMut(&UpdateState) + Send),
    ) -> Result<UpdateSnapshot, String> {
        let administration = self.administration.clone();
        let staging = administration.stage_update();
        tokio::pin!(staging);
        let staged = loop {
            tokio::select! {
                staged = &mut staging => break staged,
                Some(event) = self.client.next() => {
                    if let ManagedEvent::UpdateStatus(snapshot) = event {
                        progress(&snapshot.state);
                    }
                }
            }
        };
        let snapshot = staged.map_err(|error| refusal_message(&error))?;
        self.snapshot = Some(snapshot.clone());
        match &snapshot.state {
            UpdateState::Ready { .. } => Ok(snapshot),
            UpdateState::Failed { message, .. } => Err(message.clone()),
            UpdateState::Applying { target_version } => Err(format!(
                "an update to v{target_version} is already in progress"
            )),
            state => Err(format!("the server's updater is {state:?}")),
        }
    }

    async fn apply(&mut self, interrupt: &mut Interrupt) -> Applied {
        let request = ApplyUpdateRequest {
            caller_spawn: false,
            gui_env: gui_env(),
        };
        match self.administration.apply_update(request).await {
            Ok(_) => self.wait_for_apply(interrupt).await,
            Err(error) => match error.downcast_ref::<UpdateRefusal>() {
                Some(refusal) if refusal.code == UpdateRefusalCode::ApplyInProgress => {
                    Applied::InProgress(self.target_version())
                }
                _ => Applied::Failed(refusal_message(&error)),
            },
        }
    }
}

/// What a refusal of the Server's updater says, in its own words where they are its own.
fn refusal_message(error: &anyhow::Error) -> String {
    match error.downcast_ref::<UpdateRefusal>() {
        Some(refusal) => refusal.message.clone(),
        None => format!("{error:#}"),
    }
}
