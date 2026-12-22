//! What this machine remembers was chosen on the Landing (ADR-0129), held for
//! its own Clients: each hears it once as its lifecycle stream opens, and
//! hands over each choice its reader makes.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tokio::sync::{Mutex, watch};

use super::{AppState, decode_session_command, session_error_response};
use crate::{
    pairing::Redeemer,
    protocol::{LandingChoice, LandingMachine, LandingMemory, Remote, SessionErrorCode},
    storage::{StorageError, StorageRepository},
};

/// Why a choice was not remembered.
enum NotRemembered {
    /// It names a Remote this machine is not paired with, or no longer.
    NotPaired,
    Storage(StorageError),
}

/// The Landing's memory, in step with storage and with the Remotes this
/// machine is paired with.
#[derive(Clone)]
pub(super) struct LandingMemoryStore {
    memory: Arc<watch::Sender<LandingMemory>>,
    /// Held across each change, from reading what it changes until it is
    /// stored, so storage takes them in the order they were made.
    changing: Arc<Mutex<()>>,
    repository: StorageRepository,
    redeemer: Redeemer,
}

impl LandingMemoryStore {
    pub(super) async fn load(
        repository: StorageRepository,
        redeemer: Redeemer,
    ) -> Result<Self, StorageError> {
        let store = Self {
            memory: Arc::new(watch::Sender::new(repository.landing_memory().await?)),
            changing: Arc::default(),
            repository,
            redeemer,
        };
        store.follow_remotes_now().await;
        Ok(store)
    }

    /// What is remembered, as storage has it.
    pub(super) fn current(&self) -> LandingMemory {
        self.memory.borrow().clone()
    }

    /// Remembers `choice`, answering once it is stored. One that could not be
    /// stored is not held either, so what is told of the memory is what a
    /// restart would find. It runs to its end whatever becomes of who asked:
    /// a Client may quit with it on its way.
    async fn remember(&self, choice: LandingChoice) -> Result<(), NotRemembered> {
        let store = self.clone();
        tokio::spawn(async move { store.change(Some(choice)).await })
            .await
            .unwrap_or_else(|error| {
                Err(NotRemembered::Storage(StorageError::WriteLandingMemory(
                    error.to_string(),
                )))
            })
    }

    /// Brings the memory in step with the Remotes, and with `choice` where one
    /// was made.
    async fn change(&self, choice: Option<LandingChoice>) -> Result<(), NotRemembered> {
        let _changing = self.changing.lock().await;
        let remotes: Vec<Remote> = self.redeemer.committed_remotes();
        if let Some(LandingMachine::Remote { fingerprint }) =
            choice.as_ref().and_then(LandingChoice::machine)
            && !remotes
                .iter()
                .any(|remote| &remote.fingerprint == fingerprint)
        {
            return Err(NotRemembered::NotPaired);
        }
        let held = self.current();
        let mut next = held.clone();
        if let Some(choice) = choice {
            next.remember(choice);
        }
        next.follow_remotes(&remotes);
        if next != held {
            self.repository
                .save_landing_memory(&next)
                .await
                .map_err(NotRemembered::Storage)?;
            self.memory.send_replace(next);
        }
        Ok(())
    }

    /// Follows every Remote gained, renamed or removed, whatever does it, for
    /// as long as the Redeemer runs.
    pub(super) async fn follow_remotes(self) {
        let mut changes = self.redeemer.listing_changes();
        // What changed before this was watching is read on the first turn.
        changes.mark_changed();
        while changes.changed().await.is_ok() {
            self.follow_remotes_now().await;
        }
    }

    async fn follow_remotes_now(&self) {
        if let Err(NotRemembered::Storage(error)) = self.change(None).await {
            tracing::warn!("could not bring what the landing remembers up to date: {error}");
        }
    }
}

/// Remembers one choice made on the Landing of a Client of this machine. It is
/// remembered as it was made: a Remote may offer a Model this Server does not,
/// so an Agent Selection is not held to this Server's own catalog.
pub(super) async fn remember_landing_choice(
    State(state): State<AppState>,
    request: Request,
) -> Response {
    let choice =
        match decode_session_command::<LandingChoice>(&state, request, "Landing choice").await {
            Ok(choice) => choice,
            Err(response) => return response,
        };
    match state.landing_memory.remember(choice).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(NotRemembered::NotPaired) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::RemoteNotFound,
            "This machine is not paired with that remote",
        ),
        Err(NotRemembered::Storage(error)) => {
            tracing::warn!("{error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;

    use super::*;
    use crate::{
        pairing::{PairingProtocol, RedeemerTimings},
        protocol::{LandingWorkspace, WorkspaceId},
    };

    fn chosen(name: &str) -> LandingChoice {
        LandingChoice::Workspace(LandingWorkspace {
            machine: LandingMachine::ThisMachine,
            workspace_id: WorkspaceId(name.to_owned()),
            path: name.into(),
        })
    }

    /// A Client quits with its choice on its way, and what is told of the
    /// memory still comes to what storage holds.
    #[tokio::test]
    async fn a_choice_whose_client_quits_is_remembered_all_the_same() {
        let directory = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(directory.path()).await.unwrap();
        let redeemer = Redeemer::new(
            directory.path(),
            PairingProtocol::CURRENT,
            Arc::new(crate::pairing::GivenIdentity(
                crate::pairing::IdentityMaterial::fresh(),
            )),
            RedeemerTimings::default(),
        )
        .unwrap();
        let store = LandingMemoryStore::load(repository.clone(), redeemer)
            .await
            .unwrap();

        // Asked, then dropped before it could be answered.
        assert!(store.remember(chosen("quit")).now_or_never().is_none());

        tokio::time::timeout(Duration::from_secs(20), async {
            while store.current().workspaces.is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("it is remembered though nobody waits on it");
        assert_eq!(repository.landing_memory().await.unwrap(), store.current());
    }
}
