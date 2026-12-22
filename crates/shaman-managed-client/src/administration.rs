//! A Client's administration of its own Server: its Settings and Onboarding,
//! where a Client with no directory of its own opens, the Pairings it serves
//! and redeems, the Relays it keeps, and its updater. None of it is anything a
//! Peer may ask, so it is never sent for an Origin: it is sent to the
//! local Server the descriptor names, with that Server's token.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::watch;

use crate::protocol::{
    AddRelayRequest, ForgeAdministration, ForgeHostConfig, ForgeHostDiagnostics, ForgeTokenCheck,
    ForgeTokenRequest, InvitePreview, IssueInviteRequest, IssuedInvite, ManualAcpProvider,
    ManualAcpProviderSaved, Peer, PeersRemoved, PrepareInviteRequest, PreparedInvite,
    PreviewInviteRequest, ProviderId, ProviderInventory, RedeemInviteRequest, RegistryCatalog,
    RegistryCatalogQuery, RegistryInstall, RegistryInstallRequest, RegistryUpdate, Relay,
    RelayListing, RelayLogin, RelayMachines, RelayRemoval, RelayServeThroughRequest, Remote,
    RemoteHealth, RemoteRemoval, RuntimeDescriptor, SetNetworkSharingRequest, SetRemoteIconRequest,
    SettingMutation, SettingsSnapshot, UpdatePeerRequest,
};

use crate::protocol::interactive_pairing::{
    CancelInteractiveRequest, INTERACTIVE_DESKTOP_EVENT, INTERACTIVE_LAPTOP_EVENT,
    InteractiveDesktopCancelAnswer, InteractiveDesktopState, InteractiveDesktopSubmitAnswer,
    InteractiveLaptopCancelAnswer, InteractiveLaptopState, InteractiveLaptopSubmitAnswer,
    InteractivePairingStatus, OpenInteractiveDesktopRequest, StartInteractiveLaptopRequest,
    SubmitInteractiveCodeRequest,
};
use crate::protocol::update::{
    ApplyUpdateRequest, ApplyUpdateResponse, ReleaseNotesResponse, RollbackNoticeClaim,
    RollbackNoticeClaimRequest, SnoozeRequest, UpdateRefusal, UpdateSnapshot,
};
use crate::protocol::wsl::{
    WslIdentityConsentDecision, WslPairBackRequest, WslPairBackResponse, WslSetupRequest,
    WslSetupStartResponse, WslSnapshot, WslStatusQuery, WslUpdateRequest, WslUpdateResponse,
};

use shaman_client::{
    TransportResponse, decode_api_error, decode_api_response, decode_empty_api_response,
};

use super::loopback::response_of;
use crate::provider_refusal::{decode_empty_provider_response, decode_provider_response};

/// The administration of the local Server the descriptor names.
#[derive(Clone)]
pub struct Administration {
    http: reqwest::Client,
    descriptor: Option<watch::Receiver<RuntimeDescriptor>>,
}

impl Administration {
    pub fn new(http: reqwest::Client, descriptor: watch::Receiver<RuntimeDescriptor>) -> Self {
        Self {
            http,
            descriptor: Some(descriptor),
        }
    }

    /// Access operations must fail locally if the descriptor already belongs
    /// to a different run. An ordinary failure also releases the caller's UI.
    pub(crate) fn for_run(
        http: reqwest::Client,
        descriptor: RuntimeDescriptor,
        run: Option<uuid::Uuid>,
    ) -> Self {
        let descriptor =
            (Some(descriptor.identity.instance_id) == run).then(|| watch::channel(descriptor).1);
        Self { http, descriptor }
    }

    pub async fn mutate_setting(&self, mutation: SettingMutation) -> Result<SettingsSnapshot> {
        self.post(&["settings"], &mutation, "Setting mutation command")
            .await
    }

    pub async fn mark_onboarded(&self) -> Result<()> {
        let response = self
            .send(reqwest::Method::PUT, &["onboarded"], None::<&()>)
            .await
            .context("send the mark that this Server is onboarded")?;
        decode_empty_api_response(response, "Onboarding mark").await
    }

    /// Hands over a choice made on the Landing for this machine to remember.
    pub async fn remember_landing_choice(
        &self,
        choice: &crate::protocol::LandingChoice,
    ) -> Result<()> {
        let response = self
            .send(reqwest::Method::PUT, &["landing-memory"], Some(choice))
            .await
            .context("send a landing choice")?;
        decode_empty_api_response(response, "Landing choice").await
    }

    /// The Workspace most recently worked in on this Server, or `request`'s
    /// fallback where none can be opened: where a Client with no directory of
    /// its own to begin in opens. Only a Client's own Server is asked, since
    /// such a Client opens with its Landing there.
    pub async fn recent_workspace(
        &self,
        request: crate::protocol::RecentWorkspaceRequest,
    ) -> Result<crate::protocol::ResolvedWorkspace> {
        self.post(
            &["workspaces", "recent"],
            &request,
            "Recent Workspace resolution command",
        )
        .await
    }

    pub async fn issue_invite(&self, request: IssueInviteRequest) -> Result<IssuedInvite> {
        self.post(&["pairing", "invites"], &request, "Invite issuance command")
            .await
    }

    pub async fn prepare_serving(&self) -> Result<crate::protocol::ServingPreparation> {
        self.post(&["pairing", "serving"], &(), "Serving preparation command")
            .await
    }

    pub async fn prepare_reviewed_serving(
        &self,
        review: &crate::protocol::ServingReview,
    ) -> Result<crate::protocol::ServingPreparation> {
        self.post(
            &["pairing", "serving"],
            review,
            "Serving preparation command",
        )
        .await
    }

    /// Enables host-only WSL serving in channel-local `data_dir` state and
    /// turns Serving on where it is off (loopback administration only).
    pub async fn enable_wsl_serving(
        &self,
        request: crate::protocol::EnableWslServingRequest,
    ) -> Result<crate::protocol::EnableWslServingResponse> {
        self.post(
            &["pairing", "serving", "wsl"],
            &request,
            "WSL serving enable command",
        )
        .await
    }

    pub async fn serving_standing(&self) -> Result<crate::protocol::ServingStanding> {
        self.get(&["pairing", "serving"], "Serving standing").await
    }

    /// Passive local snapshot of per-remote connectivity observations, active
    /// paths, overlapping connections, check ages, and bounded redacted
    /// history (ADR-0124, #1190).
    pub async fn remote_connectivity(
        &self,
    ) -> Result<Vec<crate::protocol::RemoteConnectivitySnapshot>> {
        self.get(&["pairing", "connectivity"], "Remote connectivity details")
            .await
    }

    /// Coherent passive local snapshot of all live authenticated connections
    /// (outbound and inbound, idle and draining) plus per-remote connectivity
    /// details (`#1278`).
    pub async fn local_connectivity_snapshot(
        &self,
    ) -> Result<crate::protocol::LocalConnectivitySnapshot> {
        self.get(
            &["pairing", "connectivity", "snapshot"],
            "Local connectivity snapshot",
        )
        .await
    }

