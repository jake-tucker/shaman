//! The TUI's half of what it runs on: what it supplies the runtime — the
//! clipboard, opening a link and turning an Attachment's bytes into a
//! thumbnail — and its own requests, those of the surfaces whose requests
//! have not moved to the runtime: the Model Picker, the settings panel,
//! Onboarding, pairing, Serving, Relays, rename and Icons, Interventions,
//! the Worktree list, the Directory Browser and the Sidebar's settling and
//! deleting. Each travels through the runtime as an own request, is carried
//! out here with what the runtime reaches, and comes back as an own answer.

use std::{collections::HashMap, future::Future, time::Duration};

use anyhow::Result;
use futures_util::StreamExt;
use shaman_client_runtime::{Client, OwnRequestContext, Whereabouts};
use tokio::{sync::mpsc::UnboundedSender, task::JoinHandle};

use crate::{
    managed_client::{Administration, SessionCommands},
    protocol::{
        ModelCatalog, Outlook, SessionId, SessionReference, SessionSnapshot, SettingMutation,
        SettingsSnapshot, UpdateApprovalPostureRequest,
    },
};

use super::super::provider_management::{
    ProviderAsk, ProviderFailure, ProviderManaged, UpdatesChecked,
};
use super::super::state::{
    ApplicationEvent, ApplicationTransition, ModelListRequest, SettingRequest,
};
use super::super::{ClipboardRead, EverywhereListRequest, UpdateAnswer, UpdateAsk};
use super::clipboard_reader::{ClipboardReader, native_clipboard_source};

/// What the TUI draws an Attachment's thumbnail at: the terminal's cell and
/// the graphics protocol it speaks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ThumbnailAsk {
    pub(super) cell_size: crate::terminal::CellSize,
    pub(super) protocol: crate::terminal::GraphicsProtocol,
}

/// What the TUI supplies the runtime, held on the runtime's side.
pub(super) struct TuiClient {
    /// Reads the host clipboard for pastes, off the loop's thread.
    clipboard_reader: ClipboardReader,
    pub(super) listing_models: Option<(ModelListRequest, JoinHandle<()>)>,
    /// What follows the login at each Relay, by the request it answers. A
    /// later follower there takes the place of an earlier one, which nothing
    /// awaits any longer, and one that has answered is let go.
    relay_followers: HashMap<String, (crate::tui::RelayRequest, JoinHandle<()>)>,
    /// Which Client run this is, as it claims Notices of the Server: one for
    /// the whole run, so a claim asked again is known for the same one.
    notice_claimant: uuid::Uuid,
    /// The Title proposal the rename dialog waits on, by the request it
    /// answers, so stopping the wait abandons the request — and the Errand
    /// behind it — rather than letting it run on unheard.
    title_proposal: Option<(uuid::Uuid, JoinHandle<()>)>,
    /// Where this machine's updater keeps an apply helper's journal, which
    /// an apply is followed through while the Server is down; none where the
    /// Client cannot say, and the journal is never read.
    updates_dir: Option<std::path::PathBuf>,
}

impl TuiClient {
    pub(super) fn new() -> Self {
        Self {
            clipboard_reader: ClipboardReader::new(native_clipboard_source),
            listing_models: None,
            relay_followers: HashMap::new(),
            notice_claimant: uuid::Uuid::new_v4(),
            title_proposal: None,
            updates_dir: None,
        }
    }

    /// The client, reading an apply helper's journal beneath `updates_dir`.
    pub(super) fn with_updates_dir(mut self, updates_dir: Option<std::path::PathBuf>) -> Self {
        self.updates_dir = updates_dir;
        self
    }
}

/// One of the TUI's own requests.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "nearly every request is a transition, so boxing it would cost an allocation each"
)]
pub(super) enum TuiRequest {
    /// A transition of a surface whose requests are still the TUI's.
    Transition(ApplicationTransition),
    /// Claim of the Server the Notice of the offer to pair back `id`, once a
    /// frame that could show it is drawn.
    ClaimOfferNotice(uuid::Uuid),
    /// Claim of the Server the Notice of the Relay at `address` coming to
    /// need a login in `lapse`, once a frame that could show it is drawn.
    ClaimRelayNotice { address: String, lapse: uuid::Uuid },
    /// The rename dialog waits on the Title proposal `awaited`, or on none:
    /// one held for any other is abandoned, and the Errand behind it with it.
    KeepTitleProposal(Option<uuid::Uuid>),
    /// What the software update asks of this machine's Server's updater.
    Update(UpdateAsk),
}

/// What one of the TUI's own requests answered.
#[derive(Debug)]
pub(super) enum TuiAnswer {
    Submission(OwnSubmissionResult),
    Pairing(PairingResult),
    Models(ModelPickerResult),
    /// What an Origin answered the rename dialog.
    Renamed(ApplicationEvent),
    /// What the Client's own Server answered about its Relays and offers.
    Relay(ApplicationEvent),
    /// What the Client's own Server read of every Provider for Onboarding,
    /// and what its Provider routes answered the settings surfaces.
    Providers(ApplicationEvent),
    /// What the Client's own Server answered an act on its identity key.
    Identity(ApplicationEvent),
    /// What the Client's own Server's updater answered.
    Update(ApplicationEvent),
}

/// Where one kind of the TUI's own answers is sent, as the answer it is.
struct Answers<T> {
    sender: UnboundedSender<TuiAnswer>,
    answer: fn(T) -> TuiAnswer,
}

impl<T> Clone for Answers<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            answer: self.answer,
        }
    }
}

impl<T> Answers<T> {
    fn to(context: &OwnRequestContext<'_, TuiAnswer>, answer: fn(T) -> TuiAnswer) -> Self {
        Self {
            sender: context.answers(),
            answer,
        }
    }

    /// Sends `answer`, failing where the runtime is gone.
    fn send(&self, answer: T) -> Result<(), ()> {
        self.sender.send((self.answer)(answer)).map_err(|_| ())
    }
}

impl Client for TuiClient {
    type Request = TuiRequest;
    type Answer = TuiAnswer;
    type DrawnAt = ThumbnailAsk;
    type Drawable = crate::tui::Thumbnail;

    fn carry_out(&mut self, request: TuiRequest, context: OwnRequestContext<'_, TuiAnswer>) {
        match request {
            TuiRequest::Transition(transition) => self.transition(transition, &context),
            TuiRequest::ClaimOfferNotice(id) => spawn_offer_notice_claim(
                context.managed.administration(),
                id,
                self.notice_claimant,
                Answers::to(&context, TuiAnswer::Relay),
            ),
            TuiRequest::ClaimRelayNotice { address, lapse } => spawn_relay_notice_claim(
                context.managed.administration(),
                address,
                lapse,
                self.notice_claimant,
                Answers::to(&context, TuiAnswer::Relay),
            ),
            TuiRequest::Update(ask) => spawn_update_ask(
                context.managed.administration(),
                context.managed.session_commands_for(Outlook::Local),
                ask,
                self.notice_claimant,
                self.updates_dir.clone(),
                Answers::to(&context, TuiAnswer::Update),
            ),
            TuiRequest::KeepTitleProposal(awaited) => {
                if let Some((_, task)) = self
                    .title_proposal
                    .take_if(|(request, _)| Some(*request) != awaited)
                {
                    task.abort();
                }
            }
        }
    }

