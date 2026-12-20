//! The window's own requests: those of surfaces whose requests have not moved to the runtime, carried out on the run's
//! thread with the managed client and answered as [`shaman_client_runtime::Event::Own`]. The settings view's Providers
//! tab and the onboarding flow use this channel for loopback-only Server administration routes: `/v1/providers`
//! (inventory, ACP Registry, installs, manual definitions) and `PUT /v1/onboarded`; its "Paired peers" use it for
//! `/v1/pairing/peers`.
//!
//! A refusal keeps its kind, so a surface tells a conflict (`409`, such as a Session on the Provider Working) from
//! anything else. Whatever the Server answered, refusal or error, is shown as the plain sentence it said; only a
//! request that never had an answer from the Server says it isn't answering.

use shaman_client_model::{
    connectivity::CHECK_TOTAL_DEADLINE, provider_management::refusal_sentence,
};
use shaman_managed_client::{ManagedClient, ProviderRefusal, ProviderRefusalKind};
use shaman_protocol::{
    AcpChannel, AnswerOfferRequest, IssueInviteRequest, IssuedInvite, LocalConnectivityHeartbeat,
    LocalConnectivitySnapshot, ManualAcpProvider, ManualAcpProviderSaved, PrepareInviteRequest,
    PreparedInvite, ProviderId, ProviderInventory, RedeemInviteRequest, RegistryCatalog,
    RegistryInstall, RegistryInstallRequest, RegistryUpdate, Remote, RemoteConnectionDetailRequest,
    RemoteConnectionDetailResponse, RemoteConnectionDetailStatus, RemoteConnectivitySnapshot,
    RemoteHealth, RemoteNetworkTopologySnapshot, ServingStanding, SessionError, UpdatePeerRequest,
};
use tokio::sync::mpsc::UnboundedSender;

/// What a failed request says when the Server never answered it.
pub const NOT_ANSWERING: &str = "Shaman's server isn't answering.";

/// One of the window's own requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnRequest {
    Providers(ProvidersRequest),
    Peers(PeersRequest),
    Pairing(PairingRequest),
    /// `PUT /v1/onboarded`: marks this machine's own Server onboarded after finishing or skipping Onboarding.
    MarkOnboarded {
        request_id: u64,
    },
    /// `POST /v1/server/identity/rotate`: replaces this machine's identity with a stronger one.
    RotateIdentity {
        request_id: u64,
    },
    /// `GET /v1/pairing/remotes/{remote}/probe`: explicit, user-triggered,
    /// bounded connectivity check (ADR-0124, #1176).
    CheckRemoteConnectivity {
        request_id: u64,
        remote: String,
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
    Providers(ProvidersAnswer),
    Peers(PeersAnswer),
    Pairing(PairingAnswer),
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
        remote: String,
        result: Result<RemoteHealth, ProviderFailure>,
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

/// Pairing review and reverse pair-back offer requests issued from desktop
/// Settings -> Orchestration (#1274, #1292).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingRequest {
    IssueInvite {
        request_id: u64,
        request: IssueInviteRequest,
    },
    PrepareInvite {
        request_id: u64,
        request: PrepareInviteRequest,
    },
    RedeemInvite {
        request_id: u64,
        request: RedeemInviteRequest,
    },
    AnswerOffer {
        request_id: u64,
        id: uuid::Uuid,
        answer: AnswerOfferRequest,
    },
}

/// Answers to [`PairingRequest`]s from this machine's Server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingAnswer {
    InviteIssued {
        request_id: u64,
        result: Result<IssuedInvite, ProviderFailure>,
    },
    InvitePrepared {
        request_id: u64,
        result: Result<PreparedInvite, ProviderFailure>,
    },
    InviteRedeemed {
        request_id: u64,
        result: Result<Remote, ProviderFailure>,
    },
    OfferAnswered {
        request_id: u64,
        id: uuid::Uuid,
        result: Result<(), ProviderFailure>,
    },
}

/// What the settings view asks of this machine's Server about its Peers, each under the request number its answer names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeersRequest {
    /// `PATCH /v1/pairing/peers/{id}`: what the Peer may do here, changed whole or not at all.
    Update {
        request_id: u64,
        peer_id: String,
        request: UpdatePeerRequest,
    },
    /// `PUT /v1/pairing/peers/{id}/network-sharing`: sets this machine's local
    /// sharing choice for an incoming directed pairing without touching its
    /// Grant or resuming a paused Peer (#1291).
    SetNetworkSharing {
        request_id: u64,
        peer_id: String,
        share: bool,
    },
    /// `DELETE /v1/pairing/peers/{id}`.
    Remove { request_id: u64, peer_id: String },
    /// `DELETE /v1/pairing/peers`, which discards whatever Invite stands too.
    RemoveEvery { request_id: u64 },
}

