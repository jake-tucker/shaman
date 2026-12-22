//! The window's own requests: those of surfaces whose requests have not moved to the runtime, carried out on the run's
//! thread with the managed client and answered as [`shaman_client_runtime::Event::Own`]. The settings view's Providers
//! tab and the onboarding flow use this channel for loopback-only Server administration routes: `/v1/providers`
//! (inventory, ACP Registry, installs, manual definitions) and `PUT /v1/onboarded`; its "Paired peers" use it for
//! `/v1/pairing/peers`.
//!
//! A refusal keeps its kind, so a surface tells a conflict (`409`, such as a Session on the Provider Working) from
//! anything else. Whatever the Server answered, refusal or error, is shown as the plain sentence it said; only a
//! request that never had an answer from the Server says it isn't answering.

use shaman_client_model::provider_management::refusal_sentence;
use shaman_managed_client::{ProviderRefusal, ProviderRefusalKind};
use shaman_protocol::{
    AcpChannel, LocalConnectivityHeartbeat, LocalConnectivitySnapshot, ManualAcpProvider,
    ManualAcpProviderSaved, ProviderId, ProviderInventory, RegistryCatalog, RegistryInstall,
    RegistryInstallRequest, RegistryUpdate, RemoteConnectionDetailRequest,
    RemoteConnectionDetailResponse, RemoteConnectionDetailStatus, RemoteConnectivitySnapshot,
    RemoteHealth, RemoteNetworkTopologySnapshot, ServingStanding, SessionError,
};

/// What a failed request says when the Server never answered it.
pub const NOT_ANSWERING: &str = "Shaman's server isn't answering.";

/// One of the window's own requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnRequest {
    IssueInvite(uuid::Uuid, Box<shaman_protocol::IssueInviteRequest>),
    ClaimOffer(uuid::Uuid),
    WithdrawOffer(uuid::Uuid),
    AnswerOffer(uuid::Uuid, shaman_protocol::AnswerOfferRequest),
    ClaimLogin(String, uuid::Uuid),
    Providers(ProvidersRequest),
    Peers(PeersRequest),
    /// `PUT /v1/onboarded`: marks this machine's own Server onboarded after finishing or skipping Onboarding.
    MarkOnboarded {
        request_id: u64,
    },
    /// `POST /v1/server/identity/rotate`: replaces this machine's identity with a stronger one.
    RotateIdentity {
        review: [u8; 32],
        request_id: u64,
    },
    /// `GET /v1/pairing/remotes/{remote}/probe`: explicit, user-triggered,
    /// bounded connectivity check (ADR-0124, #1176).
    CheckRemoteConnectivity {
        request_id: u64,
        remote: String,
    },
    /// Asks a Remote chosen for new Sessions to begin on how it stands now, one side having been too old for the other
    /// when last heard of.
    AskChosenRemote {
        remote: String,
        fingerprint: String,
    },
    /// Passive local loopback read of `GET /v1/pairing/serving` and
    /// `GET /v1/pairing/connectivity/snapshot` (never dials peers or relays;
    /// ADR-0124, #1190, #1278).
    ReadPassiveServingDiagnostics {
        request_id: u64,
    },
    /// Subscribes to the passive authenticated loopback SSE stream
    /// `GET /v1/pairing/connectivity/events` shared across open network map
    /// windows (`#1278`).
    SubscribeLocalConnectivity,
    /// Re-establishes the shared loopback connectivity SSE stream to obtain a
    /// fresh coherent snapshot after a revision gap or 30 s stall (`#1280`).
    ResnapshotLocalConnectivity,
    /// Cancels the shared loopback connectivity SSE stream when the last
    /// network map window closes (`#1278`).
    UnsubscribeLocalConnectivity,
    /// `PUT /v1/pairing/remotes/{remote}/network-sharing`: sets this machine's
    /// local sharing choice for an outgoing directed pairing without dialling
    /// (#1291).
    SetRemoteNetworkSharing {
        request_id: u64,
        remote: String,
        share: bool,
    },
    /// `POST /v1/pairing/network/remote-topology/connection-details`: explicitly
    /// fetches identifying network details for one currently disclosed remote
    /// connection via its temporary scoped opaque reference (`#1298`).
    FetchRemoteConnectionDetails {
        request_id: u64,
        request: RemoteConnectionDetailRequest,
    },
}

/// Standing half of a passive loopback diagnostics answer, separating
/// "standing was not requested" (e.g. post-connectivity-check refresh) from
/// "standing refresh failed" (which withdraws stale discovery groups; `#1286`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PassiveStandingUpdate {
    /// Standing was not requested by this update; preserve existing standing/discovery.
    Unchanged,
    /// Passive loopback standing read succeeded.
    Loaded(ServingStanding),
    /// Passive loopback standing refresh failed; withdraw stale local discovery associations.
    Failed,
}