    fn answered(&mut self, answer: &TuiAnswer, whereabouts: &Whereabouts) {
        match answer {
            TuiAnswer::Models(result) => {
                let (request, settled) = match result {
                    ModelPickerResult::Listed { request, .. } => (request, false),
                    ModelPickerResult::Refreshed { request, .. }
                    | ModelPickerResult::Failed { request, .. } => (request, true),
                };
                if settled || request.outlook() != &whereabouts.outlook {
                    self.listing_models
                        .take_if(|(listing, _)| listing == request);
                }
            }
            TuiAnswer::Renamed(ApplicationEvent::TitleProposed { request, .. }) => {
                if self
                    .title_proposal
                    .as_ref()
                    .is_some_and(|(pending, _)| pending == request)
                {
                    self.title_proposal = None;
                }
            }
            // A follower that has answered has ended, so nothing holds on to it.
            TuiAnswer::Relay(
                ApplicationEvent::RelayLoginSettled { request, .. }
                | ApplicationEvent::RelayLoginLost { request, .. },
            ) => {
                self.relay_followers
                    .retain(|_, (follower, _)| follower != request);
            }
            _ => {}
        }
    }

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        self.clipboard_reader.read(done);
    }

    fn open_link(&mut self, target: &str) {
        if let Err(error) = super::super::hyperlink::open(target) {
            tracing::warn!("could not open hyperlink: {error}");
        }
    }

    fn drawable(at: &ThumbnailAsk, bytes: Vec<u8>) -> Result<crate::tui::Thumbnail> {
        crate::tui::Thumbnail::decode(&bytes, at.cell_size, at.protocol)
    }

    fn shutdown(&mut self) {
        self.clipboard_reader.shutdown();
    }
}

impl TuiClient {
    /// Carries out a transition of a surface whose requests are still the
    /// TUI's.
    fn transition(
        &mut self,
        transition: ApplicationTransition,
        context: &OwnRequestContext<'_, TuiAnswer>,
    ) {
        let managed = context.managed;
        let submissions = || Answers::to(context, TuiAnswer::Submission);
        let pairing = || Answers::to(context, TuiAnswer::Pairing);
        let relays = || Answers::to(context, TuiAnswer::Relay);
        let renames = || Answers::to(context, TuiAnswer::Renamed);
        let operation = |session: SessionReference, operation: OwnSessionOperation| {
            spawn_own_session_operation(
                managed.session_commands_for(session.origin.clone()),
                session,
                context.whereabouts.session.clone(),
                operation,
                submissions(),
            );
        };
        match transition {
            ApplicationTransition::SubmitQuestionnaire {
                session,
                id,
                submission,
            } => {
                let session_id = session.session_id;
                operation(
                    session,
                    OwnSessionOperation::SubmitQuestionnaire {
                        session_id,
                        id,
                        submission,
                    },
                );
            }
            ApplicationTransition::DeleteSession(session) => {
                let session_id = session.session_id;
                operation(session, OwnSessionOperation::DeleteSession { session_id });
            }
            ApplicationTransition::SetSessionIcon { session, icon } => {
                let session_id = session.session_id;
                operation(
                    session,
                    OwnSessionOperation::SetSessionIcon { session_id, icon },
                );
            }
            ApplicationTransition::SetSessionTitle { session, title } => {
                spawn_session_title_set(
                    managed.session_commands_for(session.origin.clone()),
                    session,
                    title,
                    renames(),
                );
            }
            ApplicationTransition::AskTitleProposalOffer { session, opening } => {
                spawn_title_proposal_offer(
                    managed.session_commands_for(session.origin),
                    session.session_id,
                    opening,
                    renames(),
                );
            }
            ApplicationTransition::ProposeSessionTitle { session, request } => {
                if let Some((_, previous)) = self.title_proposal.take() {
                    previous.abort();
                }
                let task = spawn_title_proposal(
                    managed.session_commands_for(session.origin),
                    session.session_id,
                    request,
                    renames(),
                );
                self.title_proposal = Some((request, task));
            }
            ApplicationTransition::SetWorkspaceIcon {
                origin,
                workspace_id,
                icon,
            } => {
                spawn_workspace_icon_set(
                    managed.session_commands_for(origin.clone()),
                    origin,
                    workspace_id,
                    icon,
                    submissions(),
                );
            }
            ApplicationTransition::SetRemoteIcon { name, icon } => {
                spawn_remote_icon_set(managed.administration(), name, icon, submissions());
            }
            ApplicationTransition::ListModels(request) => {
                let commands = managed.session_commands_for(request.outlook().clone());
                let results = Answers::to(context, TuiAnswer::Models);
                if let Some((_, superseded)) = self.listing_models.take() {
                    superseded.abort();
                }
                let task = spawn_model_listing(commands, request.clone(), results);
                self.listing_models = Some((request, task));
            }
            ApplicationTransition::UpdateApprovalPosture { session, request } => {
                spawn_approval_posture_update(
                    managed.session_commands_for(session.origin.clone()),
                    session,
                    context.whereabouts.session.clone(),
                    request,
                    submissions(),
                );
            }
            ApplicationTransition::MutateSetting { mutation, request } => {
                spawn_setting_mutation(managed.administration(), mutation, request, submissions());
            }
            ApplicationTransition::MarkOnboarded => {
                spawn_onboarded_mark(managed.administration());
            }
            ApplicationTransition::RecheckProviders { recheck } => {
                spawn_providers_recheck(
                    managed.session_commands(),
                    recheck,
                    Answers::to(context, TuiAnswer::Providers),
                );
            }
            ApplicationTransition::ReadProviderInventory(request) => {
                let commands = managed.administration();
                spawn_provider_answer(
                    async move {
                        let result = commands
                            .provider_inventory()
                            .await
                            .map_err(|error| ProviderFailure::of(&error));
                        ApplicationEvent::ProviderInventoryRead { request, result }
                    },
                    Answers::to(context, TuiAnswer::Providers),
                );
            }
            ApplicationTransition::ReadAcpRegistry { request, refresh } => {
                let commands = managed.administration();
                spawn_provider_answer(
                    async move {
                        let result = commands
                            .acp_registry_catalog(refresh)
                            .await
                            .map_err(|error| ProviderFailure::of(&error));
                        ApplicationEvent::AcpRegistryRead { request, result }
                    },
                    Answers::to(context, TuiAnswer::Providers),
                );
            }
            ApplicationTransition::CheckProviderUpdates(request) => {
                let commands = managed.administration();
                spawn_provider_answer(
                    async move {
                        let result = async {
                            let catalog = commands.acp_registry_catalog(true).await?;
                            anyhow::Ok(UpdatesChecked {
                                stale: catalog.stale,
                                inventory: commands.provider_inventory().await?,
                            })
                        }
                        .await
                        .map_err(|error| ProviderFailure::of(&error));
                        ApplicationEvent::ProviderUpdatesChecked { request, result }
                    },
                    Answers::to(context, TuiAnswer::Providers),
                );
            }
            ApplicationTransition::ManageProvider {
                request,
                provider,
                ask,
            } => {
                let commands = managed.administration();
                spawn_provider_answer(
                    async move {
                        let result = manage_provider(&commands, &provider, ask)
                            .await
                            .map_err(|error| ProviderFailure::of(&error));
                        ApplicationEvent::ProviderManaged {
                            request,
                            provider,
                            result,
                        }
                    },
                    Answers::to(context, TuiAnswer::Providers),
                );
            }
            ApplicationTransition::BeginServing { request } => {
                spawn_serving_preparation(managed.administration(), request, pairing());
            }
            ApplicationTransition::IssueInvite { request, issuance } => {
                spawn_invite_issuance(managed.administration(), request, issuance, pairing());
            }
            ApplicationTransition::RemovePeer(peer_id) => {
                spawn_peer_removal(managed.administration(), peer_id, pairing());
            }
            ApplicationTransition::RemoveRemote(name) => {
                spawn_remote_removal(managed.administration(), name, pairing());
            }
            ApplicationTransition::AnswerOffer { id, answer } => {
                let commands = managed.administration();
                spawn_offer_act(
                    async move { commands.answer_offer(id, answer).await },
                    move |error| ApplicationEvent::OfferAnswered { id, error },
                    relays(),
                );
            }
            ApplicationTransition::WithdrawOffer(id) => {
                let commands = managed.administration();
                spawn_offer_act(
                    async move { commands.withdraw_offer(id).await },
                    |error| ApplicationEvent::OfferWithdrawn { error },
                    relays(),
                );
            }
            ApplicationTransition::ListRelays(request) => {
                spawn_relay_listing(managed.administration(), request, relays());
            }
            ApplicationTransition::AddRelay { request, address } => {
                spawn_relay_addition(managed.administration(), request, address, relays());
            }
            ApplicationTransition::BeginRelayLogin {
                request,
                address,
                afresh,
            } => {
                spawn_relay_login(managed.administration(), request, address, afresh, relays());
            }
            ApplicationTransition::FollowRelayLogins(follows) => {
                for follow in follows {
                    let follower = spawn_relay_login_follower(
                        managed.administration(),
                        follow.request,
                        follow.address.clone(),
                        relays(),
                    );
                    if let Some((_, earlier)) = self
                        .relay_followers
                        .insert(follow.address, (follow.request, follower))
                    {
                        earlier.abort();
                    }
                }
            }
            ApplicationTransition::ActOnIdentity { request, act } => {
                let commands = managed.administration();
                let answers = Answers::to(context, TuiAnswer::Identity);
                tokio::spawn(async move {
                    let result = match act {
                        crate::tui::IdentityAct::AllowSoftware(tier) => {
                            commands.allow_identity_software(tier).await.map(drop)
                        }
                        crate::tui::IdentityAct::Reset => commands.reset_identity().await.map(drop),
                        crate::tui::IdentityAct::MoveToHardware => {
                            commands.rotate_identity().await.map(drop)
                        }
                    }
                    .map_err(|error| identity_refusal_said(&error));
                    let _ = answers.send(ApplicationEvent::IdentityActed { request, result });
                });
            }
            ApplicationTransition::ListPeers => {
                let commands = managed.administration();
                let results = pairing();
                tokio::spawn(async move {
                    let result = match commands.list_peers().await {
                        Ok(peers) => PairingResult::PeersListed(peers),
                        Err(error) => PairingResult::OperationFailed(error.to_string()),
                    };
                    let _ = results.send(result);
                });
            }
            ApplicationTransition::RemoveRelay { request, address } => {
                spawn_relay_removal(managed.administration(), request, address, relays());
            }
            ApplicationTransition::SetRelayServeThrough {
                request,
                address,
                serve_through,
            } => {
                spawn_relay_serve_through(
                    managed.administration(),
                    request,
                    address,
                    serve_through,
                    relays(),
                );
            }
            ApplicationTransition::BeginConnecting => {
                spawn_remote_listing(managed.administration(), pairing());
            }
            ApplicationTransition::BeginPairing(request) => {
                spawn_remote_listing(managed.administration(), pairing());
                spawn_machine_finding(managed.administration(), request, pairing());
            }
            ApplicationTransition::FindMachines(request) => {
                spawn_machine_finding(managed.administration(), request, pairing());
            }
            ApplicationTransition::ListEverywhereRemotes(request_id) => {
                spawn_everywhere_remote_listing(managed.administration(), request_id, pairing());
            }
            ApplicationTransition::FetchShortInvite { request, fetch } => {
                spawn_short_invite_fetch(managed.administration(), request, fetch, pairing());
            }
            ApplicationTransition::IssueShortCode(request) => {
                spawn_short_code_issuance(managed.administration(), request, pairing());
            }
            ApplicationTransition::PreviewInvite { request, invite } => {
                spawn_invite_preview(managed.administration(), request, invite, pairing());
            }
            ApplicationTransition::RedeemInvite {
                request,
                redemption,
            } => {
                spawn_invite_redemption(managed.administration(), request, redemption, pairing());
            }
            // The loop's `asks_for` hands every other transition to the
            // runtime as its own or the model's, so none reaches here.
            other => unreachable!("{other:?} is the runtime's to carry out, not the TUI's own"),
        }
    }
}

