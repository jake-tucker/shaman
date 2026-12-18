//! What of the runtime's events the model's entrance takes as they stand,
//! written once for every Client that drives
//! [`shaman_client_model::client::ClientModel::apply`] from what the runtime
//! hands it.
//!
//! Most of what the runtime hands out is something a Server said or answered,
//! which the model takes as the same news in its own words. The rest a Client
//! translates itself, since each is answered by something only that Client
//! holds or decides: a listing, by the listing it keeps (the Sidebar's, a
//! picker's); a stream's end, by asking for it again
//! ([`crate::owed::after_stream_ended`]); a Worktree prepared, by where its
//! Landing stands; and the answers of the surfaces still a Client's own. The
//! TUI's `Application` wraps the model with events of its own and does not call
//! this.

use std::time::Instant;

use shaman_client_model::entrance::ClientEvent;

use crate::RuntimeEvent;

/// The model's own event for `event`, at `moment`; or `event` back, where the
/// model's entrance does not take it as it stands.
#[expect(
    clippy::result_large_err,
    reason = "the event handed back is the one handed in, unboxed as the runtime hands it out"
)]
pub fn model_event(event: RuntimeEvent, moment: Instant) -> Result<ClientEvent, RuntimeEvent> {
    Ok(match event {
        RuntimeEvent::Lifecycle(event) => ClientEvent::Lifecycle {
            event: Box::new(event),
            moment,
        },
        // A stream that failed for good says so as its Origin's catalog
        // would, and lands as the catalog's news.
        RuntimeEvent::Catalog { origin, event }
        | RuntimeEvent::SessionStreamFailed { origin, event } => ClientEvent::Catalog {
            origin,
            event: Box::new(event),
            moment,
        },
        RuntimeEvent::Session(event) => ClientEvent::Session { event, moment },
        RuntimeEvent::SessionAttached { snapshot, .. } => {
            ClientEvent::SessionAttached { snapshot, moment }
        }
        RuntimeEvent::SessionAttachFailed { failure, .. } => {
            ClientEvent::SessionAttachFailed(failure)
        }
        RuntimeEvent::SessionCreated(snapshot) => ClientEvent::SessionCreated { snapshot, moment },
        RuntimeEvent::SessionCreationFailed {
            attempt,
            prompt_id,
            code,
            error,
        } => ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id,
            code,
            error,
        },
        RuntimeEvent::PromptAdmitted { session, prompt_id } => {
            ClientEvent::PromptAdmitted { session, prompt_id }
        }
        RuntimeEvent::PromptAdmissionFailed {
            session,
            prompt_id,
            error,
        } => ClientEvent::PromptAdmissionFailed {
            session,
            prompt_id,
            error,
        },
        RuntimeEvent::LandingAgentSelectionConfirmed(selection) => {
            ClientEvent::LandingAgentSelectionConfirmed(selection)
        }
        RuntimeEvent::LandingAgentSelectionConfirmationFailed(error) => {
            ClientEvent::LandingAgentSelectionConfirmationFailed(error)
        }
        RuntimeEvent::AgentSelectionUpdated {
            operation_id,
            selection,
        } => ClientEvent::AgentSelectionUpdated {
            operation_id,
            selection,
        },
        RuntimeEvent::AgentSelectionUpdateFailed {
            operation_id,
            error,
        } => ClientEvent::AgentSelectionUpdateFailed {
            operation_id,
            error,
        },
        RuntimeEvent::SessionMoved { session, outcome } => {
            ClientEvent::SessionMoved { session, outcome }
        }
        RuntimeEvent::SessionMoveFailed { session, error } => {
            ClientEvent::SessionMoveFailed { session, error }
        }
        RuntimeEvent::SessionSettled { session } => ClientEvent::SessionSettled { session },
        RuntimeEvent::PromptCancelFailed {
            session,
            prompt_id,
            error,
        } => ClientEvent::PromptCancelFailed {
            session,
            prompt_id,
            error,
        },
        RuntimeEvent::SessionOperationFailed { asked_from, error } => {
            ClientEvent::SessionOperationFailed { asked_from, error }
        }
        RuntimeEvent::FileChangeDiffsRead {
            session,
            activity_id,
            revision,
            result,
        } => ClientEvent::FileChangeDiffsRead {
            session,
            activity_id,
            revision,
            result,
        },
        RuntimeEvent::ApprovalSubmissionReconciled {
            session,
            id,
            snapshot,
            error,
        } => ClientEvent::ApprovalSubmissionReconciled {
            session,
            id,
            snapshot,
            error,
            moment,
        },
        RuntimeEvent::QuestionnaireSubmissionReconciled {
            session,
            id,
            snapshot,
            error,
        } => ClientEvent::QuestionnaireSubmissionReconciled {
            session,
            id,
            snapshot,
            error,
            moment,
        },
        RuntimeEvent::ReconnectingElapsed(origin) => ClientEvent::ReconnectingElapsed(origin),
        RuntimeEvent::GraceElapsed(origin) => ClientEvent::GraceElapsed(origin),
        RuntimeEvent::Tick => ClientEvent::Tick(moment),
        RuntimeEvent::OpeningLoadingDelayElapsed => ClientEvent::OpeningLoadingDelayElapsed(moment),
        RuntimeEvent::SubagentTree { through, event } => {
            ClientEvent::SubagentTree { through, event }
        }
        RuntimeEvent::TreeLoadingDelayElapsed => ClientEvent::TreeLoadingDelayElapsed,
        RuntimeEvent::NotificationHoldElapsed => ClientEvent::NotificationHoldElapsed(moment),
        other => return Err(other),
    })
}