/// What one of the window's own requests answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnAnswer {
    InviteIssued(uuid::Uuid, shaman_client_model::invite_ways::IssueResult),
    OfferClaim(uuid::Uuid, bool),
    OfferWithdrawn(uuid::Uuid, Option<String>),
    OfferAnswered(uuid::Uuid, Option<String>),
    LoginClaim(String, uuid::Uuid, bool),
    Providers(ProvidersAnswer),
    Peers(PeersAnswer),
    MarkedOnboarded {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    IdentityRotated {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    RemoteConnectivityChecked {
        request_id: u64,
        result: Result<RemoteHealth, ProviderFailure>,
    },
    /// The Remote [`OwnRequest::AskChosenRemote`] asks answered as of the status `answered`, or could not be asked.
    ChosenRemoteAnswered {
        fingerprint: String,
        answered: Option<shaman_protocol::RemoteStatus>,
    },
    PassiveServingDiagnosticsRead {
        /// Request ID fencing passive standing/discovery updates (`None` when standing is `Unchanged`).
        standing_request_id: Option<u64>,
        /// Request ID fencing passive connectivity updates (`None` for fresh post-check follow-ups).
        connectivity_request_id: Option<u64>,
        standing: PassiveStandingUpdate,
        connectivity: Vec<RemoteConnectivitySnapshot>,
        local_snapshot: Option<LocalConnectivitySnapshot>,
    },
    /// Coherent revisioned local connectivity snapshot delivered by the
    /// passive loopback SSE stream (`#1278`).
    LocalConnectivityUpdated {
        snapshot: LocalConnectivitySnapshot,
    },
    /// Local delivery heartbeat confirming loopback stream continuity only;
    /// never refreshes peer or backup evidence ages (`#1280`).
    LocalConnectivityHeartbeat {
        heartbeat: LocalConnectivityHeartbeat,
    },
    /// The passive loopback connectivity SSE stream dropped or errored; the
    /// window must withdraw live connection claims until a fresh snapshot
    /// arrives after reconnect (`#1278`).
    LocalConnectivityStreamLost,
    /// Coherent revisioned remote network topology & source coverage snapshot
    /// delivered by the loopback SSE stream (`#1295`).
    RemoteTopologyUpdated {
        snapshot: RemoteNetworkTopologySnapshot,
    },
    /// The loopback remote topology SSE stream dropped or errored; the window
    /// must immediately purge remote observations until a fresh snapshot
    /// arrives (`#1295`).
    RemoteTopologyStreamLost,
    RemoteNetworkSharingSet {
        request_id: u64,
        remote: String,
        result: Result<(), ProviderFailure>,
    },
    /// Answer to [`OwnRequest::FetchRemoteConnectionDetails`] (`#1298`),
    /// fenced by `request_id` so late replies after leaving inspection,
    /// Back navigation, replacement, withdrawal, or stream loss are dropped.
    RemoteConnectionDetailsLoaded {
        request_id: u64,
        response: RemoteConnectionDetailResponse,
    },
}

pub type PeersRequest = shaman_client_model::access::PeerAsk<u64>;
pub type PeersAnswer = shaman_client_model::access::PeerAnswer<u64, ProviderFailure>;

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
    /// `GET /v1/providers/registry`, afresh where `refresh` asks, for the ACP Registry browser.
    ReadRegistry { request_id: u64, refresh: bool },
    /// `POST /v1/providers/registry/{id}/install`, through `channel` where the reader chose one.
    Install {
        request_id: u64,
        provider: ProviderId,
        channel: Option<AcpChannel>,
    },
    /// `POST /v1/providers/registry/{id}/update`, through `channel` where the reader chose one, else on the channel
    /// it is installed from.
    Update {
        request_id: u64,
        provider: ProviderId,
        channel: Option<AcpChannel>,
    },
    /// `PUT /v1/providers/manual/{id}`: a definition by hand, new or edited. Its `env` values go to the Server
    /// alone; this request's `Debug` names them by their names (`AcpEnv`'s own).
    DefineManual {
        request_id: u64,
        provider: ProviderId,
        definition: ManualAcpProvider,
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

    /// What `error` says: a Provider route's refusal with its kind, any other answer the Server gave in its own
    /// words, and else that it never answered.
    pub(crate) fn of(error: &anyhow::Error) -> Self {
        if let Some(refusal) = error.downcast_ref::<ProviderRefusal>() {
            return Self {
                kind: Some(refusal.kind),
                message: refusal_sentence(&refusal.to_string()),
            };
        }
        let answered = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<SessionError>());
        Self {
            kind: None,
            message: answered.map_or_else(
                || NOT_ANSWERING.to_owned(),
                |answer| refusal_sentence(&answer.message),
            ),
        }
    }
}