/// What one of the TUI's own requests of a Session or its Server
/// answered, apart from what the runtime's own answer.
#[derive(Debug)]
pub(super) enum OwnSubmissionResult {
    QuestionnaireReconciled {
        id: crate::protocol::QuestionnaireId,
        session: SessionReference,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
    },
    /// What succeeded reaches every Client on the Session's or the catalog's
    /// stream, so it is answered with nothing.
    OperationSucceeded,
    OperationFailed {
        session: SessionReference,
        /// The Session open when it was asked for, whose composer its failure
        /// is said beneath, if that is still the one open.
        asked_from: Option<SessionReference>,
        error: String,
    },
    SessionDeletionFailed {
        session: SessionReference,
        error: String,
    },
    /// What the edit left in force follows on the Server's own stream.
    SettingMutated { request: SettingRequest },
    SettingMutationFailed {
        request: SettingRequest,
        error: String,
    },
    /// A user's chosen Workspace Icon was refused or could not be sent. A
    /// success carries no result of its own: it reaches every client,
    /// including this one, through the ordinary catalog stream instead.
    WorkspaceIconSetFailed { origin: Outlook, error: String },
    /// The Client's own Server kept a user's chosen Remote Icon. Nothing
    /// else carries a Remote's Icon to this Client, so the success is what
    /// it redraws from.
    RemoteIconSet { name: String, icon: String },
    /// A user's chosen Remote Icon was refused or could not be sent.
    RemoteIconSetFailed { error: String },
}

#[derive(Debug)]
pub(super) enum ModelPickerResult {
    Listed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    Refreshed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    Failed {
        request: ModelListRequest,
        error: String,
    },
}