    /// Subscribes to the passive authenticated loopback SSE stream of coherent
    /// revisioned [`crate::protocol::LocalConnectivitySnapshot`] updates
    /// (`#1278`).
    pub async fn local_connectivity_events(&self) -> Result<LocalConnectivityStream> {
        let response = self
            .send(
                reqwest::Method::GET,
                &["pairing", "connectivity", "events"],
                Option::<&()>::None,
            )
            .await
            .context("open local connectivity events stream")?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Local connectivity events").await);
        }
        Ok(LocalConnectivityStream::from_response(response))
    }

    /// Passively reads this machine's current aggregated remote network
    /// topology reports and source coverage over existing outgoing connections
    /// (`#1295`).
    pub async fn local_remote_topology_snapshot(
        &self,
    ) -> Result<crate::protocol::RemoteNetworkTopologySnapshot> {
        self.get(
            &["pairing", "network", "remote-topology"],
            "Remote network topology snapshot",
        )
        .await
    }

    /// Subscribes to the loopback SSE stream of coherent revisioned
    /// [`crate::protocol::RemoteNetworkTopologySnapshot`] updates (`#1295`).
    /// Dropping the returned stream cancels all remote reporter subscriptions
    /// and clears remotely obtained state.
    pub async fn local_remote_topology_events(&self) -> Result<RemoteNetworkTopologyStream> {
        let response = self
            .send(
                reqwest::Method::GET,
                &["pairing", "network", "remote-topology", "events"],
                Option::<&()>::None,
            )
            .await
            .context("open remote network topology events stream")?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Remote network topology events").await);
        }
        Ok(RemoteNetworkTopologyStream::from_response(response))
    }

    /// Requests on-demand identifying network details for one currently
    /// disclosed remote connection over an existing outgoing connection via the
    /// local Server's shared topology hub (`#1298`).
    pub async fn local_remote_connection_details(
        &self,
        request: crate::protocol::RemoteConnectionDetailRequest,
    ) -> Result<crate::protocol::RemoteConnectionDetailResponse> {
        self.post(
            &[
                "pairing",
                "network",
                "remote-topology",
                "connection-details",
            ],
            &request,
            "Remote connection details",
        )
        .await
    }

    pub async fn offer_invite(
        &self,
        request: crate::protocol::OfferInviteRequest,
    ) -> Result<crate::protocol::InviteOfferAnswer> {
        self.post(
            &["pairing", "invites", "offered"],
            &request,
            "Invite issuance command",
        )
        .await
    }

    /// Reads whether `interactive_pairing` is currently enabled on this Server.
    pub async fn interactive_pairing_status(&self) -> Result<InteractivePairingStatus> {
        self.get(
            &["pairing", "interactive", "status"],
            "Interactive pairing status",
        )
        .await
    }

    /// Explicitly opens ONE interactive pairing attempt on `D`, returning a
    /// live SSE state stream owned by `request.owner_id`. Dropping the returned
    /// stream closes the connection and signals UI closure to the Server.
    pub async fn open_interactive_desktop(
        &self,
        request: OpenInteractiveDesktopRequest,
    ) -> Result<InteractiveDesktopStream> {
        let response = self
            .send(
                reqwest::Method::POST,
                &["pairing", "interactive", "desktop"],
                Some(&request),
            )
            .await
            .context("open interactive pairing attempt")?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Interactive pairing open").await);
        }
        Ok(InteractiveDesktopStream::from_response(response))
    }

    /// Submits the user-typed `L -> D` verification code on `D` as `request.owner_id`.
    pub async fn submit_interactive_desktop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> Result<InteractiveDesktopSubmitAnswer> {
        self.post(
            &["pairing", "interactive", "desktop", "code"],
            &request,
            "Interactive pairing verification code",
        )
        .await
    }

    /// Cancels `D`'s active interactive pairing attempt as `request.owner_id`,
    /// serialized against Invite release.
    pub async fn cancel_interactive_desktop(
        &self,
        request: CancelInteractiveRequest,
    ) -> Result<InteractiveDesktopCancelAnswer> {
        self.post(
            &["pairing", "interactive", "desktop", "cancel"],
            &request,
            "Interactive pairing cancel",
        )
        .await
    }

    /// Starts ONE locked interactive pairing exchange on `L`, returning a live
    /// SSE state stream owned by `request.owner_id`. Dropping the returned
    /// stream closes the connection and signals UI closure to the Server.
    pub async fn start_interactive_laptop(
        &self,
        request: StartInteractiveLaptopRequest,
    ) -> Result<InteractiveLaptopStream> {
        let response = self
            .send(
                reqwest::Method::POST,
                &["pairing", "interactive", "laptop"],
                Some(&request),
            )
            .await
            .context("start interactive pairing exchange")?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Interactive pairing start").await);
        }
        Ok(InteractiveLaptopStream::from_response(response))
    }

    /// Submits the user-typed `D -> L` verification code on `L` as `request.owner_id`.
    pub async fn submit_interactive_laptop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> Result<InteractiveLaptopSubmitAnswer> {
        self.post(
            &["pairing", "interactive", "laptop", "code"],
            &request,
            "Interactive pairing verification code",
        )
        .await
    }

    /// Cancels `L`'s active interactive pairing exchange as `request.owner_id`.
    pub async fn cancel_interactive_laptop(
        &self,
        request: CancelInteractiveRequest,
    ) -> Result<InteractiveLaptopCancelAnswer> {
        self.post(
            &["pairing", "interactive", "laptop", "cancel"],
            &request,
            "Interactive pairing cancel",
        )
        .await
    }

    pub async fn preview_invite(
        &self,
        invite: crate::protocol::InviteText,
    ) -> Result<InvitePreview> {
        self.post(
            &["pairing", "invites", "preview"],
            &PreviewInviteRequest { invite },
            "Invite preview command",
        )
        .await
    }

    pub async fn verify_invite(
        &self,
        request: PrepareInviteRequest,
    ) -> Result<shaman_protocol::InviteVerification> {
        self.post(
            &["pairing", "invites", "verify"],
            &request,
            "Verify machine",
        )
        .await
    }
    pub async fn release_invite(&self, reference: uuid::Uuid) -> Result<bool> {
        self.post(
            &["pairing", "invites", "release"],
            &reference,
            "Cancel review",
        )
        .await
    }
    pub async fn prepare_invite(&self, request: PrepareInviteRequest) -> Result<PreparedInvite> {
        let review = self.verify_invite(request).await?;
        self.release_invite(review.reference).await?;
        Ok(review.terms)
    }

    pub async fn accept_review(
        &self,
        reference: uuid::Uuid,
        request: RedeemInviteRequest,
    ) -> Result<bool> {
        self.post(
            &["pairing", "invites", "confirm"],
            &shaman_protocol::ConfirmInviteReview { reference, request },
            "Confirm invite review",
        )
        .await
    }
    pub async fn confirmation_status(
        &self,
        reference: uuid::Uuid,
    ) -> Result<shaman_protocol::InviteCompletion> {
        self.post(
            &["pairing", "invites", "status"],
            &reference,
            "Pairing result",
        )
        .await
    }
    pub async fn retry_save_confirmation(
        &self,
        reference: uuid::Uuid,
    ) -> Result<shaman_protocol::InviteCompletion> {
        self.post(&["pairing", "invites", "save"], &reference, "Save pairing")
            .await
    }
    /// Only a transport failure after the request could have left this
    /// process needs reconciliation. A missing descriptor never dispatched.
    pub fn may_have_sent(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|e| !e.is_connect() && !e.is_builder())
            || error.downcast_ref::<serde_json::Error>().is_some()
    }
    pub async fn redeem_invite(&self, request: RedeemInviteRequest) -> Result<Remote> {
        self.post(
            &["pairing", "remotes"],
            &request,
            "Invite redemption command",
        )
        .await
    }

    pub async fn list_peers(&self) -> Result<Vec<Peer>> {
        self.get(&["pairing", "peers"], "Peer listing").await
    }

    pub async fn list_remotes(&self) -> Result<Vec<Remote>> {
        self.get(&["pairing", "remotes"], "Remote listing").await
    }

    pub async fn probe_remote(&self, name: &str) -> Result<RemoteHealth> {
        self.probe_remote_with_wake(name, false).await
    }

    /// Probes the Remote `name`, passing `?wake=true` when `wake` is `true` so
    /// explicit user retries (`"Try again"`) override the Windows WSL2
    /// supervisor's background retry suppression (ADR-0104).
    pub async fn probe_remote_with_wake(&self, name: &str, wake: bool) -> Result<RemoteHealth> {
        let query = wake.then_some(crate::protocol::ProbeRemoteQuery {
            wake: true,
            diagnostic: false,
        });
        let response = self
            .send_with_query(
                reqwest::Method::POST,
                &["pairing", "remotes", name, "health"],
                query.as_ref(),
                None::<&()>,
            )
            .await
            .context("send Remote probe command")?;
        decode_api_response(response, "Remote probe command").await
    }

    /// Share a bounded, isolated check with other local clients.
    pub async fn check_connectivity(&self, name: &str) -> Result<RemoteHealth> {
        let response = self
            .send_with_query(
                reqwest::Method::POST,
                &["pairing", "remotes", name, "health"],
                Some(&crate::protocol::ProbeRemoteQuery {
                    diagnostic: true,
                    wake: false,
                }),
                None::<&()>,
            )
            .await?;
        decode_api_response(response, "Connectivity check").await
    }

    /// Changes what the Peer `peer_id` may do on this Server, its Pairing
    /// standing.
    pub async fn update_peer(&self, peer_id: &str, request: &UpdatePeerRequest) -> Result<Peer> {
        let response = self
            .send(
                reqwest::Method::PATCH,
                &["pairing", "peers", peer_id],
                Some(request),
            )
            .await
            .context("send Peer update")?;
        decode_api_response(response, "Peer update").await
    }

    /// Sets this machine's local network sharing choice for the incoming Peer
    /// `peer_id` without modifying its Grant or resuming a paused Peer.
    pub async fn set_peer_network_sharing(&self, peer_id: &str, share: bool) -> Result<Peer> {
        let request = SetNetworkSharingRequest { share };
        let response = self
            .send(
                reqwest::Method::PUT,
                &["pairing", "peers", peer_id, "network-sharing"],
                Some(&request),
            )
            .await
            .context("send Peer network sharing update")?;
        decode_api_response(response, "Peer network sharing update").await
    }

    /// Sets this machine's local network sharing choice for the outgoing
    /// Remote `name` (and any alias targeting the same server identity)
    /// without dialling.
    pub async fn set_remote_network_sharing(&self, name: &str, share: bool) -> Result<Remote> {
        let request = SetNetworkSharingRequest { share };
        let response = self
            .send(
                reqwest::Method::PUT,
                &["pairing", "remotes", name, "network-sharing"],
                Some(&request),
            )
            .await
            .context("send Remote network sharing update")?;
        decode_api_response(response, "Remote network sharing update").await
    }

    pub async fn remove_reviewed_peer(
        &self,
        peer_id: &str,
        paired_at: Option<shaman_protocol::SessionTimestamp>,
    ) -> Result<()> {
        let response = self
            .send_with_query(
                reqwest::Method::DELETE,
                &["pairing", "peers", peer_id],
                Some(&[("paired_at", paired_at.map_or(0, |stamp| stamp.0))]),
                None::<&()>,
            )
            .await?;
        decode_empty_api_response(response, "Peer removal").await
    }

    pub async fn remove_peer(&self, peer_id: &str) -> Result<()> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["pairing", "peers", peer_id],
                None::<&()>,
            )
            .await
            .context("send Peer removal")?;
        decode_empty_api_response(response, "Peer removal").await
    }

    /// Removes every Peer of this Server at once and discards whatever Invite
    /// stands, where none is enrolled too. Serving goes on as it was.
    pub async fn remove_every_peer(&self) -> Result<PeersRemoved> {
        self.remove_reviewed_peers(None).await
    }
    pub async fn remove_reviewed_peers(
        &self,
        review: Option<&crate::protocol::InboundReview>,
    ) -> Result<PeersRemoved> {
        let response = self
            .send(reqwest::Method::DELETE, &["pairing", "peers"], review)
            .await
            .context("send the removal of every Peer")?;
        decode_api_response(response, "removal of every Peer").await
    }

    pub async fn end_invite(&self, serial: u64) -> Result<()> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["pairing", "invites", &serial.to_string()],
                None::<&()>,
            )
            .await?;
        decode_empty_api_response(response, "End invite").await
    }

    pub async fn remove_reviewed_remote(
        &self,
        name: &str,
        fingerprint: &str,
    ) -> Result<RemoteRemoval> {
        let response = self
            .send_with_query(
                reqwest::Method::DELETE,
                &["pairing", "remotes", name],
                Some(&[("fingerprint", fingerprint)]),
                None::<&()>,
            )
            .await?;
        decode_api_response(response, "Remote removal").await
    }

    pub async fn remove_remote(&self, name: &str) -> Result<RemoteRemoval> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["pairing", "remotes", name],
                None::<&()>,
            )
            .await
            .context("send Remote removal")?;
        decode_api_response(response, "Remote removal").await
    }

    /// Sets the Icon the user chose for the Remote `name` on the Client's own
    /// Server, which keeps it beside the Remote's name.
    pub async fn set_remote_icon(&self, name: &str, icon: &str) -> Result<()> {
        self.post_answering_nothing(
            &["pairing", "remotes", name, "icon"],
            &SetRemoteIconRequest {
                icon: icon.to_owned(),
            },
            "Remote Icon",
        )
        .await
    }

    /// Renames the Remote `name` to `new_name` on the Client's own Server,
    /// keeping its Pairing: every Client of that Server hears it renamed.
    pub async fn rename_remote(&self, name: &str, new_name: &str) -> Result<()> {
        self.post_answering_nothing(
            &["pairing", "remotes", name, "name"],
            &crate::protocol::RenameRemoteRequest {
                name: new_name.to_owned(),
            },
            "Remote rename",
        )
        .await
    }

    pub async fn remote_edit(
        &self,
        query: crate::protocol::RemoteEditRequest,
    ) -> Result<Option<Result<(), String>>> {
        self.post(&["pairing", "remote-edit"], &query, "Remote edit")
            .await
    }

    pub async fn list_offers(&self) -> Result<crate::protocol::PairBackOffers> {
        self.get(&["pairing", "offers"], "Offer listing").await
    }

    pub async fn answer_offer(
        &self,
        id: uuid::Uuid,
        answer: crate::protocol::AnswerOfferRequest,
    ) -> Result<()> {
        self.post_answering_nothing(
            &["pairing", "offers", &id.to_string(), "answer"],
            &answer,
            "Offer answer",
        )
        .await
    }

    pub async fn withdraw_offer(&self, id: uuid::Uuid) -> Result<()> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["pairing", "offers", &id.to_string()],
                None::<&()>,
            )
            .await
            .context("send Offer withdrawal")?;
        decode_empty_api_response(response, "Offer withdrawal").await
    }

    pub async fn claim_offer_notice(&self, id: uuid::Uuid, claimant: uuid::Uuid) -> Result<bool> {
        let claim: crate::protocol::OfferNoticeClaimed = self
            .post(
                &["pairing", "offers", &id.to_string(), "notice"],
                &crate::protocol::OfferNoticeClaim { claimant },
                "Offer Notice claim",
            )
            .await?;
        Ok(claim.claimed)
    }

    /// How the local Server's identity key stands, its hardware asked
    /// whether it could keep a key only where `probe` says.
    pub async fn identity_status(&self, probe: bool) -> Result<crate::protocol::IdentityStatus> {
        let response = self
            .send_with_query(
                reqwest::Method::GET,
                &["server", "identity"],
                Some(&crate::protocol::IdentityStatusQuery { probe }),
                None::<&()>,
            )
            .await
            .context("send Identity status")?;
        decode_api_response(response, "Identity status").await
    }

    /// Allows a new identity key to be kept in the software `tier` on the
    /// local Server's machine alone, where no hardware can keep it.
    pub async fn allow_identity_software(
        &self,
        resume_serving: bool,
        tier: crate::protocol::SoftwareFallbackTier,
    ) -> Result<crate::protocol::IdentityStatus> {
        self.post(
            &["server", "identity", "fallback"],
            &crate::protocol::IdentityFallbackRequest {
                tier,
                resume_serving,
            },
            "Identity software fallback command",
        )
        .await
    }

    /// Revokes persisted software-only consent for `tier` on the local Server's
    /// machine, leaving any existing working identity intact.
    pub async fn revoke_identity_software(
        &self,
        tier: crate::protocol::SoftwareFallbackTier,
    ) -> Result<crate::protocol::IdentityStatus> {
        self.post(
            &["server", "identity", "revoke-software"],
            &crate::protocol::IdentityFallbackRequest {
                tier,
                resume_serving: false,
            },
            "Identity software consent revocation command",
        )
        .await
    }

    /// Allows no software to keep a new identity key on the local Server's
    /// machine.
    pub async fn require_identity_hardware(&self) -> Result<crate::protocol::IdentityStatus> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["server", "identity", "fallback"],
                None::<&()>,
            )
            .await
            .context("send Identity hardware requirement")?;
        decode_api_response(response, "Identity hardware requirement").await
    }

    /// Replaces the local Server's identity key, ending every Pairing and
    /// Relay Login it has.
    pub async fn rotate_identity(&self) -> Result<crate::protocol::IdentityRotateAnswer> {
        self.rotate_identity_with(crate::protocol::IdentityRotateRequest::default())
            .await
    }

    /// Replaces the local Server's identity key using an explicit `--identity`
    /// strategy and/or software store override, ending every Pairing and Relay
    /// Login it has.
    pub async fn rotate_identity_with(
        &self,
        request: crate::protocol::IdentityRotateRequest,
    ) -> Result<crate::protocol::IdentityRotateAnswer> {
        self.post(
            &["server", "identity", "rotate"],
            &request,
            "Identity rotation command",
        )
        .await
    }

    /// Ensures the local Server has an identity key, creating one at first use
    /// with the requested strategy/store if none exists yet, and leaving any
    /// existing working identity untouched.
    pub async fn ensure_identity(
        &self,
        request: crate::protocol::IdentityEnsureRequest,
    ) -> Result<crate::protocol::IdentityEnsureAnswer> {
        self.post(
            &["server", "identity", "ensure"],
            &request,
            "Identity first-use creation command",
        )
        .await
    }

    /// Starts the local Server again without its identity key, ending every
    /// Pairing and Relay Login it has.
    pub async fn reset_identity(&self) -> Result<crate::protocol::IdentityResetAnswer> {
        self.post(
            &["server", "identity", "reset"],
            &serde_json::json!({}),
            "Identity reset command",
        )
        .await
    }

    /// Dismisses, for good, the voluntary upgrade notice (or legacy software-backed
    /// notice when `dismissal.best_available` is `None`).
    pub async fn dismiss_identity_notice(
        &self,
        dismissal: crate::protocol::IdentityNoticeDismissal,
    ) -> Result<()> {
        self.post_answering_nothing(
            &["server", "identity", "software-notice-dismiss"],
            &dismissal,
            "Identity software notice dismissal",
        )
        .await
    }

    /// Dismisses, for good, the notice that hardware could keep the
    /// software-backed identity key whose fingerprint is `fingerprint`.
    pub async fn dismiss_identity_software_notice(&self, fingerprint: String) -> Result<()> {
        self.dismiss_identity_notice(crate::protocol::IdentityNoticeDismissal {
            fingerprint,
            best_available: None,
        })
        .await
    }

    pub async fn list_relays(&self) -> Result<RelayListing> {
        self.get(&["relays"], "Relay listing").await
    }

    pub async fn claim_relay_login_needed_notice(
        &self,
        address: &str,
        lapse: uuid::Uuid,
        claimant: uuid::Uuid,
    ) -> Result<bool> {
        let claim: crate::protocol::RelayLoginNeededNoticeClaim = self
            .post(
                &["relays", address, "login-needed-notice"],
                &crate::protocol::RelayLoginNeededNotice { lapse, claimant },
                "Relay login-needed Notice claim",
            )
            .await?;
        Ok(claim.claimed)
    }

    pub async fn add_relay(&self, address: String) -> Result<Relay> {
        self.post(&["relays"], &AddRelayRequest { address }, "Relay addition")
            .await
    }

    pub async fn list_relay_machines(&self, address: &str) -> Result<RelayMachines> {
        self.get(&["relays", address, "machines"], "Relay machine listing")
            .await
    }

    pub async fn log_in_at_relay(
        &self,
        address: &str,
        afresh: bool,
    ) -> Result<crate::protocol::RelayLoginLead> {
        self.reviewed_relay_login(address, afresh, None).await
    }

    pub async fn reviewed_relay_login(
        &self,
        address: &str,
        afresh: bool,
        reviewed: Option<crate::protocol::RelayLoginReview>,
    ) -> Result<crate::protocol::RelayLoginLead> {
        let response = self
            .send(
                reqwest::Method::PUT,
                &["relays", address, "login"],
                Some(&crate::protocol::RelayLoginRequest { afresh, reviewed }),
            )
            .await
            .context("ask for a Relay login")?;
        decode_api_response(response, "Relay login").await
    }

    pub async fn follow_relay_login(&self, address: &str) -> Result<RelayLogin> {
        use futures_util::StreamExt;
        use http_body_util::BodyExt;
        use shaman_client::sse::Eventsource;

        let response = self
            .send(
                reqwest::Method::GET,
                &["relays", address, "login"],
                None::<&()>,
            )
            .await
            .context("follow Relay login")?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Relay login").await);
        }
        let mut events = response.into_body().into_data_stream().eventsource();
        while let Some(event) = events.next().await {
            let event = event
                .map_err(|error| anyhow!("{error}"))
                .context("read Relay login progress")?;
            if event.event != crate::protocol::RELAY_LOGIN_EVENT {
                continue;
            }
            let login = serde_json::from_str::<RelayLogin>(&event.data)
                .context("decode Relay login progress")?;
            if login.outcome.is_settled() {
                return Ok(login);
            }
        }
        bail!("the Relay login was given up before it ended")
    }

    pub async fn set_relay_serve_through(
        &self,
        address: &str,
        serve_through: bool,
    ) -> Result<Relay> {
        self.reviewed_relay_serve_through(address, serve_through, None)
            .await
    }

    pub async fn reviewed_relay_serve_through(
        &self,
        address: &str,
        serve_through: bool,
        reviewed: Option<shaman_protocol::RelayLoginReview>,
    ) -> Result<Relay> {
        let response = self
            .send(
                reqwest::Method::PUT,
                &["relays", address, "serve-through"],
                Some(&RelayServeThroughRequest {
                    serve_through,
                    reviewed,
                }),
            )
            .await
            .context("send Relay Serve-through choice")?;
        decode_api_response(response, "Relay Serve-through choice").await
    }

    pub async fn remove_reviewed_relay(
        &self,
        address: &str,
        review: shaman_protocol::RelayReview,
    ) -> Result<RelayRemoval> {
        let response = self
            .send(reqwest::Method::DELETE, &["relays", address], Some(&review))
            .await
            .context("send reviewed relay removal")?;
        decode_api_response(response, "Relay removal").await
    }
    pub async fn remove_relay(&self, address: &str) -> Result<RelayRemoval> {
        let response = self
            .send(reqwest::Method::DELETE, &["relays", address], None::<&()>)
            .await
            .context("send Relay removal")?;
        decode_api_response(response, "Relay removal").await
    }

    /// Every Provider the local Server hosts, those found on its machine and
    /// never turned on included, as it finds them now.
    pub async fn provider_inventory(&self) -> Result<ProviderInventory> {
        let response = self
            .send(reqwest::Method::GET, &["providers"], None::<&()>)
            .await
            .context("send Provider inventory")?;
        decode_provider_response(response, "Provider inventory").await
    }

    /// The ACP Registry as the local Server may install from it, read
    /// afresh where `refresh` asks or what it read last is too old.
    pub async fn acp_registry_catalog(&self, refresh: bool) -> Result<RegistryCatalog> {
        let operation = "ACP registry catalog";
        let response = self
            .send_with_query(
                reqwest::Method::GET,
                &["providers", "registry"],
                Some(&RegistryCatalogQuery { refresh }),
                None::<&()>,
            )
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_provider_response(response, operation).await
    }

    /// Installs `provider` from the ACP Registry, answering once it is
    /// installed, however long its download takes.
    pub async fn install_registry_provider(
        &self,
        provider: &ProviderId,
        request: &RegistryInstallRequest,
    ) -> Result<RegistryInstall> {
        self.provider_command(
            reqwest::Method::POST,
            &["providers", "registry", provider.as_str(), "install"],
            Some(request),
            "ACP registry install",
        )
        .await
    }

    /// Updates `provider`, installed from the ACP Registry, to what the ACP
    /// Registry offers now.
    pub async fn update_registry_provider(
        &self,
        provider: &ProviderId,
        request: &RegistryInstallRequest,
    ) -> Result<RegistryUpdate> {
        self.provider_command(
            reqwest::Method::POST,
            &["providers", "registry", provider.as_str(), "update"],
            Some(request),
            "ACP registry update",
        )
        .await
    }

    /// Uninstalls `provider`, installed from the ACP Registry, unless a
    /// Session on it is Working.
    pub async fn uninstall_registry_provider(&self, provider: &ProviderId) -> Result<()> {
        self.delete_provider(
            &["providers", "registry", provider.as_str()],
            "ACP registry uninstall",
        )
        .await
    }

    /// Defines `provider` by hand, or edits the user's definition of it,
    /// answering it as the local Server now hosts it.
    pub async fn define_manual_provider(
        &self,
        provider: &ProviderId,
        definition: &ManualAcpProvider,
    ) -> Result<ManualAcpProviderSaved> {
        self.provider_command(
            reqwest::Method::PUT,
            &["providers", "manual", provider.as_str()],
            Some(definition),
            "Manual ACP provider definition",
        )
        .await
    }

    /// Takes away the user's definition of `provider` by hand, unless a
    /// Session on it is Working, leaving whatever else offers it to run.
    pub async fn remove_manual_provider(&self, provider: &ProviderId) -> Result<()> {
        self.delete_provider(
            &["providers", "manual", provider.as_str()],
            "Manual ACP provider removal",
        )
        .await
    }

    /// Sends `method` with `body` to a Provider route, answering its JSON or
    /// its [`ProviderRefusal`](crate::ProviderRefusal).
    async fn provider_command<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<&(impl Serialize + ?Sized)>,
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(method, segments, body)
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_provider_response(response, operation).await
    }

    /// Deletes what a Provider route names, answering its
    /// [`ProviderRefusal`](crate::ProviderRefusal) where it refuses.
    async fn delete_provider(&self, segments: &[&str], operation: &str) -> Result<()> {
        let response = self
            .send(reqwest::Method::DELETE, segments, None::<&()>)
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_empty_provider_response(response, operation).await
    }

    /// Sends `method` to the local Server's route beneath `/v1` that
    /// `segments` name, each encoded whole — a Remote's freely editable name
    /// or a Relay's address, slashes and all — carrying `body` as JSON where
    /// there is one.
    /// How the Server's updater stands.
    pub async fn update(&self) -> Result<UpdateSnapshot> {
        self.ask_updater(
            reqwest::Method::GET,
            &["update"],
            None::<&()>,
            "Update standing",
        )
        .await
    }

    /// Has the Server check for a newer release now, whatever `updates.mode` says, answering once the check is done.
    pub async fn check_for_update(&self) -> Result<UpdateSnapshot> {
        self.ask_updater(
            reqwest::Method::POST,
            &["update", "check"],
            None::<&()>,
            "Update check",
        )
        .await
    }

    /// Has the Server download, verify and stage the release it found, answering once it is staged or has failed.
    pub async fn stage_update(&self) -> Result<UpdateSnapshot> {
        self.ask_updater(
            reqwest::Method::POST,
            &["update", "stage"],
            None::<&()>,
            "Update staging",
        )
        .await
    }

    /// The notes of the releases between the running one and the one found.
    pub async fn update_release_notes(&self) -> Result<ReleaseNotesResponse> {
        self.ask_updater(
            reqwest::Method::GET,
            &["update", "release-notes"],
            None::<&()>,
            "Release notes",
        )
        .await
    }

    /// Puts off the passive notice of the release `version`.
    pub async fn snooze_update(&self, version: impl Into<String>) -> Result<UpdateSnapshot> {
        let request = SnoozeRequest {
            version: version.into(),
        };
        self.ask_updater(
            reqwest::Method::POST,
            &["update", "snooze"],
            Some(&request),
            "Update snooze",
        )
        .await
    }

    /// Has the Server apply the staged update.
    pub async fn apply_update(&self, request: ApplyUpdateRequest) -> Result<ApplyUpdateResponse> {
        self.ask_updater(
            reqwest::Method::POST,
            &["update", "apply"],
            Some(&request),
            "Update apply",
        )
        .await
    }

    /// Claims the Notice of the rollback `notice` as the Client run `claimant`, answering whether this Client was
    /// given it to raise.
    pub async fn claim_rollback_notice(
        &self,
        notice: uuid::Uuid,
        claimant: uuid::Uuid,
    ) -> Result<bool> {
        let claim: RollbackNoticeClaim = self
            .ask_updater(
                reqwest::Method::POST,
                &["update", "rollback-notice", "claim"],
                Some(&RollbackNoticeClaimRequest { notice, claimant }),
                "Rollback Notice claim",
            )
            .await?;
        Ok(claim.claimed)
    }

    /// Reads the local Server's WSL2 host and per-distro snapshot without waking
    /// stopped distributions (`GET /v1/wsl`). Set `refresh` to re-run host/distro
    /// discovery and check already-running paired distros for updates.
    pub async fn wsl_status(&self, refresh: bool) -> Result<WslSnapshot> {
        let query = refresh.then_some(WslStatusQuery { refresh: true });
        let response = self
            .send_with_query(reqwest::Method::GET, &["wsl"], query.as_ref(), None::<&()>)
            .await
            .context("send WSL status request")?;
        decode_api_response(response, "WSL status").await
    }

    /// Starts (or attaches to) the serialized WSL2 bootstrap job for a
    /// distribution (`POST /v1/wsl/setup`).
    pub async fn wsl_start_setup(&self, request: WslSetupRequest) -> Result<WslSetupStartResponse> {
        self.post(&["wsl", "setup"], &request, "WSL setup start")
            .await
    }

    /// Cancels an in-flight WSL2 bootstrap job for `distro`
    /// (`POST /v1/wsl/distros/{distro}/setup/cancel`).
    pub async fn wsl_cancel_setup(&self, distro: &str) -> Result<WslSnapshot> {
        self.post_without_body(
            &["wsl", "distros", distro, "setup", "cancel"],
            "WSL setup cancel",
        )
        .await
    }

    /// Answers a pending ADR-0096 identity-consent prompt for an active WSL2
    /// bootstrap job (`POST /v1/wsl/distros/{distro}/setup/consent`).
    pub async fn wsl_submit_identity_consent(
        &self,
        distro: &str,
        decision: WslIdentityConsentDecision,
    ) -> Result<WslSnapshot> {
        self.post(
            &["wsl", "distros", distro, "setup", "consent"],
            &decision,
            "WSL identity consent decision",
        )
        .await
    }

    /// Explicitly wakes a configured WSL2 distribution, overriding `Dormant`,
    /// `ExternallyStopped`, and `ManuallyStopped` (`POST /v1/wsl/distros/{distro}/start`).
    pub async fn wsl_start_distro(&self, distro: &str) -> Result<WslSnapshot> {
        self.post_without_body(&["wsl", "distros", distro, "start"], "WSL distro start")
            .await
    }

    /// Completes or retries `WSL2 -> Windows` pair-back independently
    /// (`POST /v1/wsl/distros/{distro}/pair-back`).
    pub async fn wsl_pair_back(
        &self,
        distro: &str,
        request: WslPairBackRequest,
    ) -> Result<WslPairBackResponse> {
        self.post(
            &["wsl", "distros", distro, "pair-back"],
            &request,
            "WSL pair-back",
        )
        .await
    }

    /// Delegates an explicit Windows-side update inside `distro`
    /// (`POST /v1/wsl/distros/{distro}/update`).
    pub async fn wsl_update_distro(
        &self,
        distro: &str,
        request: WslUpdateRequest,
    ) -> Result<WslUpdateResponse> {
        self.post(
            &["wsl", "distros", distro, "update"],
            &request,
            "WSL distro update",
        )
        .await
    }

    /// Non-destructively disconnects a configured WSL2 distribution on Windows
    /// (`DELETE /v1/wsl/distros/{distro}`).
    pub async fn wsl_remove_distro(&self, distro: &str) -> Result<WslSnapshot> {
        let response = self
            .send(
                reqwest::Method::DELETE,
                &["wsl", "distros", distro],
                None::<&()>,
            )
            .await
            .context("send WSL distro removal")?;
        decode_api_response(response, "WSL distro removal").await
    }

    /// How every Forge Host stands, as this Server administers them, and how
    /// `gh` stands on its machine (`GET /v1/forge/hosts`).
    pub async fn forge_hosts(&self) -> Result<ForgeAdministration> {
        self.get(&["forge", "hosts"], "Forge host administration")
            .await
    }

    /// Reads how `host` stands afresh, forgetting what was remembered of its
    /// credentials (`POST /v1/forge/hosts/{host}/recheck`).
    pub async fn forge_recheck_host(&self, host: &str) -> Result<ForgeHostDiagnostics> {
        self.post_without_body(&["forge", "hosts", host, "recheck"], "Forge host re-check")
            .await
    }

    /// Adds `host` to this Server's Settings, or changes what they say of it
    /// (`PUT /v1/forge/hosts/{host}`).
    pub async fn forge_put_host(
        &self,
        host: &str,
        config: &ForgeHostConfig,
    ) -> Result<ForgeHostDiagnostics> {
        self.put(&["forge", "hosts", host], config, "Forge host update")
            .await
    }

    /// Takes `host` out of this Server's Settings and forgets the token saved
    /// for it (`DELETE /v1/forge/hosts/{host}`).
    pub async fn forge_remove_host(&self, host: &str) -> Result<()> {
        self.delete(&["forge", "hosts", host], "Forge host removal")
            .await
    }

    /// Whom `token` speaks for on `host`, as the host says live, saving
    /// nothing (`POST /v1/forge/hosts/{host}/token/check`).
    pub async fn forge_check_token(
        &self,
        host: &str,
        token: &ForgeTokenRequest,
    ) -> Result<ForgeTokenCheck> {
        self.post(
            &["forge", "hosts", host, "token", "check"],
            token,
            "Forge token check",
        )
        .await
    }

    /// Saves `token` for `host` once the host takes it
    /// (`PUT /v1/forge/hosts/{host}/token`).
    pub async fn forge_save_token(
        &self,
        host: &str,
        token: &ForgeTokenRequest,
    ) -> Result<ForgeHostDiagnostics> {
        self.put(
            &["forge", "hosts", host, "token"],
            token,
            "Forge token save",
        )
        .await
    }

    /// Forgets the token saved for `host`
    /// (`DELETE /v1/forge/hosts/{host}/token`).
    pub async fn forge_remove_token(&self, host: &str) -> Result<()> {
        self.delete(&["forge", "hosts", host, "token"], "Forge token removal")
            .await
    }

    /// Asks the updater `method` `segments`, with `body` where there is one. A refusal is answered as the
    /// [`UpdateRefusal`] it is, so a caller can tell an apply already under way from any other refusal.
    async fn ask_updater<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<&(impl Serialize + ?Sized)>,
        operation: &str,
    ) -> Result<T> {
        use http_body_util::BodyExt;
        let response = self
            .send(method, segments, body)
            .await
            .with_context(|| format!("send {operation}"))?;
        if response.status().is_success() {
            return decode_api_response(response, operation).await;
        }
        let status = response.status();
        let body = response.into_body().collect().await.ok();
        match body.and_then(|body| serde_json::from_slice::<UpdateRefusal>(&body.to_bytes()).ok()) {
            Some(refusal) => Err(anyhow!(refusal)),
            None => bail!("{operation} failed with HTTP {status}"),
        }
    }

    async fn send(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<TransportResponse> {
        self.send_with_query(method, segments, None::<&()>, body)
            .await
    }

    /// [`Self::send`], asking `query` of the route where there is one.
    async fn send_with_query(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: Option<&(impl Serialize + ?Sized)>,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<TransportResponse> {
        let descriptor = self
            .descriptor
            .as_ref()
            .context("The local server connection changed")?
            .borrow()
            .clone();
        let url = local_url(&descriptor.base_url, segments)?;
        let request = self
            .http
            .request(method, url)
            .bearer_auth(&descriptor.token);
        let request = match query {
            Some(query) => request.query(query),
            None => request,
        };
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        Ok(response_of(request.send().await?))
    }

    async fn get<T: DeserializeOwned>(&self, segments: &[&str], operation: &str) -> Result<T> {
        let response = self
            .send(reqwest::Method::GET, segments, None::<&()>)
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_api_response(response, operation).await
    }

    /// Posts `body`; `operation` names what is sent, and what is answered
    /// where it does not end in " command".
    async fn post<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &(impl Serialize + ?Sized),
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(reqwest::Method::POST, segments, Some(body))
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_api_response(response, answered(operation)).await
    }

    /// Puts `body`, answering what the Server answers.
    async fn put<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &(impl Serialize + ?Sized),
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(reqwest::Method::PUT, segments, Some(body))
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_api_response(response, operation).await
    }

    /// Deletes what `segments` name, answering nothing.
    async fn delete(&self, segments: &[&str], operation: &str) -> Result<()> {
        let response = self
            .send(reqwest::Method::DELETE, segments, None::<&()>)
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_empty_api_response(response, operation).await
    }

    async fn post_answering_nothing(
        &self,
        segments: &[&str],
        body: &(impl Serialize + ?Sized),
        operation: &str,
    ) -> Result<()> {
        let response = self
            .send(reqwest::Method::POST, segments, Some(body))
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_empty_api_response(response, operation).await
    }

    async fn post_without_body<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(reqwest::Method::POST, segments, None::<&()>)
            .await
            .with_context(|| format!("send {operation}"))?;
        decode_api_response(response, answered(operation)).await
    }
}