/// How the ACP Registry was read for a check for updates: afresh, or, where it could not be reached, as last read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogRead {
    Fresh,
    Stale,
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
        result: Result<CatalogRead, ProviderFailure>,
    },
    AvailabilityRechecked {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    RegistryRead {
        request_id: u64,
        result: Result<RegistryCatalog, ProviderFailure>,
    },
    Installed {
        request_id: u64,
        provider: ProviderId,
        result: Result<RegistryInstall, ProviderFailure>,
    },
    ManualDefined {
        request_id: u64,
        result: Result<Box<ManualAcpProviderSaved>, ProviderFailure>,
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
    context: shaman_client_runtime::OwnRequestContext<'_, OwnAnswer>,
) {
    if let OwnRequest::ClaimOffer(id) = request {
        context.claim_offer_notice(id, OwnAnswer::OfferClaim);
        return;
    }
    if let OwnRequest::WithdrawOffer(id) = request {
        context.withdraw_offer(id, OwnAnswer::OfferWithdrawn);
        return;
    }
    if let OwnRequest::AnswerOffer(id, answer) = request {
        context.answer_offer(id, answer, OwnAnswer::OfferAnswered);
        return;
    }
    if let OwnRequest::ClaimLogin(address, lapse) = request {
        context.claim_login_notice(address, lapse, OwnAnswer::LoginClaim);
        return;
    }
    let administration = context.access_commands();
    let commands = context.managed.session_commands();
    let answers = context.access_answers();
    let other = context.answers();
    let general = context.managed.administration();
    tokio::spawn(async move {
        let failure = |error: anyhow::Error| ProviderFailure::of(&error);
        match request {
            OwnRequest::IssueInvite(id, request) => {
                let result =
                    shaman_client_runtime::access::issue_invite(&administration, *request).await;
                let _ = answers.send(OwnAnswer::InviteIssued(id, result));
            }
            OwnRequest::ClaimOffer(..)
            | OwnRequest::WithdrawOffer(..)
            | OwnRequest::AnswerOffer(..)
            | OwnRequest::ClaimLogin(..) => unreachable!(),
            OwnRequest::MarkOnboarded { request_id } => {
                let result = general.mark_onboarded().await.map_err(failure);
                let _ = other.send(OwnAnswer::MarkedOnboarded { request_id, result });
            }
            OwnRequest::RotateIdentity { request_id, review } => {
                let result =
                    shaman_client_runtime::access::replace_identity(&administration, Some(review))
                        .await
                        .map_err(failure);
                let _ = answers.send(OwnAnswer::IdentityRotated { request_id, result });
            }
            OwnRequest::AskChosenRemote {
                remote,
                fingerprint,
            } => {
                let answered =
                    shaman_client_runtime::access::ask_chosen_remote(&administration, &remote)
                        .await;
                let _ = answers.send(OwnAnswer::ChosenRemoteAnswered {
                    fingerprint,
                    answered,
                });
            }
            OwnRequest::CheckRemoteConnectivity { request_id, remote } => {
                let result =
                    shaman_client_runtime::access::check_connectivity(&administration, &remote)
                        .await
                        .map_err(failure);
                let _ = answers.send(OwnAnswer::RemoteConnectivityChecked { request_id, result });
                if let Ok(local_snapshot) = administration.local_connectivity_snapshot().await {
                    let connectivity = local_snapshot.remotes.clone();
                    let _ = answers.send(OwnAnswer::PassiveServingDiagnosticsRead {
                        standing_request_id: None,
                        connectivity_request_id: None,
                        standing: PassiveStandingUpdate::Unchanged,
                        connectivity,
                        local_snapshot: Some(local_snapshot),
                    });
                } else if let Ok(connectivity) = administration.remote_connectivity().await {
                    let _ = answers.send(OwnAnswer::PassiveServingDiagnosticsRead {
                        standing_request_id: None,
                        connectivity_request_id: None,
                        standing: PassiveStandingUpdate::Unchanged,
                        connectivity,
                        local_snapshot: None,
                    });
                }
            }
            OwnRequest::ReadPassiveServingDiagnostics { request_id } => {
                let standing = match administration.serving_standing().await {
                    Ok(standing) => PassiveStandingUpdate::Loaded(standing),
                    Err(_) => PassiveStandingUpdate::Failed,
                };
                let local_snapshot = administration.local_connectivity_snapshot().await.ok();
                let connectivity = match &local_snapshot {
                    Some(snap) => snap.remotes.clone(),
                    None => administration
                        .remote_connectivity()
                        .await
                        .ok()
                        .unwrap_or_default(),
                };
                let _ = answers.send(OwnAnswer::PassiveServingDiagnosticsRead {
                    standing_request_id: Some(request_id),
                    connectivity_request_id: Some(request_id),
                    standing,
                    connectivity,
                    local_snapshot,
                });
            }
            OwnRequest::SubscribeLocalConnectivity
            | OwnRequest::ResnapshotLocalConnectivity
            | OwnRequest::UnsubscribeLocalConnectivity => {}
            OwnRequest::SetRemoteNetworkSharing {
                request_id,
                remote,
                share,
            } => {
                let result = administration
                    .set_remote_network_sharing(&remote, share)
                    .await
                    .map(drop)
                    .map_err(failure);
                let _ = answers.send(OwnAnswer::RemoteNetworkSharingSet {
                    request_id,
                    remote,
                    result,
                });
            }
            OwnRequest::FetchRemoteConnectionDetails {
                request_id,
                request,
            } => {
                let response = administration
                    .local_remote_connection_details(request)
                    .await
                    .unwrap_or(RemoteConnectionDetailResponse {
                        status: RemoteConnectionDetailStatus::Unavailable,
                        detail: None,
                    });
                let _ = answers.send(OwnAnswer::RemoteConnectionDetailsLoaded {
                    request_id,
                    response,
                });
            }
            OwnRequest::Peers(request) => {
                let answer =
                    shaman_client_runtime::access::answer_peer(&administration, request, failure)
                        .await;
                let _ = answers.send(OwnAnswer::Peers(answer));
            }
            OwnRequest::Providers(request) => {
                let answer = match request {
                    ProvidersRequest::Read { request_id } => ProvidersAnswer::Read {
                        request_id,
                        result: general.provider_inventory().await.map_err(failure),
                    },
                    ProvidersRequest::CheckForUpdates { request_id } => {
                        ProvidersAnswer::UpdatesChecked {
                            request_id,
                            result: general
                                .acp_registry_catalog(true)
                                .await
                                .map(|catalog| {
                                    if catalog.stale {
                                        CatalogRead::Stale
                                    } else {
                                        CatalogRead::Fresh
                                    }
                                })
                                .map_err(failure),
                        }
                    }
                    ProvidersRequest::RecheckAvailability { request_id } => {
                        ProvidersAnswer::AvailabilityRechecked {
                            request_id,
                            result: commands.refresh_models().await.map(drop).map_err(failure),
                        }
                    }
                    ProvidersRequest::ReadRegistry {
                        request_id,
                        refresh,
                    } => ProvidersAnswer::RegistryRead {
                        request_id,
                        result: general.acp_registry_catalog(refresh).await.map_err(failure),
                    },
                    ProvidersRequest::Install {
                        request_id,
                        provider,
                        channel,
                    } => ProvidersAnswer::Installed {
                        request_id,
                        result: general
                            .install_registry_provider(
                                &provider,
                                &RegistryInstallRequest { channel },
                            )
                            .await
                            .map_err(failure),
                        provider,
                    },
                    ProvidersRequest::Update {
                        request_id,
                        provider,
                        channel,
                    } => ProvidersAnswer::Updated {
                        request_id,
                        result: general
                            .update_registry_provider(
                                &provider,
                                &RegistryInstallRequest { channel },
                            )
                            .await
                            .map_err(failure),
                        provider,
                    },
                    ProvidersRequest::DefineManual {
                        request_id,
                        provider,
                        definition,
                    } => ProvidersAnswer::ManualDefined {
                        request_id,
                        result: general
                            .define_manual_provider(&provider, &definition)
                            .await
                            .map(Box::new)
                            .map_err(failure),
                    },
                    ProvidersRequest::Uninstall {
                        request_id,
                        provider,
                    } => ProvidersAnswer::Removed {
                        request_id,
                        result: general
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
                        result: general
                            .remove_manual_provider(&provider)
                            .await
                            .map_err(failure),
                        provider,
                    },
                };
                let _ = other.send(OwnAnswer::Providers(answer));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use shaman_protocol::SessionErrorCode;

    use super::*;

    #[test]
    fn a_failure_says_what_the_server_answered_and_only_a_lost_request_says_it_isnt_answering() {
        let answered = anyhow::Error::new(SessionError::new(
            SessionErrorCode::Other,
            "every provider is being read already",
        ))
        .context("refreshing models");
        assert_eq!(
            ProviderFailure::of(&answered),
            ProviderFailure {
                kind: None,
                message: "Every provider is being read already.".to_owned(),
            }
        );
        let lost = anyhow::anyhow!("connection refused");
        assert_eq!(ProviderFailure::of(&lost).message, NOT_ANSWERING);
    }
}