#[derive(Debug)]
pub(super) enum PairingResult {
    Prepared {
        request: crate::tui::ServeRequest,
        settings: Option<Box<SettingsSnapshot>>,
        candidates: Vec<crate::protocol::Way>,
    },
    PreparationFailed {
        request: crate::tui::ServeRequest,
        error: String,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    InviteIssued {
        request: crate::tui::ServeRequest,
        invite: crate::protocol::IssuedInvite,
        peers: Vec<crate::protocol::Peer>,
    },
    InviteIssuanceFailed {
        request: crate::tui::ServeRequest,
        error: String,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    PeerRemoved(String),
    RemotesListed(Vec<crate::protocol::Remote>),
    RemoteListingFailed(String),
    MachineRelaysKnown {
        request: crate::tui::ConnectRequest,
        relays: Vec<String>,
    },
    RelayMachinesAnswered {
        request: crate::tui::ConnectRequest,
        machines: crate::protocol::RelayMachines,
    },
    EverywhereRemotesListed {
        request: EverywhereListRequest,
        remotes: Vec<crate::protocol::Remote>,
    },
    EverywhereRemoteListingFailed {
        request: EverywhereListRequest,
        error: String,
    },
    ShortInviteDelivered {
        request: crate::tui::ConnectRequest,
        delivered: crate::protocol::DeliveredInvite,
    },
    ShortInviteFailed {
        request: crate::tui::ConnectRequest,
        error: String,
        code_gone: bool,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    /// The Peers enrolled, as the Server listed them anew.
    PeersListed(Vec<crate::protocol::Peer>),
    ShortCodeIssued {
        request: crate::tui::ServeRequest,
        code: crate::protocol::IssuedShortCode,
    },
    ShortCodeIssuanceFailed {
        request: crate::tui::ServeRequest,
        error: String,
    },
    InvitePreviewed {
        request: crate::tui::ConnectRequest,
        invite: crate::protocol::InviteText,
        preview: crate::protocol::InvitePreview,
    },
    InvitePreviewFailed {
        request: crate::tui::ConnectRequest,
        invite: crate::protocol::InviteText,
        error: String,
    },
    RemoteRedeemed {
        request: crate::tui::ConnectRequest,
        remote: crate::protocol::Remote,
    },
    InviteRedemptionFailed {
        request: crate::tui::ConnectRequest,
        error: String,
        login_needed_at: Option<String>,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    RemoteRemoved {
        name: String,
        result: Result<crate::protocol::RemoteRemoval, String>,
    },
    RemoteProbed {
        name: String,
        result: Result<crate::protocol::RemoteHealth, String>,
    },
    OperationFailed(String),
}

fn spawn_invite_redemption(
    commands: Administration,
    request: crate::tui::ConnectRequest,
    redemption: crate::protocol::RedeemInviteRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.redeem_invite(redemption).await {
            Ok(remote) => PairingResult::RemoteRedeemed { request, remote },
            Err(error) => PairingResult::InviteRedemptionFailed {
                request,
                login_needed_at: relay_login_needed(&error),
                identity_problem: identity_problem(&error),
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

/// What the Server answered in refusing, wherever in `error`'s chain it is.
fn session_error(error: &anyhow::Error) -> Option<&crate::protocol::SessionError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::protocol::SessionError>())
}

/// Why the Client's own Server's identity key could not be got, where its
/// refusal says that is why it refused.
fn identity_problem(error: &anyhow::Error) -> Option<Box<crate::protocol::IdentityKeyProblem>> {
    session_error(error)?.identity_problem.clone()
}

/// What a refusal of an act on the identity key says to its reader: the
/// Server's words, and why the key could not be got and what can be done
/// about it, where it says.
fn identity_refusal_said(error: &anyhow::Error) -> String {
    match identity_problem(error) {
        Some(problem) if problem.remediation.is_empty() => problem.cause,
        Some(problem) => format!("{} {}", problem.cause, problem.remediation),
        None => session_error(error)
            .map_or_else(|| format!("{error:#}"), |refusal| refusal.message.clone()),
    }
}

/// The Relay a refusal says a login is needed at, where that is why: what
/// the Server's typed reason names, never what its words say.
fn relay_login_needed(error: &anyhow::Error) -> Option<String> {
    match error
        .downcast_ref::<crate::protocol::SessionError>()?
        .unreachable
        .as_ref()?
    {
        crate::protocol::UnreachableReason::RelayLoginNeeded { relay } => Some(relay.clone()),
        crate::protocol::UnreachableReason::RelayCapReached { .. }
        | crate::protocol::UnreachableReason::RelayDifferentAccounts { .. } => None,
        crate::protocol::UnreachableReason::Unknown => None,
    }
}

/// Makes the one attempt a reader asked for by typing a machine's code. Nothing
/// here or above it asks again: only the reader does.
fn spawn_short_invite_fetch(
    commands: Administration,
    request: crate::tui::ConnectRequest,
    fetch: crate::protocol::FetchShortInviteRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.fetch_short_invite(fetch).await {
            Ok(delivered) => PairingResult::ShortInviteDelivered { request, delivered },
            Err(error) => PairingResult::ShortInviteFailed {
                request,
                // Its one try used, or no such code live, which every remedy
                // answers with a different code: typed again, this one could
                // only burn that. Where nothing was tried, it is still good.
                identity_problem: identity_problem(&error),
                code_gone: error
                    .downcast_ref::<crate::protocol::SessionError>()
                    .is_some_and(|error| {
                        matches!(
                            error.code,
                            crate::protocol::SessionErrorCode::ShortCodeDead
                                | crate::protocol::SessionErrorCode::ShortCodeKeyMismatch
                                | crate::protocol::SessionErrorCode::ShortCodeNotLive
                        )
                    }),
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

fn spawn_short_code_issuance(
    commands: Administration,
    request: crate::tui::ServeRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.new_short_code().await {
            Ok(code) => PairingResult::ShortCodeIssued { request, code },
            Err(error) => PairingResult::ShortCodeIssuanceFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

fn spawn_invite_preview(
    commands: Administration,
    request: crate::tui::ConnectRequest,
    invite: crate::protocol::InviteText,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.preview_invite(invite.clone()).await {
            Ok(preview) => PairingResult::InvitePreviewed {
                request,
                invite,
                preview,
            },
            Err(error) => PairingResult::InvitePreviewFailed {
                request,
                invite,
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

/// Asks the Client's own Server which Relays it holds, then each of them on
/// its own which machines are logged in there, so none is held up by another.
/// The Server holds each to its answer budget, and says how each answered. A
/// Server that cannot say which it holds leaves `/pair` to the Invite alone.
fn spawn_machine_finding(
    commands: Administration,
    request: crate::tui::ConnectRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let relays: Vec<String> = commands.list_relays().await.map_or_else(
            |_| Vec::new(),
            |listing| {
                listing
                    .relays
                    .into_iter()
                    .map(|relay| relay.address)
                    .collect()
            },
        );
        let _ = results.send(PairingResult::MachineRelaysKnown {
            request,
            relays: relays.clone(),
        });
        for address in relays {
            let commands = commands.clone();
            let results = results.clone();
            tokio::spawn(async move {
                let machines = match commands.list_relay_machines(&address).await {
                    Ok(machines) => machines,
                    Err(error) => crate::protocol::RelayMachines {
                        address,
                        answer: crate::protocol::RelayMachinesAnswer::Unreachable {
                            message: error.to_string(),
                        },
                    },
                };
                let _ = results.send(PairingResult::RelayMachinesAnswered { request, machines });
            });
        }
    });
}

fn spawn_remote_listing(commands: Administration, results: Answers<PairingResult>) {
    tokio::spawn(async move {
        let remotes = match commands.list_remotes().await {
            Ok(remotes) => remotes,
            Err(error) => {
                let _ = results.send(PairingResult::RemoteListingFailed(error.to_string()));
                return;
            }
        };
        if results
            .send(PairingResult::RemotesListed(remotes.clone()))
            .is_err()
        {
            return;
        }
        let mut probes = futures_util::stream::iter(remotes)
            .map(|remote| {
                let commands = commands.clone();
                async move {
                    let result = commands
                        .probe_remote(&remote.name)
                        .await
                        .map_err(|error| error.to_string());
                    (remote.name, result)
                }
            })
            .buffer_unordered(8);
        while let Some((name, result)) = probes.next().await {
            if results
                .send(PairingResult::RemoteProbed { name, result })
                .is_err()
            {
                return;
            }
        }
    });
}

fn spawn_everywhere_remote_listing(
    commands: Administration,
    request: EverywhereListRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.list_remotes().await {
            Ok(remotes) => PairingResult::EverywhereRemotesListed { request, remotes },
            Err(error) => PairingResult::EverywhereRemoteListingFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

fn spawn_serving_preparation(
    commands: Administration,
    request: crate::tui::ServeRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.prepare_serving().await {
            Ok(preparation) => PairingResult::Prepared {
                request,
                settings: preparation.settings.map(Box::new),
                candidates: preparation.addresses,
            },
            Err(error) => PairingResult::PreparationFailed {
                request,
                identity_problem: identity_problem(&error),
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

fn spawn_invite_issuance(
    commands: Administration,
    request: crate::tui::ServeRequest,
    issuance: crate::protocol::IssueInviteRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = async {
            let invite = commands.issue_invite(issuance).await?;
            let peers = commands.list_peers().await?;
            Ok::<_, anyhow::Error>(PairingResult::InviteIssued {
                request,
                invite,
                peers,
            })
        }
        .await
        .unwrap_or_else(|error| PairingResult::InviteIssuanceFailed {
            request,
            identity_problem: identity_problem(&error),
            error: error.to_string(),
        });
        let _ = results.send(result);
    });
}

/// Ends the Pairing with one Remote. The local Server forgets it either way;
/// the answer says whether the Remote itself acknowledged in time.
fn spawn_remote_removal(commands: Administration, name: String, results: Answers<PairingResult>) {
    tokio::spawn(async move {
        let result = commands
            .remove_remote(&name)
            .await
            .map_err(|error| error.to_string());
        let _ = results.send(PairingResult::RemoteRemoved { name, result });
    });
}

fn spawn_peer_removal(commands: Administration, peer_id: String, results: Answers<PairingResult>) {
    tokio::spawn(async move {
        let result = commands
            .remove_peer(&peer_id)
            .await
            .map(|()| PairingResult::PeerRemoved(peer_id))
            .unwrap_or_else(|error| PairingResult::OperationFailed(error.to_string()));
        let _ = results.send(result);
    });
}

/// Asks the Client's own Server for its Relays — never a Remote's, whichever
/// way the Outlook is turned.
fn spawn_relay_listing(
    commands: Administration,
    request: crate::tui::RelayRequest,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands.list_relays().await {
            Ok(listing) => ApplicationEvent::RelaysListed { request, listing },
            Err(error) => ApplicationEvent::RelayListingFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = answers.send(answer);
    });
}

fn spawn_relay_addition(
    commands: Administration,
    request: crate::tui::RelayRequest,
    address: String,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands.add_relay(address).await {
            Ok(relay) => ApplicationEvent::RelayAdded { request, relay },
            Err(error) => ApplicationEvent::RelayAdditionFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = answers.send(answer);
    });
}

/// Has the Client's own Server log in at a Relay. It decides whether that begins
/// a login, and carries one out from there, so it outlives this Client.
fn spawn_relay_login(
    commands: Administration,
    request: crate::tui::RelayRequest,
    address: String,
    afresh: bool,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands.log_in_at_relay(&address, afresh).await {
            Ok(lead) => match lead.standing {
                crate::protocol::RelayLoginStanding::Begun { login }
                | crate::protocol::RelayLoginStanding::UnderWay { login } => {
                    ApplicationEvent::RelayLoginBegun { request, login }
                }
                crate::protocol::RelayLoginStanding::Standing { relay } => {
                    ApplicationEvent::RelayLoginStands { request, relay }
                }
            },
            Err(error) => ApplicationEvent::RelayLoginNotBegun {
                request,
                identity_problem: identity_problem(&error),
                error: error.to_string(),
                address,
            },
        };
        let _ = answers.send(answer);
    });
}

/// Follows the latest login at a Relay until the Server reports it ended.
fn spawn_relay_login_follower(
    commands: Administration,
    request: crate::tui::RelayRequest,
    address: String,
    answers: Answers<ApplicationEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let answer = match commands.follow_relay_login(&address).await {
            Ok(login) => ApplicationEvent::RelayLoginSettled { request, login },
            Err(error) => ApplicationEvent::RelayLoginLost {
                request,
                error: error.to_string(),
            },
        };
        let _ = answers.send(answer);
    })
}

/// Removes a Relay from the Client's own Server, which asks the Relay to
/// forget its Login there and forgets the Relay either way.
fn spawn_relay_removal(
    commands: Administration,
    request: crate::tui::RelayRequest,
    address: String,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let result = commands
            .remove_relay(&address)
            .await
            .map_err(|error| error.to_string());
        let _ = answers.send(ApplicationEvent::RelayRemoved { request, result });
    });
}

/// Chooses whether the Client's own Server Serves through a Relay, answering
/// the Relay as it then stands.
fn spawn_relay_serve_through(
    commands: Administration,
    request: crate::tui::RelayRequest,
    address: String,
    serve_through: bool,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands
            .set_relay_serve_through(&address, serve_through)
            .await
        {
            Ok(relay) => ApplicationEvent::RelayServeThroughSet { request, relay },
            Err(error) => ApplicationEvent::RelayServeThroughFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = answers.send(answer);
    });
}

/// How often the Server is told again of a Notice raised that it has yet to
/// hear of: each wait twice the last, from `first`, up to `longest`.
#[derive(Clone, Copy, Debug)]
struct TellingPace {
    first: Duration,
    longest: Duration,
}

const TELLING_PACE: TellingPace = TellingPace {
    first: Duration::from_secs(1),
    longest: Duration::from_secs(30),
};

/// What came of telling the Server once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Told {
    /// It heard, or there is nothing left to tell it: the Relay or the offer
    /// is gone.
    Heard,
    /// It did not hear — it could not store it, or was not reached — and is
    /// to be told again.
    Unheard,
}

impl Told {
    fn of<T>(result: &anyhow::Result<T>) -> Self {
        match result {
            Ok(_) => Self::Heard,
            Err(error)
                if error
                    .downcast_ref::<crate::protocol::SessionError>()
                    .is_some_and(|refused| {
                        matches!(
                            refused.code,
                            crate::protocol::SessionErrorCode::RelayNotFound
                                | crate::protocol::SessionErrorCode::OfferNotFound
                        )
                    }) =>
            {
                Self::Heard
            }
            Err(_) => Self::Unheard,
        }
    }
}

/// Tells the Server by `tell` until it hears, waiting between tries as
/// `pace` says.
async fn tell_until_heard<Tell, Telling>(mut tell: Tell, pace: TellingPace)
where
    Tell: FnMut() -> Telling,
    Telling: std::future::Future<Output = Told>,
{
    let mut wait = pace.first;
    while tell().await == Told::Unheard {
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(pace.longest);
    }
}

/// Claims of the Client's own Server, as the Client run `claimant`, the Notice
/// of the offer to pair back `id`, again and again while it does not hear, as a
/// Relay's is, answering on `answers` whether it gave it this Client.
fn spawn_offer_notice_claim(
    commands: Administration,
    id: uuid::Uuid,
    claimant: uuid::Uuid,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(tell_until_heard(
        move || {
            let commands = commands.clone();
            let answers = answers.clone();
            async move {
                let claim = commands.claim_offer_notice(id, claimant).await;
                if let Ok(claimed) = claim {
                    let _ = answers.send(ApplicationEvent::OfferNoticeClaimed { id, claimed });
                }
                Told::of(&claim)
            }
        },
        TELLING_PACE,
    ));
}

/// Does what a reader asked of an offer to pair back, answering on `answers` as
/// `answered` says of why it was refused, if it was.
fn spawn_offer_act(
    act: impl Future<Output = Result<()>> + Send + 'static,
    answered: impl FnOnce(Option<String>) -> ApplicationEvent + Send + 'static,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let error = act.await.err().map(|error| error.to_string());
        let _ = answers.send(answered(error));
    });
}

/// Carries out what the software update asks of this machine's Server's
/// updater, or of its apply helper's journal beneath `updates_dir`, answering
/// on `answers`. A rollback's Notice is claimed as the Client run `claimant`,
/// again and again while it is not heard, as a Relay's is.
fn spawn_update_ask(
    commands: Administration,
    local: SessionCommands,
    ask: UpdateAsk,
    claimant: uuid::Uuid,
    updates_dir: Option<std::path::PathBuf>,
    answers: Answers<ApplicationEvent>,
) {
    if let UpdateAsk::ClaimRollback(notice) = ask {
        tokio::spawn(tell_until_heard(
            move || {
                let commands = commands.clone();
                let answers = answers.clone();
                async move {
                    let claim = commands.claim_rollback_notice(notice, claimant).await;
                    if let Ok(claimed) = claim {
                        let _ =
                            answers.send(ApplicationEvent::Update(UpdateAnswer::RollbackClaimed {
                                notice,
                                claimed,
                            }));
                    }
                    Told::of(&claim)
                }
            },
            TELLING_PACE,
        ));
        return;
    }
    tokio::spawn(async move {
        let standing = |answer: Result<crate::protocol::update::UpdateSnapshot>, ask: UpdateAsk| {
            match answer {
                Ok(snapshot) => UpdateAnswer::Standing(Box::new(snapshot)),
                Err(error) => UpdateAnswer::Refused {
                    ask,
                    message: error.to_string(),
                },
            }
        };
        let answer = match ask.clone() {
            UpdateAsk::Read => standing(commands.update().await, ask),
            UpdateAsk::Check => standing(commands.check_for_update().await, ask),
            UpdateAsk::Stage => standing(commands.stage_update().await, ask),
            UpdateAsk::Snooze(version) => standing(commands.snooze_update(version).await, ask),
            UpdateAsk::ReleaseNotes(target) => UpdateAnswer::ReleaseNotes {
                target,
                notes: commands
                    .update_release_notes()
                    .await
                    .map_err(|error| error.to_string()),
            },
            UpdateAsk::Apply => match commands
                .apply_update(crate::protocol::update::ApplyUpdateRequest {
                    caller_spawn: false,
                    gui_env: graphical_environment(),
                })
                .await
            {
                Ok(_) => UpdateAnswer::Applying,
                Err(error) => UpdateAnswer::Refused {
                    ask,
                    message: error.to_string(),
                },
            },
            UpdateAsk::ReadLocalWork => {
                UpdateAnswer::LocalWork(local.list_sessions(None).await.ok().map(|listing| {
                    listing
                        .into_iter()
                        .filter_map(|item| match item {
                            crate::protocol::SessionListItem::Readable(summary)
                                if summary.session.working_since.is_some() =>
                            {
                                Some(summary.title)
                            }
                            _ => None,
                        })
                        .collect()
                }))
            }
            UpdateAsk::ReadJournal => {
                tokio::time::sleep(shaman_client_model::update::APPLY_JOURNAL_POLL).await;
                let journal = match &updates_dir {
                    Some(dir) => {
                        tokio::fs::read(dir.join(crate::protocol::update::APPLY_JOURNAL_FILE))
                            .await
                            .ok()
                            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                            .map(Box::new)
                    }
                    None => None,
                };
                UpdateAnswer::Journal(journal)
            }
            UpdateAsk::ClaimRollback(_) => return,
        };
        let _ = answers.send(ApplicationEvent::Update(answer));
    });
}

/// What the apply helper relaunches the desktop app into on Linux, where it
/// was open: this terminal's graphical session, where it has one.
fn graphical_environment() -> HashMap<String, String> {
    if !cfg!(target_os = "linux") {
        return HashMap::new();
    }
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ]
    .into_iter()
    .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
    .collect()
}

/// Claims of the Client's own Server, as the Client run `claimant`, the
/// Notice of the Relay at `address` coming to need a login in `lapse` — again
/// and again while it does not hear, so a Server that could not store its
/// giving at first is asked once it can, and one that gave it as an answer
/// was lost says so again — answering on `answers` whether it gave it this
/// Client.
fn spawn_relay_notice_claim(
    commands: Administration,
    address: String,
    lapse: uuid::Uuid,
    claimant: uuid::Uuid,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(tell_until_heard(
        move || {
            let commands = commands.clone();
            let address = address.clone();
            let answers = answers.clone();
            // Why it was not heard is not Logged: it names the Relay
            // (ADR-0008).
            async move {
                let claim = commands
                    .claim_relay_login_needed_notice(&address, lapse, claimant)
                    .await;
                if let Ok(claimed) = claim {
                    let _ = answers.send(ApplicationEvent::RelayLoginNeededNoticeClaimed {
                        address,
                        lapse,
                        claimed,
                    });
                }
                Told::of(&claim)
            }
        },
        TELLING_PACE,
    ));
}

/// Asks the Client's own Server to re-read every Provider for Onboarding, the
/// same refresh of them all the Model picker's listings end with. It runs to
/// its answer apart from those listings, superseding none of them, and the
/// Application keeps only the answer to its newest ask.
/// Carries out one act on `provider` the settings surfaces asked of the
/// Client's own Server, on a task of its own, so closing the surface that
/// asked lets the Server finish it.
async fn manage_provider(
    commands: &Administration,
    provider: &crate::protocol::ProviderId,
    ask: ProviderAsk,
) -> Result<ProviderManaged> {
    use crate::protocol::RegistryInstallRequest;
    Ok(match ask {
        ProviderAsk::Install { channel } => ProviderManaged::Installed(
            commands
                .install_registry_provider(provider, &RegistryInstallRequest { channel })
                .await?,
        ),
        ProviderAsk::Update { channel } => ProviderManaged::Updated(
            commands
                .update_registry_provider(provider, &RegistryInstallRequest { channel })
                .await?,
        ),
        ProviderAsk::Uninstall => {
            commands.uninstall_registry_provider(provider).await?;
            ProviderManaged::Uninstalled
        }
        ProviderAsk::Define(definition) => ProviderManaged::Defined(Box::new(
            commands
                .define_manual_provider(provider, &definition)
                .await?,
        )),
        ProviderAsk::Remove => {
            commands.remove_manual_provider(provider).await?;
            ProviderManaged::Removed
        }
    })
}

/// Answers what `answer` comes to once it has, as one of the Provider
/// routes' answers.
fn spawn_provider_answer(
    answer: impl Future<Output = ApplicationEvent> + Send + 'static,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let _ = answers.send(answer.await);
    });
}