/// One event received on [`LocalConnectivityStream`] (`#1278`, `#1280`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalConnectivityEvent {
    /// Initial coherent snapshot or coalesced resnapshot.
    Snapshot(crate::protocol::LocalConnectivitySnapshot),
    /// Revisioned incremental coherent update.
    Changed(crate::protocol::LocalConnectivitySnapshot),
    /// Local delivery heartbeat confirming stream continuity only; says
    /// nothing about any peer and never refreshes primary or backup ages.
    Heartbeat(crate::protocol::LocalConnectivityHeartbeat),
}

/// Passive authenticated loopback SSE stream of coherent revisioned
/// [`crate::protocol::LocalConnectivitySnapshot`] updates and 10 s local
/// delivery heartbeats (`#1278`, `#1280`).
pub struct LocalConnectivityStream {
    events:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<LocalConnectivityEvent>> + Send>>,
}

impl LocalConnectivityStream {
    fn from_response(response: TransportResponse) -> Self {
        use futures_util::StreamExt;
        use http_body_util::BodyExt;
        use shaman_client::sse::Eventsource;

        let events = response
            .into_body()
            .into_data_stream()
            .eventsource()
            .filter_map(|item| async move {
                match item {
                    Ok(event)
                        if event.event == crate::protocol::LOCAL_CONNECTIVITY_SNAPSHOT_EVENT =>
                    {
                        Some(
                            serde_json::from_str::<crate::protocol::LocalConnectivitySnapshot>(
                                &event.data,
                            )
                            .map(LocalConnectivityEvent::Snapshot)
                            .context("decode local connectivity snapshot"),
                        )
                    }
                    Ok(event)
                        if event.event == crate::protocol::LOCAL_CONNECTIVITY_CHANGED_EVENT =>
                    {
                        Some(
                            serde_json::from_str::<crate::protocol::LocalConnectivitySnapshot>(
                                &event.data,
                            )
                            .map(LocalConnectivityEvent::Changed)
                            .context("decode local connectivity update"),
                        )
                    }
                    Ok(event)
                        if event.event == crate::protocol::LOCAL_CONNECTIVITY_HEARTBEAT_EVENT =>
                    {
                        Some(
                            serde_json::from_str::<crate::protocol::LocalConnectivityHeartbeat>(
                                &event.data,
                            )
                            .map(LocalConnectivityEvent::Heartbeat)
                            .context("decode local connectivity heartbeat"),
                        )
                    }
                    Ok(_) => None,
                    Err(error) => {
                        Some(Err(anyhow!("{error}")).context("read local connectivity update"))
                    }
                }
            });
        Self {
            events: Box::pin(events),
        }
    }