/// Whether what was asked about the Peers was done. What it changed arrives with the Peers the Server tells next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeersAnswer {
    Updated {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
    NetworkSharingSet {
        request_id: u64,
        peer_id: String,
        result: Result<(), ProviderFailure>,
    },
    Removed {
        request_id: u64,
        result: Result<(), ProviderFailure>,
    },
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
    managed: &ManagedClient,
    answers: UnboundedSender<OwnAnswer>,
) {
    let administration = managed.administration();
    let commands = managed.session_commands();
    tokio::spawn(async move {
        let failure = |error: anyhow::Error| ProviderFailure::of(&error);
        match request {
            OwnRequest::MarkOnboarded { request_id } => {
                let result = administration.mark_onboarded().await.map_err(failure);
                let _ = answers.send(OwnAnswer::MarkedOnboarded { request_id, result });
            }
            OwnRequest::RotateIdentity { request_id } => {
                let result = administration
                    .rotate_identity()
                    .await
                    .map(drop)
                    .map_err(failure);
                let _ = answers.send(OwnAnswer::IdentityRotated { request_id, result });
            }
            OwnRequest::CheckRemoteConnectivity { request_id, remote } => {
                let result = match tokio::time::timeout(
                    CHECK_TOTAL_DEADLINE,
                    administration.probe_remote(&remote),
                )
                .await
                {
                    Ok(answer) => answer.map_err(failure),
                    Err(_) => Err(ProviderFailure {
                        kind: None,
                        message: "Connectivity check timed out.".to_owned(),
                    }),
                };
                let _ = answers.send(OwnAnswer::RemoteConnectivityChecked {
                    request_id,
                    remote,
                    result,
                });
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
                let answer = match request {
                    PeersRequest::Update {
                        request_id,
                        peer_id,
                        request,
                    } => PeersAnswer::Updated {
                        request_id,
                        result: administration
                            .update_peer(&peer_id, &request)
                            .await
                            .map(drop)
                            .map_err(failure),
                    },
                    PeersRequest::SetNetworkSharing {
                        request_id,
                        peer_id,
                        share,
                    } => PeersAnswer::NetworkSharingSet {
                        request_id,
                        result: administration
                            .set_peer_network_sharing(&peer_id, share)
                            .await
                            .map(drop)
                            .map_err(failure),
                        peer_id,
                    },
                    PeersRequest::Remove {
                        request_id,
                        peer_id,
                    } => PeersAnswer::Removed {
                        request_id,
                        result: administration.remove_peer(&peer_id).await.map_err(failure),
                    },
                    PeersRequest::RemoveEvery { request_id } => PeersAnswer::Removed {
                        request_id,
                        result: administration
                            .remove_every_peer()
                            .await
                            .map(drop)
                            .map_err(failure),
                    },
                };
                let _ = answers.send(OwnAnswer::Peers(answer));
            }
            OwnRequest::Pairing(request) => {
                let answer = match request {
                    PairingRequest::IssueInvite {
                        request_id,
                        request,
                    } => PairingAnswer::InviteIssued {
                        request_id,
                        result: administration.issue_invite(request).await.map_err(failure),
                    },
                    PairingRequest::PrepareInvite {
                        request_id,
                        request,
                    } => PairingAnswer::InvitePrepared {
                        request_id,
                        result: administration
                            .prepare_invite(request)
                            .await
                            .map_err(failure),
                    },
                    PairingRequest::RedeemInvite {
                        request_id,
                        request,
                    } => PairingAnswer::InviteRedeemed {
                        request_id,
                        result: administration.redeem_invite(request).await.map_err(failure),
                    },
                    PairingRequest::AnswerOffer {
                        request_id,
                        id,
                        answer,
                    } => PairingAnswer::OfferAnswered {
                        request_id,
                        id,
                        result: administration
                            .answer_offer(id, answer)
                            .await
                            .map_err(failure),
                    },
                };
                let _ = answers.send(OwnAnswer::Pairing(answer));
            }
            OwnRequest::Providers(request) => {
                let answer = match request {
                    ProvidersRequest::Read { request_id } => ProvidersAnswer::Read {
                        request_id,
                        result: administration.provider_inventory().await.map_err(failure),
                    },
                    ProvidersRequest::CheckForUpdates { request_id } => {
                        ProvidersAnswer::UpdatesChecked {
                            request_id,
                            result: administration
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
                        result: administration
                            .acp_registry_catalog(refresh)
                            .await
                            .map_err(failure),
                    },
                    ProvidersRequest::Install {
                        request_id,
                        provider,
                        channel,
                    } => ProvidersAnswer::Installed {
                        request_id,
                        result: administration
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
                        result: administration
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
                        result: administration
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