fn spawn_providers_recheck(
    commands: SessionCommands,
    recheck: uuid::Uuid,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let result = commands
            .refresh_models()
            .await
            .map_err(|error| error.to_string());
        let _ = answers.send(ApplicationEvent::ProvidersRechecked { recheck, result });
    });
}

fn spawn_model_listing(
    commands: SessionCommands,
    request: ModelListRequest,
    results: Answers<ModelPickerResult>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let listing_error = match commands.list_models().await {
            Ok(catalog) => {
                if results
                    .send(ModelPickerResult::Listed {
                        request: request.clone(),
                        catalog,
                    })
                    .is_err()
                {
                    return;
                }
                None
            }
            Err(error) => Some(error.to_string()),
        };
        let result = match commands.refresh_models().await {
            Ok(catalog) => ModelPickerResult::Refreshed { request, catalog },
            Err(error) => ModelPickerResult::Failed {
                request,
                error: listing_error.map_or_else(
                    || error.to_string(),
                    |listing| format!("{listing}; refresh failed: {error}"),
                ),
            },
        };
        let _ = results.send(result);
    })
}

fn spawn_approval_posture_update(
    commands: SessionCommands,
    session: SessionReference,
    asked_from: Option<SessionReference>,
    request: UpdateApprovalPostureRequest,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match commands
            .update_approval_posture(session.session_id, request)
            .await
        {
            Ok(_) => OwnSubmissionResult::OperationSucceeded,
            Err(error) => OwnSubmissionResult::OperationFailed {
                session,
                asked_from,
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

/// What the TUI's own surfaces ask of a Session — an Intervention's answer,
/// the Sidebar's deleting and settling, an Icon chosen — apart from what the
/// model asks, which the runtime carries out.
enum OwnSessionOperation {
    SubmitQuestionnaire {
        session_id: SessionId,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    },
    DeleteSession {
        session_id: SessionId,
    },
    SetSessionIcon {
        session_id: SessionId,
        icon: String,
    },
}

impl OwnSessionOperation {
    async fn run(
        self,
        commands: SessionCommands,
        session: SessionReference,
    ) -> OwnSubmissionResult {
        match self {
            Self::DeleteSession { session_id } => match commands.delete_session(session_id).await {
                Ok(()) => OwnSubmissionResult::OperationSucceeded,
                Err(error) => OwnSubmissionResult::SessionDeletionFailed {
                    session,
                    error: error.to_string(),
                },
            },
            // The catalog carries the resulting `TitleChanged` change to
            // every client, this one included, so nothing further is done
            // with the answered summary beyond reporting failure.
            Self::SetSessionIcon { session_id, icon } => own_operation_result(
                session,
                commands
                    .set_session_icon(session_id, &icon)
                    .await
                    .map(|_| ()),
            ),
            Self::SubmitQuestionnaire {
                session_id,
                id,
                submission,
            } => {
                let delivery = commands
                    .submit_questionnaire(session_id, id, submission)
                    .await;
                // A failed acknowledgement says nothing about Provider delivery. Read
                // server arbitration before permitting an explicit retry; never resend.
                let snapshot = commands.read_session(session_id).await.ok();
                let outcome = snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .activities
                        .iter()
                        .rev()
                        .find_map(|activity| match activity {
                            crate::protocol::Activity::Questionnaire {
                                questionnaire,
                                outcome,
                                ..
                            } if questionnaire.id == id => Some(*outcome),
                            _ => None,
                        })
                });
                let error = match outcome {
                    Some(
                        crate::protocol::QuestionnaireOutcome::Answered
                        | crate::protocol::QuestionnaireOutcome::Declined,
                    ) => None,
                    Some(crate::protocol::QuestionnaireOutcome::DeliveryUncertain) => Some(
                        "Provider delivery is uncertain. This answer will not be resent.".into(),
                    ),
                    Some(crate::protocol::QuestionnaireOutcome::SubmissionRejected) => {
                        Some("Answer was not delivered. Review your draft and retry.".into())
                    }
                    _ if snapshot.is_none() => Some(
                        "Submission status is unconfirmed. Reconnect to check before retrying."
                            .into(),
                    ),
                    _ => delivery.err().map(|error| error.to_string()),
                };
                OwnSubmissionResult::QuestionnaireReconciled {
                    session,
                    id,
                    snapshot: snapshot.map(Box::new),
                    error,
                }
            }
        }
    }
}

fn own_operation_result(
    session: SessionReference,
    result: anyhow::Result<()>,
) -> OwnSubmissionResult {
    match result {
        Ok(()) => OwnSubmissionResult::OperationSucceeded,
        Err(error) => OwnSubmissionResult::OperationFailed {
            session,
            asked_from: None,
            error: error.to_string(),
        },
    }
}

/// Sends a user's chosen Workspace Icon to its own Origin. The catalog
/// carries the resulting `WorkspaceIconChanged` change to every client, this
/// one included, through the ordinary catalog stream, so nothing further is
/// done with a success beyond that; a failure is reported the same way a
/// Session operation's is, gated on the same Outlook a Session operation's
/// failure gates on.
fn spawn_workspace_icon_set(
    commands: SessionCommands,
    origin: Outlook,
    workspace_id: crate::protocol::WorkspaceId,
    icon: String,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        if let Err(error) = commands.set_workspace_icon(&workspace_id, &icon).await {
            let _ = results.send(OwnSubmissionResult::WorkspaceIconSetFailed {
                origin,
                error: error.to_string(),
            });
        }
    });
}