    pub async fn next(&mut self) -> Option<Result<LocalConnectivityEvent>> {
        use futures_util::StreamExt;
        self.events.next().await
    }
}

/// Passive authenticated loopback SSE stream of coherent revisioned
/// [`crate::protocol::RemoteNetworkTopologySnapshot`] updates (`#1295`).
pub struct RemoteNetworkTopologyStream {
    events: std::pin::Pin<
        Box<
            dyn futures_util::Stream<Item = Result<crate::protocol::RemoteNetworkTopologySnapshot>>
                + Send,
        >,
    >,
}

impl RemoteNetworkTopologyStream {
    fn from_response(response: TransportResponse) -> Self {
        use futures_util::StreamExt;
        use http_body_util::BodyExt;
        use shaman_client::sse::Eventsource;

        let events = response
            .into_body()
            .into_data_stream()
            .eventsource()
            .filter_map(|item| async move {
                match item {
                    Ok(event)
                        if event.event
                            == crate::protocol::REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT
                            || event.event
                                == crate::protocol::REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT =>
                    {
                        Some(
                            serde_json::from_str::<crate::protocol::RemoteNetworkTopologySnapshot>(
                                &event.data,
                            )
                            .context("decode remote network topology snapshot"),
                        )
                    }
                    Ok(_) => None,
                    Err(error) => {
                        Some(Err(anyhow!("{error}")).context("read remote network topology update"))
                    }
                }
            });
        Self {
            events: Box::pin(events),
        }
    }

