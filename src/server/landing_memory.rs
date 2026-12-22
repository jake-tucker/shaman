//! What this machine remembers was chosen on the Landing (ADR-0129), held for
//! its own Clients: each hears it once as its lifecycle stream opens, and
//! hands over each choice its reader makes.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tokio::sync::Mutex;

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
    memory: Arc<Mutex<LandingMemory>>,
    repository: StorageRepository,
    redeemer: Redeemer,
}

impl LandingMemoryStore {
    pub(super) async fn load(
        repository: StorageRepository,
        redeemer: Redeemer,
    ) -> Result<Self, StorageError> {
        let store = Self {
            memory: Arc::new(Mutex::new(repository.landing_memory().await?)),
            repository,
            redeemer,
        };
        store.follow_remotes_now().await;
        Ok(store)
    }

    pub(super) async fn current(&self) -> LandingMemory {
        self.memory.lock().await.clone()
    }

    /// Remembers `choice`, answering once it is stored. One that could not be
    /// stored is not held either, so what is told of the memory is what a
    /// restart would find.
    async fn remember(&self, choice: LandingChoice) -> Result<(), NotRemembered> {
        let mut memory = self.memory.lock().await;
        let remotes = self.redeemer.committed_remotes();
        if let Some(LandingMachine::Remote { fingerprint }) = choice.machine()
            && !remotes
                .iter()
                .any(|remote| &remote.fingerprint == fingerprint)
        {
            return Err(NotRemembered::NotPaired);
        }
        let mut next = memory.clone();
        next.remember(choice);
        next.follow_remotes(&remotes);
        self.replace(&mut memory, next)
            .await
            .map_err(NotRemembered::Storage)
    }

    /// Stores `next` over `memory`, where it differs.
    async fn replace(
        &self,
        memory: &mut LandingMemory,
        next: LandingMemory,
    ) -> Result<(), StorageError> {
        if *memory != next {
            self.repository.save_landing_memory(&next).await?;
            *memory = next;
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
        let mut memory = self.memory.lock().await;
        let remotes: Vec<Remote> = self.redeemer.committed_remotes();
        let mut next = memory.clone();
        next.follow_remotes(&remotes);
        if let Err(error) = self.replace(&mut memory, next).await {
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