/// Sends a user's chosen Remote Icon to the Client's own Server, which keeps
/// it beside the Remote's name, and reports how it went: nothing else tells
/// this Client a Remote's Icon changed.
fn spawn_remote_icon_set(
    commands: Administration,
    name: String,
    icon: String,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match commands.set_remote_icon(&name, &icon).await {
            Ok(()) => OwnSubmissionResult::RemoteIconSet { name, icon },
            Err(error) => OwnSubmissionResult::RemoteIconSetFailed {
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

/// Sends a Title the reader wrote to its Session's Origin, and reports how it
/// went: the Title itself reaches every client through the catalog stream,
/// while the rename dialog holds the reader's text until it hears whether it
/// landed.
fn spawn_session_title_set(
    commands: SessionCommands,
    session: crate::protocol::SessionReference,
    title: String,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands.set_session_title(session.session_id, &title).await {
            Ok(_) => ApplicationEvent::SessionTitleSaved { session },
            Err(error) => ApplicationEvent::SessionTitleSetFailed {
                session,
                error: error.to_string(),
            },
        };
        let _ = answers.send(answer);
    });
}

/// Asks a Session's Origin whether it would derive a Title proposal for it.
/// An Origin that cannot answer offers none: the dialog renames by hand all
/// the same.
fn spawn_title_proposal_offer(
    commands: SessionCommands,
    session_id: crate::protocol::SessionId,
    opening: uuid::Uuid,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let offered = commands
            .session_title_proposal_offered(session_id)
            .await
            .unwrap_or(false);
        let _ = answers.send(ApplicationEvent::TitleProposalOffered { opening, offered });
    });
}