    pub async fn next(&mut self) -> Option<Result<crate::protocol::RemoteNetworkTopologySnapshot>> {
        use futures_util::StreamExt;
        self.events.next().await
    }
}

/// Live SSE stream of Desktop (`D`) interactive pairing states for the owning
/// UI. Dropping this stream closes the loopback connection so the Server
/// immediately tears down the attempt as UI closure.
pub struct InteractiveDesktopStream {
    events:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<InteractiveDesktopState>> + Send>>,
}

impl InteractiveDesktopStream {
    fn from_response(response: TransportResponse) -> Self {
        use futures_util::StreamExt;
        use http_body_util::BodyExt;
        use shaman_client::sse::Eventsource;

        let events = response
            .into_body()
            .into_data_stream()
            .eventsource()
            .filter_map(|item| async move {
                match item {
                    Ok(event) if event.event == INTERACTIVE_DESKTOP_EVENT => Some(
                        serde_json::from_str::<InteractiveDesktopState>(&event.data)
                            .context("decode interactive pairing desktop state"),
                    ),
                    Ok(_) => None,
                    Err(error) => Some(
                        Err(anyhow!("{error}")).context("read interactive pairing state update"),
                    ),
                }
            });
        Self {
            events: Box::pin(events),
        }
    }

    pub async fn next(&mut self) -> Option<Result<InteractiveDesktopState>> {
        use futures_util::StreamExt;
        self.events.next().await
    }
}

