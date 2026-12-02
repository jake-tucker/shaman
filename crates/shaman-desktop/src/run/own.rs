//! The window's own requests: those of surfaces whose requests have not moved to the runtime, carried out on the run's
//! thread with the managed client and answered as [`shaman_client_runtime::Event::Own`]. The settings view's
//! Providers tab is the one surface asking any: it reads and sets up the Providers its own Server hosts through the
//! loopback `/v1/providers` routes, which no Peer may ask and the TUI asks through its own requests too.
//!
//! A refusal keeps its kind, so a surface tells a conflict (`409`, such as a Session on the Provider Working) from
//! anything else; what the Server said is shown as a plain sentence. A request that
//! never reached the Server says only that it isn't answering.

use shaman_client_model::provider_management::refusal_sentence;
use shaman_managed_client::{ManagedClient, ProviderRefusal, ProviderRefusalKind};
use shaman_protocol::{ProviderId, ProviderInventory, RegistryInstallRequest, RegistryUpdate};
use tokio::sync::mpsc::UnboundedSender;

/// What a failed request says when the Server never answered it.
pub const NOT_ANSWERING: &str = "Shaman's server isn't answering.";

/// One of the window's own requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnRequest {
    Providers(ProvidersRequest),
}

/// What one of the window's own requests answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnAnswer {
    Providers(ProvidersAnswer),
}

/// What the Providers tab asks of its own Server, each under the request number its answer names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProvidersRequest {
    /// `GET /v1/providers`: every Provider it hosts, as it finds them now.
    Read { request_id: u64 },
    /// `GET /v1/providers/registry?refresh=true`, so what the ACP Registry offers now is what an install's update is
    /// judged by when the Providers are next read.
    CheckForUpdates { request_id: u64 },
    /// Every Provider's Availability looked at again, as the Model picker's refresh does.
    RecheckAvailability { request_id: u64 },
    /// `POST /v1/providers/registry/{id}/update`, on the channel it is installed from.
    Update {
        request_id: u64,
        provider: ProviderId,
    },
    /// `DELETE /v1/providers/registry/{id}`.
    Uninstall {
        request_id: u64,
        provider: ProviderId,
    },
    /// `DELETE /v1/providers/manual/{id}`.
    RemoveManual {
        request_id: u64,
        provider: ProviderId,
    },
}

/// Why a Providers request failed: the kind of refusal the Server answered, where it answered one, and what it said,
/// as plain text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderFailure {
    pub kind: Option<ProviderRefusalKind>,
    pub message: String,
}

impl ProviderFailure {
    /// Whether the Server refused it as in conflict with what it is doing, which may be asked again once settled.
    pub fn is_conflict(&self) -> bool {
        self.kind == Some(ProviderRefusalKind::Conflict)
    }

    fn of(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<ProviderRefusal>() {
            Some(refusal) => Self {
                kind: Some(refusal.kind),
                message: refusal_sentence(&refusal.to_string()),
            },
            None => Self {
                kind: None,
                message: NOT_ANSWERING.to_owned(),
            },
        }
    }
}

/// What a Providers request answered, under the request number it was asked with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProvidersAnswer {
    Read {
        request_id: u64,
        result: Result<ProviderInventory, ProviderFailure>,
    },
    UpdatesChecked {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    AvailabilityRechecked {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    Updated {
        request_id: u64,
        provider: ProviderId,
        result: Result<RegistryUpdate, ProviderFailure>,
    },
    Removed {
        request_id: u64,
        provider: ProviderId,
        result: Result<(), ProviderFailure>,
    },
}

/// Carries `request` out on a task of its own, answering through `answers`.
pub(crate) fn carry_out(
    request: OwnRequest,
    managed: &ManagedClient,
    answers: UnboundedSender<OwnAnswer>,
) {
    let OwnRequest::Providers(request) = request;
    let administration = managed.administration();
    let commands = managed.session_commands();
    tokio::spawn(async move {
        let failure = |error: anyhow::Error| ProviderFailure::of(&error);
        let answer = match request {
            ProvidersRequest::Read { request_id } => ProvidersAnswer::Read {
                request_id,
                result: administration.provider_inventory().await.map_err(failure),
            },
            ProvidersRequest::CheckForUpdates { request_id } => ProvidersAnswer::UpdatesChecked {
                request_id,
                result: administration
                    .acp_registry_catalog(true)
                    .await
                    .map(drop)
                    .map_err(failure),
            },
            ProvidersRequest::RecheckAvailability { request_id } => {
                ProvidersAnswer::AvailabilityRechecked {
                    request_id,
                    result: commands.refresh_models().await.map(drop).map_err(failure),
                }
            }
            ProvidersRequest::Update {
                request_id,
                provider,
            } => ProvidersAnswer::Updated {
                request_id,
                result: administration
                    .update_registry_provider(&provider, &RegistryInstallRequest::default())
                    .await
                    .map_err(failure),
                provider,
            },
            ProvidersRequest::Uninstall {
                request_id,
                provider,
            } => ProvidersAnswer::Removed {
                request_id,
                result: administration
                    .uninstall_registry_provider(&provider)
                    .await
                    .map_err(failure),
                provider,
            },
            ProvidersRequest::RemoveManual {
                request_id,
                provider,
            } => ProvidersAnswer::Removed {
                request_id,
                result: administration
                    .remove_manual_provider(&provider)
                    .await
                    .map_err(failure),
                provider,
            },
        };
        let _ = answers.send(OwnAnswer::Providers(answer));
    });
}