/// Asks a Session's Origin for a Title proposal, answering with it or with
/// the Origin's own words for why there is none. Aborting the task abandons
/// the request.
fn spawn_title_proposal(
    commands: SessionCommands,
    session_id: crate::protocol::SessionId,
    request: uuid::Uuid,
    answers: Answers<ApplicationEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let result = commands
            .propose_session_title(session_id)
            .await
            .map_err(
                |error| match error.downcast_ref::<crate::protocol::SessionError>() {
                    Some(refusal) => refusal.message.clone(),
                    None => format!("{error:#}"),
                },
            );
        let _ = answers.send(ApplicationEvent::TitleProposed { request, result });
    })
}

/// Sends one Setting's typed edit to the server, which owns the Config
/// Document, and brings back the effective settings the edit left in force.
fn spawn_setting_mutation(
    commands: Administration,
    mutation: SettingMutation,
    request: SettingRequest,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match commands.mutate_setting(mutation).await {
            Ok(_) => OwnSubmissionResult::SettingMutated { request },
            Err(error) => OwnSubmissionResult::SettingMutationFailed {
                request,
                error: error.to_string(),
            },
        };
        let _ = results.send(result);
    });
}

/// Asks the Client's own Server to mark itself onboarded. The flow is already
/// closed and offered no more by this Client; a mark that fails costs only
/// Onboarding offered again the next time a Client attaches.
fn spawn_onboarded_mark(commands: Administration) {
    tokio::spawn(async move {
        if let Err(error) = commands.mark_onboarded().await {
            tracing::warn!("could not mark this server onboarded: {error:#}");
        }
    });
}