/// Live SSE stream of Laptop (`L`) interactive pairing states for the owning
/// UI. Dropping this stream closes the loopback connection so the Server
/// immediately tears down the exchange as UI closure.
pub struct InteractiveLaptopStream {
    events:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<InteractiveLaptopState>> + Send>>,
}

impl InteractiveLaptopStream {
    fn from_response(response: TransportResponse) -> Self {
        use futures_util::StreamExt;
        use http_body_util::BodyExt;
        use shaman_client::sse::Eventsource;

        let events = response
            .into_body()
            .into_data_stream()
            .eventsource()
            .filter_map(|item| async move {
                match item {
                    Ok(event) if event.event == INTERACTIVE_LAPTOP_EVENT => Some(
                        serde_json::from_str::<InteractiveLaptopState>(&event.data)
                            .context("decode interactive pairing laptop state"),
                    ),
                    Ok(_) => None,
                    Err(error) => Some(
                        Err(anyhow!("{error}")).context("read interactive pairing state update"),
                    ),
                }
            });
        Self {
            events: Box::pin(events),
        }
    }

    pub async fn next(&mut self) -> Option<Result<InteractiveLaptopState>> {
        use futures_util::StreamExt;
        self.events.next().await
    }
}

/// What `operation` answers: the operation sent, short of " command".
fn answered(operation: &str) -> &str {
    operation.strip_suffix(" command").unwrap_or(operation)
}