/// Asks `operation` of `session`, answering as the Session open when it was
/// asked, `asked_from`, says. It is the runtime's own
/// `spawn_session_operation` in the TUI's own types: each answers in the
/// types of its half, which neither names of the other, and the two become
/// one as the TUI's own surfaces move their requests to the runtime.
fn spawn_own_session_operation(
    commands: SessionCommands,
    session: SessionReference,
    asked_from: Option<SessionReference>,
    operation: OwnSessionOperation,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match operation.run(commands, session).await {
            OwnSubmissionResult::OperationFailed { session, error, .. } => {
                OwnSubmissionResult::OperationFailed {
                    session,
                    asked_from,
                    error,
                }
            }
            result => result,
        };
        let _ = results.send(result);
    });
}

#[cfg(test)]
mod redemption_refusal_tests {
    use crate::protocol::{SessionError, SessionErrorCode, UnreachableReason};

    use super::relay_login_needed;

    const RELAY: &str = "https://relay.company.example";

    #[test]
    fn a_redemption_refused_for_want_of_a_login_names_the_relay_by_its_typed_reason_alone() {
        let refused = |code, unreachable| {
            anyhow::Error::new(SessionError {
                code,
                message: format!("this server holds no login at the relay at {RELAY}"),
                unreachable,
                identity_problem: None,
            })
        };
        assert_eq!(
            relay_login_needed(&refused(
                SessionErrorCode::RelayLoginNeeded,
                Some(UnreachableReason::RelayLoginNeeded {
                    relay: RELAY.to_owned(),
                }),
            )),
            Some(RELAY.to_owned())
        );
        // Words that name a Relay lead nowhere without the reason, and
        // neither a Relay's cap nor Accounts that differ there is a login to
        // begin: this Server already stands there.
        assert_eq!(
            relay_login_needed(&refused(SessionErrorCode::RelayLoginNeeded, None)),
            None
        );
        assert_eq!(
            relay_login_needed(&refused(
                SessionErrorCode::RelayDifferentAccounts,
                Some(UnreachableReason::RelayDifferentAccounts {
                    relay: RELAY.to_owned(),
                    account: crate::protocol::RelayAccount {
                        provider: "github".to_owned(),
                        username: "octocat".to_owned(),
                    },
                }),
            )),
            None
        );
        assert_eq!(
            relay_login_needed(&refused(
                SessionErrorCode::RelayCapReached,
                Some(UnreachableReason::RelayCapReached {
                    relay: RELAY.to_owned(),
                    limit: 4,
                }),
            )),
            None
        );
        assert_eq!(
            relay_login_needed(&anyhow::anyhow!("Invite redemption failed with HTTP 502")),
            None
        );
    }
}

#[cfg(test)]
mod relay_notice_tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use crate::protocol::{SessionError, SessionErrorCode};

    use super::{TellingPace, Told, tell_until_heard};

    /// Claiming a Notice of the Server goes on, at a pace that slows but is
    /// bounded, until it hears — a Server that could not store its giving at
    /// first is asked again until it can — and stops as soon as it has.
    #[tokio::test]
    async fn a_notice_the_server_did_not_hear_claimed_is_claimed_again_until_it_does() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = tries.clone();
        tokio::time::timeout(
            Duration::from_secs(5),
            tell_until_heard(
                move || {
                    let tried = counted.fetch_add(1, Ordering::SeqCst) + 1;
                    async move {
                        if tried < 4 {
                            Told::Unheard
                        } else {
                            Told::Heard
                        }
                    }
                },
                TellingPace {
                    first: Duration::from_millis(1),
                    longest: Duration::from_millis(2),
                },
            ),
        )
        .await
        .expect("the server is told until it hears");
        assert_eq!(tries.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn only_a_relay_gone_ends_the_telling_without_the_server_hearing() {
        let refused = |code| {
            Err::<bool, _>(anyhow::Error::new(SessionError {
                code,
                message: "the server's own words".to_owned(),
                unreachable: None,
                identity_problem: None,
            }))
        };
        assert_eq!(
            Told::of(&refused(SessionErrorCode::RelayNotFound)),
            Told::Heard
        );
        assert_eq!(
            Told::of(&refused(SessionErrorCode::RelayRecordsUnwritable)),
            Told::Unheard,
            "a server that could not store it is told again"
        );
        assert_eq!(
            Told::of::<bool>(&Err(anyhow::anyhow!(
                "send relay login-needed notice claim"
            ))),
            Told::Unheard,
            "nor a server not reached"
        );
    }
}