/// The local Server's route beneath `/v1` for `segments`, each one encoded
/// whole.
fn local_url(base_url: &str, segments: &[&str]) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(base_url).context("parse server base URL")?;
    url.path_segments_mut()
        .map_err(|()| anyhow!("server base URL cannot contain path segments"))?
        .clear()
        .push("v1")
        .extend(segments);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::local_url;

    #[test]
    fn probe_remote_query_serializes_wake_flag() {
        let query = crate::protocol::ProbeRemoteQuery {
            wake: true,
            diagnostic: false,
        };
        let url = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(
                local_url(
                    "http://127.0.0.1:7777",
                    &["pairing", "remotes", "Ubuntu", "health"],
                )
                .unwrap(),
            )
            .query(&query)
            .build()
            .unwrap();
        assert_eq!(
            url.url().as_str(),
            "http://127.0.0.1:7777/v1/pairing/remotes/Ubuntu/health?wake=true"
        );
    }

    #[test]
    fn a_remotes_freely_editable_name_is_one_path_segment() {
        for (segments, expected) in [
            (
                &["pairing", "remotes", "lab/east?#", "health"][..],
                "http://127.0.0.1:7777/v1/pairing/remotes/lab%2Feast%3F%23/health",
            ),
            (
                &["pairing", "remotes", "lab/east?#"][..],
                "http://127.0.0.1:7777/v1/pairing/remotes/lab%2Feast%3F%23",
            ),
            (
                &["relays", "https://relay.example/a", "login"][..],
                "http://127.0.0.1:7777/v1/relays/https:%2F%2Frelay.example%2Fa/login",
            ),
        ] {
            let url = local_url("http://127.0.0.1:7777", segments).expect("build the route");
            assert_eq!(url.as_str(), expected);
        }
    }
}
