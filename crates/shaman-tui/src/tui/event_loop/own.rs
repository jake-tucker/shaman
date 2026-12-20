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
use shaman_client_runtime::{Client, OwnRequestContext, Refusals, Whereabouts};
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
use super::super::visual_preview::{
    VisualDecodeTarget, VisualExportBytes, VisualStill, VisualStillFailure, VisualStillRequest,
    write_visual_export_atomically,
};
use super::super::{ClipboardRead, EverywhereListRequest};
use super::clipboard_reader::{ClipboardReader, native_clipboard_source};
use shaman_client_model::visuals::VisualStillBytes;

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
    /// Owning SSE stream task for an active Desktop (`D`) interactive pairing
    /// attempt in `/serve`. Aborting drops the loopback HTTP stream immediately
    /// so the Server tears down the attempt as UI closure.
    interactive_desktop: Option<(uuid::Uuid, JoinHandle<()>)>,
    /// Owning SSE stream task for an active Laptop (`L`) interactive pairing
    /// exchange in `/pair`. Aborting drops the loopback HTTP stream immediately
    /// so the Server tears down the exchange as UI closure.
    interactive_laptop: Option<(uuid::Uuid, JoinHandle<()>)>,
    /// In-flight first-use identity capability probe task (including 2s and 8s
    /// wait-acknowledgment ticks).
    first_use_probe: Option<JoinHandle<()>>,
    /// In-flight off-thread PNG decode + protocol encode tasks for published
    /// HTML visual stills, keyed by request so completed or shut-down tasks
    /// clean up cleanly.
    visual_still_decodes: HashMap<VisualStillRequest, JoinHandle<()>>,
}

impl TuiClient {
    pub(super) fn new() -> Self {
        Self {
            clipboard_reader: ClipboardReader::new(native_clipboard_source),
            listing_models: None,
            relay_followers: HashMap::new(),
            notice_claimant: uuid::Uuid::new_v4(),
            title_proposal: None,
            interactive_desktop: None,
            interactive_laptop: None,
            first_use_probe: None,
            visual_still_decodes: HashMap::new(),
        }
    }

    fn spawn_first_use_identity_probe(
        &mut self,
        commands: Administration,
        answers: Answers<ApplicationEvent>,
    ) {
        if let Some(earlier) = self.first_use_probe.take() {
            earlier.abort();
        }
        self.first_use_probe = Some(tokio::spawn(async move {
            let checklist = crate::tui::identity_step::default_probe_checklist();
            let slow_answers = answers.clone();
            let slow_checklist = checklist.clone();
            let timers = tokio::spawn(async move {
                tokio::time::sleep(crate::tui::identity_step::SLOW_WAIT_AT).await;
                let _ = slow_answers.send(ApplicationEvent::IdentityFirstUseProgress {
                    checklist: slow_checklist.clone(),
                    elapsed: crate::tui::identity_step::SLOW_WAIT_AT,
                });
                let remainder = crate::tui::identity_step::LONG_WAIT_AT
                    .saturating_sub(crate::tui::identity_step::SLOW_WAIT_AT);
                tokio::time::sleep(remainder).await;
                let _ = slow_answers.send(ApplicationEvent::IdentityFirstUseProgress {
                    checklist: slow_checklist,
                    elapsed: crate::tui::identity_step::LONG_WAIT_AT,
                });
            });
            let result = probe_first_use_identity(&commands).await;
            timers.abort();
            let _ = answers.send(ApplicationEvent::IdentityFirstUseProbed(result));
        }));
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
    /// Keep only the live interactive pairing SSE streams still displayed on
    /// `/serve` (`desktop`) and `/pair` (`laptop`); abort and drop any stream
    /// whose UI has closed so the Server immediately observes `UiClosed`.
    KeepInteractiveOwners {
        desktop: Option<uuid::Uuid>,
        laptop: Option<uuid::Uuid>,
    },
    /// Decode fetched still bytes for a published HTML visual and pre-encode
    /// them for `target` off the UI thread.
    DecodeVisualStill {
        request: VisualStillRequest,
        bytes: VisualStillBytes,
        target: VisualDecodeTarget,
    },
    /// Passively reads local `ServingStanding` (UDP bind status and forwarding
    /// warnings) when `/serve` opens.
    ReadServingStanding,
    /// Write fetched standalone HTML visual bytes atomically to `destination`
    /// on the viewing device without ever auto-opening the file.
    SaveVisualExport {
        destination: std::path::PathBuf,
        bytes: VisualExportBytes,
    },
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
    /// Decoded (or failed) still preview for a published HTML visual.
    VisualStill(ApplicationEvent),
    /// Result of saving a standalone HTML visual export on the viewing device.
    VisualExport(ApplicationEvent),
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
            TuiRequest::KeepTitleProposal(awaited) => {
                if let Some((_, task)) = self
                    .title_proposal
                    .take_if(|(request, _)| Some(*request) != awaited)
                {
                    task.abort();
                }
            }
            TuiRequest::KeepInteractiveOwners { desktop, laptop } => {
                if let Some((_, task)) = self
                    .interactive_desktop
                    .take_if(|(owner, _)| Some(*owner) != desktop)
                {
                    task.abort();
                }
                if let Some((_, task)) = self
                    .interactive_laptop
                    .take_if(|(owner, _)| Some(*owner) != laptop)
                {
                    task.abort();
                }
            }
            TuiRequest::ReadServingStanding => {
                spawn_serving_standing(
                    context.managed.administration(),
                    Answers::to(&context, TuiAnswer::Pairing),
                );
            }
            TuiRequest::DecodeVisualStill {
                request,
                bytes,
                target,
            } => {
                let answers = Answers::to(&context, TuiAnswer::VisualStill);
                let task = tokio::spawn(async move {
                    let decoded = tokio::task::spawn_blocking(move || {
                        VisualStill::decode_for(&bytes.0, target)
                    })
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result);
                    let event = match decoded {
                        Ok(still) => ApplicationEvent::VisualStill { request, still },
                        Err(error) => {
                            tracing::warn!("could not decode visual still preview: {error:#}");
                            ApplicationEvent::VisualStillFailed {
                                request,
                                failure: VisualStillFailure::Refused(
                                    "Could not decode visual preview.".to_owned(),
                                ),
                            }
                        }
                    };
                    let _ = answers.send(event);
                });
                if let Some(previous) = self.visual_still_decodes.insert(request, task) {
                    previous.abort();
                }
            }
            TuiRequest::SaveVisualExport { destination, bytes } => {
                let answers = Answers::to(&context, TuiAnswer::VisualExport);
                tokio::spawn(async move {
                    let outcome = tokio::task::spawn_blocking(move || {
                        write_visual_export_atomically(&destination, &bytes.0)
                    })
                    .await
                    .map_err(|err| format!("Visual export write task failed: {err}"))
                    .and_then(|res| res);
                    let _ = answers.send(ApplicationEvent::VisualExportFinished { outcome });
                });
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
            TuiAnswer::VisualStill(
                ApplicationEvent::VisualStill { request, .. }
                | ApplicationEvent::VisualStillFailed { request, .. },
            ) => {
                self.visual_still_decodes.remove(request);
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
        if let Some((_, task)) = self.interactive_desktop.take() {
            task.abort();
        }
        if let Some((_, task)) = self.interactive_laptop.take() {
            task.abort();
        }
        self.clipboard_reader.shutdown();
        for (_, task) in self.visual_still_decodes.drain() {
            task.abort();
        }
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
                context.refusals(),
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
                    context.refusals(),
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
                    managed.session_commands_for(session.origin.clone()),
                    session,
                    request,
                    context.refusals(),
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
                    context.refusals(),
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
                let task =
                    spawn_model_listing(commands, request.clone(), context.refusals(), results);
                self.listing_models = Some((request, task));
            }
            ApplicationTransition::UpdateApprovalPosture { session, request } => {
                spawn_approval_posture_update(
                    managed.session_commands_for(session.origin.clone()),
                    session,
                    context.whereabouts.session.clone(),
                    request,
                    context.refusals(),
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
                spawn_serving_standing(managed.administration(), pairing());
                spawn_serving_preparation(managed.administration(), request, pairing());
            }
            ApplicationTransition::IssueInvite { request, issuance } => {
                spawn_invite_issuance(managed.administration(), request, issuance, pairing());
            }
            ApplicationTransition::UpdatePeer {
                request,
                peer_id,
                update,
            } => {
                spawn_peer_update(
                    managed.administration(),
                    request,
                    peer_id,
                    update,
                    pairing(),
                );
            }
            ApplicationTransition::RemovePeer(peer_id) => {
                spawn_peer_removal(managed.administration(), Some(peer_id), pairing());
            }
            ApplicationTransition::RemoveEveryPeer => {
                spawn_peer_removal(managed.administration(), None, pairing());
            }
            ApplicationTransition::RemoveRemote(name) => {
                spawn_remote_removal(managed.administration(), name, pairing());
            }
            ApplicationTransition::CheckRemoteConnectivity(name) => {
                spawn_check_connectivity(managed.administration(), name, pairing());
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
            ApplicationTransition::BeginFirstUseIdentity { follow } => {
                if let Some(next) = follow {
                    match *next {
                        ApplicationTransition::BeginConnecting => {
                            spawn_remote_listing(managed.administration(), pairing());
                        }
                        ApplicationTransition::BeginPairing(request) => {
                            spawn_remote_listing(managed.administration(), pairing());
                            spawn_machine_finding(managed.administration(), request, pairing());
                        }
                        ApplicationTransition::ListRelays(request) => {
                            spawn_relay_listing(managed.administration(), request, relays());
                        }
                        _ => {}
                    }
                }
                let answers = Answers::to(context, TuiAnswer::Identity);
                self.spawn_first_use_identity_probe(managed.administration(), answers);
            }
            ApplicationTransition::PrepareFirstUseIdentity(target) => {
                if let Some(probe) = self.first_use_probe.take() {
                    probe.abort();
                }
                let commands = managed.administration();
                let answers = Answers::to(context, TuiAnswer::Identity);
                tokio::spawn(async move {
                    let event = prepare_first_use_identity(&commands, target).await;
                    let _ = answers.send(event);
                });
            }
            ApplicationTransition::RetryFirstUseIdentityProbe => {
                let answers = Answers::to(context, TuiAnswer::Identity);
                self.spawn_first_use_identity_probe(managed.administration(), answers);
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
            ApplicationTransition::OpenInteractiveDesktop(request) => {
                if let Some((_, previous)) = self.interactive_desktop.take() {
                    previous.abort();
                }
                let owner_id = request.owner_id;
                let task =
                    spawn_interactive_desktop_stream(managed.administration(), request, pairing());
                self.interactive_desktop = Some((owner_id, task));
            }
            ApplicationTransition::SubmitInteractiveDesktopCode(request) => {
                spawn_interactive_desktop_code(managed.administration(), request, pairing());
            }
            ApplicationTransition::CancelInteractiveDesktop { owner_id } => {
                let commands = managed.administration();
                let results = pairing();
                let stream_task = self
                    .interactive_desktop
                    .take_if(|(active, _)| *active == owner_id)
                    .map(|(_, task)| task);
                tokio::spawn(async move {
                    let answer = commands
                        .cancel_interactive_desktop(
                            crate::protocol::interactive_pairing::CancelInteractiveRequest {
                                owner_id,
                            },
                        )
                        .await;
                    if let Some(task) = stream_task {
                        task.abort();
                    }
                    let answer = match answer {
                        Ok(answer) => answer,
                        Err(_) => {
                            crate::protocol::interactive_pairing::InteractiveDesktopCancelAnswer::Ok {
                                outcome: crate::protocol::interactive_pairing::InteractiveDesktopCancelOutcome::AlreadyClosed {
                                    reason: crate::protocol::interactive_pairing::InteractiveDesktopCloseReason::Disconnected,
                                },
                            }
                        }
                    };
                    let _ = results
                        .send(PairingResult::InteractiveDesktopCancelAnswered { owner_id, answer });
                });
            }
            ApplicationTransition::StartInteractiveLaptop(request) => {
                if let Some((_, previous)) = self.interactive_laptop.take() {
                    previous.abort();
                }
                let owner_id = request.owner_id;
                let task =
                    spawn_interactive_laptop_stream(managed.administration(), request, pairing());
                self.interactive_laptop = Some((owner_id, task));
            }
            ApplicationTransition::SubmitInteractiveLaptopCode(request) => {
                spawn_interactive_laptop_code(managed.administration(), request, pairing());
            }
            ApplicationTransition::CancelInteractiveLaptop { owner_id } => {
                let commands = managed.administration();
                let stream_task = self
                    .interactive_laptop
                    .take_if(|(active, _)| *active == owner_id)
                    .map(|(_, task)| task);
                tokio::spawn(async move {
                    let _ = commands
                        .cancel_interactive_laptop(
                            crate::protocol::interactive_pairing::CancelInteractiveRequest {
                                owner_id,
                            },
                        )
                        .await;
                    if let Some(task) = stream_task {
                        task.abort();
                    }
                });
            }
            ApplicationTransition::PreviewInvite { request, invite } => {
                spawn_invite_preview(managed.administration(), request, invite, pairing());
            }
            ApplicationTransition::PrepareInvite { request, prepare } => {
                spawn_invite_prepare(managed.administration(), request, prepare, pairing());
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
        addresses_unavailable: Option<String>,
    },
    PreparationFailed {
        request: crate::tui::ServeRequest,
        error: String,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    InviteIssued {
        request: crate::tui::ServeRequest,
        invite: crate::protocol::IssuedInvite,
    },
    InviteIssuanceFailed {
        request: crate::tui::ServeRequest,
        error: String,
        identity_problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
    PeerUpdateAnswered {
        request: crate::tui::ServeRequest,
        result: Result<(), String>,
    },
    PeersRemoved,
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
    InteractiveDesktopUpdated {
        owner_id: uuid::Uuid,
        state: crate::protocol::interactive_pairing::InteractiveDesktopState,
    },
    InteractiveDesktopOpenFailed {
        owner_id: uuid::Uuid,
        error: String,
    },
    InteractiveDesktopCodeAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveDesktopSubmitAnswer,
    },
    InteractiveDesktopCancelAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveDesktopCancelAnswer,
    },
    InteractiveLaptopUpdated {
        owner_id: uuid::Uuid,
        state: crate::protocol::interactive_pairing::InteractiveLaptopState,
    },
    InteractiveLaptopStartFailed {
        owner_id: uuid::Uuid,
        error: String,
    },
    InteractiveLaptopCodeAnswered {
        owner_id: uuid::Uuid,
        answer: crate::protocol::interactive_pairing::InteractiveLaptopSubmitAnswer,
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
    InvitePrepared {
        request: crate::tui::ConnectRequest,
        prepared: crate::protocol::PreparedInvite,
    },
    InvitePrepareFailed {
        request: crate::tui::ConnectRequest,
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
    RemoteConnectivityUpdated(Vec<crate::protocol::RemoteConnectivitySnapshot>),
    ServingStandingRead(crate::protocol::ServingStanding),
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

fn identity_failure_parts(error: &anyhow::Error) -> (String, String) {
    match identity_problem(error) {
        Some(problem) => (problem.cause, problem.remediation),
        None => (
            session_error(error)
                .map_or_else(|| format!("{error:#}"), |refusal| refusal.message.clone()),
            String::new(),
        ),
    }
}

fn first_use_prepared_notice(
    target: crate::tui::identity_step::FirstUseTarget,
    backing: &crate::protocol::IdentityBacking,
) -> String {
    let store = match backing {
        crate::protocol::IdentityBacking::Hardware { backend, .. } => format!("the {backend}"),
        crate::protocol::IdentityBacking::Software {
            tier: crate::protocol::SoftwareFallbackTier::System,
            ..
        } => "the platform credential store".to_owned(),
        crate::protocol::IdentityBacking::Software {
            tier: crate::protocol::SoftwareFallbackTier::File,
            ..
        } => "an owner-only file".to_owned(),
        crate::protocol::IdentityBacking::Software {
            tier: crate::protocol::SoftwareFallbackTier::Unknown,
            ..
        } => "software".to_owned(),
        crate::protocol::IdentityBacking::None => match target {
            crate::tui::identity_step::FirstUseTarget::Software(
                crate::protocol::SoftwareFallbackTier::System,
            ) => "the platform credential store".to_owned(),
            crate::tui::identity_step::FirstUseTarget::Software(
                crate::protocol::SoftwareFallbackTier::File,
            ) => "an owner-only file".to_owned(),
            crate::tui::identity_step::FirstUseTarget::Software(
                crate::protocol::SoftwareFallbackTier::Unknown,
            ) => "software".to_owned(),
            crate::tui::identity_step::FirstUseTarget::HardwareMlDsa87
            | crate::tui::identity_step::FirstUseTarget::HardwareMlDsa65
            | crate::tui::identity_step::FirstUseTarget::Hybrid => "hardware".to_owned(),
        },
    };
    format!("Identity kept in {store} ({})", target.algorithm_label())
}

fn first_use_prepared_notice_from_status(
    target: crate::tui::identity_step::FirstUseTarget,
    status: &crate::protocol::IdentityStatus,
) -> String {
    if let Some(crate::protocol::LocalIdentityRecordState::Present {
        storage, algorithm, ..
    }) = &status.record
    {
        let mut chars = storage.chars();
        let lowered = match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect::<String>(),
            None => String::new(),
        };
        if lowered.starts_with("in ") || lowered.starts_with("split ") {
            return format!("Identity {lowered} ({algorithm})");
        }
        return format!("Identity kept in {lowered} ({algorithm})");
    }
    first_use_prepared_notice(target, &status.backing)
}

async fn prepare_first_use_identity(
    commands: &Administration,
    target: crate::tui::identity_step::FirstUseTarget,
) -> ApplicationEvent {
    use crate::{
        protocol::{IdentityEnsureRequest, IdentityStrategyChoice},
        tui::identity_step::FirstUseTarget,
    };

    let request = match target {
        FirstUseTarget::HardwareMlDsa87 | FirstUseTarget::HardwareMlDsa65 => {
            IdentityEnsureRequest {
                strategy: Some(IdentityStrategyChoice::Hardware),
                software_store: None,
            }
        }
        FirstUseTarget::Hybrid => IdentityEnsureRequest {
            strategy: Some(IdentityStrategyChoice::Hybrid),
            software_store: None,
        },
        FirstUseTarget::Software(tier) => IdentityEnsureRequest {
            strategy: Some(IdentityStrategyChoice::Software),
            software_store: Some(tier),
        },
    };
    let prepared = commands
        .ensure_identity(request)
        .await
        .map(|ensured| first_use_prepared_notice_from_status(target, &ensured.status));
    match prepared {
        Ok(notice) => ApplicationEvent::IdentityFirstUsePrepared {
            notice: Some(notice),
        },
        Err(error) => {
            let (cause, remediation) = identity_failure_parts(&error);
            ApplicationEvent::IdentityFirstUseFailed { cause, remediation }
        }
    }
}

async fn probe_first_use_identity(
    commands: &Administration,
) -> crate::tui::identity_step::FirstUseProbeResult {
    use crate::tui::identity_step::{FirstUseProbeResult, probe_result_from_status};

    let status = match commands.identity_status(true).await {
        Ok(status) => status,
        Err(error) => {
            let (cause, remediation) = identity_failure_parts(&error);
            return FirstUseProbeResult::Blocked {
                cause,
                remediation: if remediation.is_empty() {
                    "Press r to check again.".to_owned()
                } else {
                    remediation
                },
                folded_summary: "Could not reach the server to check identity storage".to_owned(),
            };
        }
    };
    probe_result_from_status(&status)
}

/// The Relay a refusal says a login is needed at, where that is why: what
/// the Server's typed reason names, never what its words say.
fn relay_login_needed(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<crate::protocol::SessionError>()?
        .unreachable
        .as_ref()?
        .relay_login_needed()
        .map(str::to_owned)
}

fn spawn_interactive_desktop_stream(
    commands: Administration,
    request: crate::protocol::interactive_pairing::OpenInteractiveDesktopRequest,
    results: Answers<PairingResult>,
) -> JoinHandle<()> {
    let owner_id = request.owner_id;
    tokio::spawn(async move {
        let mut stream = match commands.open_interactive_desktop(request).await {
            Ok(stream) => stream,
            Err(error) => {
                let _ = results.send(PairingResult::InteractiveDesktopOpenFailed {
                    owner_id,
                    error: error.to_string(),
                });
                return;
            }
        };
        let mut settled = false;
        while let Some(item) = stream.next().await {
            match item {
                Ok(state) => {
                    let closed = matches!(
                        state,
                        crate::protocol::interactive_pairing::InteractiveDesktopState::Closed { .. }
                    );
                    if results
                        .send(PairingResult::InteractiveDesktopUpdated { owner_id, state })
                        .is_err()
                        || closed
                    {
                        settled = true;
                        break;
                    }
                }
                Err(error) => {
                    let _ = results.send(PairingResult::InteractiveDesktopOpenFailed {
                        owner_id,
                        error: error.to_string(),
                    });
                    settled = true;
                    break;
                }
            }
        }
        if !settled {
            let _ = results.send(PairingResult::InteractiveDesktopUpdated {
                owner_id,
                state: crate::protocol::interactive_pairing::InteractiveDesktopState::Closed {
                    reason: crate::protocol::interactive_pairing::InteractiveDesktopCloseReason::Disconnected,
                },
            });
        }
    })
}

fn spawn_interactive_desktop_code(
    commands: Administration,
    request: crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest,
    results: Answers<PairingResult>,
) {
    let owner_id = request.owner_id;
    tokio::spawn(async move {
        let answer = match commands.submit_interactive_desktop_code(request).await {
            Ok(answer) => answer,
            Err(error) => {
                crate::protocol::interactive_pairing::InteractiveDesktopSubmitAnswer::Err {
                    error:
                        crate::protocol::interactive_pairing::InteractiveCodeSubmitError::Closed {
                            notice: error.to_string(),
                        },
                }
            }
        };
        let _ = results.send(PairingResult::InteractiveDesktopCodeAnswered { owner_id, answer });
    });
}

fn spawn_interactive_laptop_stream(
    commands: Administration,
    request: crate::protocol::interactive_pairing::StartInteractiveLaptopRequest,
    results: Answers<PairingResult>,
) -> JoinHandle<()> {
    let owner_id = request.owner_id;
    tokio::spawn(async move {
        let mut stream = match commands.start_interactive_laptop(request).await {
            Ok(stream) => stream,
            Err(error) => {
                let _ = results.send(PairingResult::InteractiveLaptopStartFailed {
                    owner_id,
                    error: error.to_string(),
                });
                return;
            }
        };
        let mut settled = false;
        while let Some(item) = stream.next().await {
            match item {
                Ok(state) => {
                    let is_terminal = matches!(
                        state,
                        crate::protocol::interactive_pairing::InteractiveLaptopState::Delivered { .. }
                            | crate::protocol::interactive_pairing::InteractiveLaptopState::Closed { .. }
                    );
                    if results
                        .send(PairingResult::InteractiveLaptopUpdated { owner_id, state })
                        .is_err()
                        || is_terminal
                    {
                        settled = true;
                        break;
                    }
                }
                Err(error) => {
                    let _ = results.send(PairingResult::InteractiveLaptopStartFailed {
                        owner_id,
                        error: error.to_string(),
                    });
                    settled = true;
                    break;
                }
            }
        }
        if !settled {
            let _ = results.send(PairingResult::InteractiveLaptopUpdated {
                owner_id,
                state: crate::protocol::interactive_pairing::InteractiveLaptopState::Closed {
                    reason: crate::protocol::interactive_pairing::InteractiveLaptopCloseReason::Disconnected,
                },
            });
        }
    })
}

fn spawn_interactive_laptop_code(
    commands: Administration,
    request: crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest,
    results: Answers<PairingResult>,
) {
    let owner_id = request.owner_id;
    tokio::spawn(async move {
        let answer = match commands.submit_interactive_laptop_code(request).await {
            Ok(answer) => answer,
            Err(error) => {
                crate::protocol::interactive_pairing::InteractiveLaptopSubmitAnswer::Err {
                    error:
                        crate::protocol::interactive_pairing::InteractiveCodeSubmitError::Closed {
                            notice: error.to_string(),
                        },
                }
            }
        };
        let _ = results.send(PairingResult::InteractiveLaptopCodeAnswered { owner_id, answer });
    });
}

fn spawn_invite_prepare(
    commands: Administration,
    request: crate::tui::ConnectRequest,
    prepare: crate::protocol::PrepareInviteRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = match commands.prepare_invite(prepare).await {
            Ok(prepared) => PairingResult::InvitePrepared { request, prepared },
            Err(error) => PairingResult::InvitePrepareFailed {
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

/// Lists saved Remotes passively without initiating network diagnostic probes
/// (ADR-0124, #1176). Connectivity is checked only on explicit `Check
/// connectivity` (`spawn_check_connectivity`).
fn spawn_remote_listing(commands: Administration, results: Answers<PairingResult>) {
    tokio::spawn(async move {
        let remotes = match commands.list_remotes().await {
            Ok(remotes) => remotes,
            Err(error) => {
                let _ = results.send(PairingResult::RemoteListingFailed(error.to_string()));
                return;
            }
        };
        let _ = results.send(PairingResult::RemotesListed(remotes));
        if let Ok(snapshots) = commands.remote_connectivity().await {
            let _ = results.send(PairingResult::RemoteConnectivityUpdated(snapshots));
        }
    });
}

fn spawn_serving_standing(commands: Administration, results: Answers<PairingResult>) {
    tokio::spawn(async move {
        if let Ok(standing) = commands.serving_standing().await {
            let _ = results.send(PairingResult::ServingStandingRead(standing));
        }
    });
}

/// Runs one explicit bounded connectivity check for `name` (independent of
/// active session/catalog streams), bounded by the shared 10 s deadline
/// (ADR-0124, Spec #1168).
fn spawn_check_connectivity(
    commands: Administration,
    name: String,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let deadline = shaman_client_model::connectivity::CHECK_TOTAL_DEADLINE;
        let result = match tokio::time::timeout(deadline, commands.probe_remote(&name)).await {
            Ok(outcome) => outcome.map_err(|error| error.to_string()),
            Err(_) => Err("connectivity check timed out".to_owned()),
        };
        let _ = results.send(PairingResult::RemoteProbed { name, result });
        if let Ok(snapshots) = commands.remote_connectivity().await {
            let _ = results.send(PairingResult::RemoteConnectivityUpdated(snapshots));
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
            Ok(preparation) => {
                let mut candidates = preparation.addresses;
                if let Some(wsl_way) = preparation.wsl_way {
                    candidates.push(wsl_way);
                }
                PairingResult::Prepared {
                    request,
                    settings: preparation.settings.map(Box::new),
                    candidates,
                    addresses_unavailable: preparation.addresses_unavailable,
                }
            }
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
        let result = match commands.issue_invite(issuance).await {
            Ok(invite) => PairingResult::InviteIssued { request, invite },
            Err(error) => PairingResult::InviteIssuanceFailed {
                request,
                identity_problem: identity_problem(&error),
                error: error.to_string(),
            },
        };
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

/// Asks for one change of what the Peer `peer_id` may do here.
fn spawn_peer_update(
    commands: Administration,
    request: crate::tui::ServeRequest,
    peer_id: String,
    update: crate::protocol::UpdatePeerRequest,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let result = commands
            .update_peer(&peer_id, &update)
            .await
            .map(drop)
            .map_err(|error| error.to_string());
        let _ = results.send(PairingResult::PeerUpdateAnswered { request, result });
    });
}

/// Ends the Pairing with the Peer `peer_id`, or with every one where it names
/// none.
fn spawn_peer_removal(
    commands: Administration,
    peer_id: Option<String>,
    results: Answers<PairingResult>,
) {
    tokio::spawn(async move {
        let removed = match peer_id {
            Some(peer_id) => commands.remove_peer(&peer_id).await,
            None => commands.remove_every_peer().await.map(drop),
        };
        let _ = results.send(match removed {
            Ok(()) => PairingResult::PeersRemoved,
            Err(error) => PairingResult::OperationFailed(error.to_string()),
        });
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
    refusals: Refusals,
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
            Err(error) => Some(error),
        };
        let result = match commands.refresh_models().await {
            Ok(catalog) => ModelPickerResult::Refreshed { request, catalog },
            Err(error) => ModelPickerResult::Failed {
                error: refusals.catalog_said(request.outlook(), listing_error.as_ref(), &error),
                request,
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
    refusals: Refusals,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match commands
            .update_approval_posture(session.session_id, request)
            .await
        {
            Ok(_) => OwnSubmissionResult::OperationSucceeded,
            Err(error) => OwnSubmissionResult::OperationFailed {
                error: refusals.said(&session.origin, &error),
                session,
                asked_from,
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
        refusals: &Refusals,
    ) -> OwnSubmissionResult {
        match self {
            Self::DeleteSession { session_id } => match commands.delete_session(session_id).await {
                Ok(()) => OwnSubmissionResult::OperationSucceeded,
                Err(error) => OwnSubmissionResult::SessionDeletionFailed {
                    error: refusals.said(&session.origin, &error),
                    session,
                },
            },
            // The catalog carries the resulting `TitleChanged` change to
            // every client, this one included, so nothing further is done
            // with the answered summary beyond reporting failure.
            Self::SetSessionIcon { session_id, icon } => {
                match commands.set_session_icon(session_id, &icon).await {
                    Ok(_) => OwnSubmissionResult::OperationSucceeded,
                    Err(error) => OwnSubmissionResult::OperationFailed {
                        error: refusals.said(&session.origin, &error),
                        session,
                        asked_from: None,
                    },
                }
            }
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
                    _ => delivery
                        .err()
                        .map(|error| refusals.said_of(&session, &error)),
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
    refusals: Refusals,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        if let Err(error) = commands.set_workspace_icon(&workspace_id, &icon).await {
            let _ = results.send(OwnSubmissionResult::WorkspaceIconSetFailed {
                error: refusals.said(&origin, &error),
                origin,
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
    refusals: Refusals,
    answers: Answers<ApplicationEvent>,
) {
    tokio::spawn(async move {
        let answer = match commands.set_session_title(session.session_id, &title).await {
            Ok(_) => ApplicationEvent::SessionTitleSaved { session },
            Err(error) => ApplicationEvent::SessionTitleSetFailed {
                error: refusals.said(&session.origin, &error),
                session,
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
    session: SessionReference,
    request: uuid::Uuid,
    refusals: Refusals,
    answers: Answers<ApplicationEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let result = commands
            .propose_session_title(session.session_id)
            .await
            .map_err(|error| refusals.said_at_length(&session.origin, &error));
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
    refusals: Refusals,
    results: Answers<OwnSubmissionResult>,
) {
    tokio::spawn(async move {
        let result = match operation.run(commands, session, &refusals).await {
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
mod remote_refusal_tests {
    use std::time::Duration;

    use shaman_client::{
        SessionCommandTimings, SessionCommands,
        testing::{Answering, refusal},
    };
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::protocol::{PeerCapability, SessionError, WorkspaceId};

    const READ_ONLY: &str =
        "Read-only access on studio — ask its owner to allow operating sessions";

    /// Commands a Server refuses for what this side may not do there.
    fn refused() -> SessionCommands {
        SessionCommands::new(
            Answering::new(|_| async {
                Ok(refusal(
                    http::StatusCode::FORBIDDEN,
                    &SessionError::capability_required(PeerCapability::SessionsOperate),
                ))
            }),
            SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(1),
                max_recovery_backoff: Duration::from_millis(1),
                attachment_fetch_timeout: Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        )
    }

    fn answers<T>(answer: fn(T) -> TuiAnswer) -> (Answers<T>, UnboundedReceiver<TuiAnswer>) {
        let (sender, answered) = unbounded_channel();
        (Answers { sender, answer }, answered)
    }

    /// What the reader is told where one of the TUI's own requests was refused.
    async fn told(mut answered: UnboundedReceiver<TuiAnswer>) -> String {
        let answer = tokio::time::timeout(Duration::from_secs(5), answered.recv())
            .await
            .expect("the request is answered")
            .expect("the request is answered before it ends");
        match answer {
            TuiAnswer::Submission(
                OwnSubmissionResult::OperationFailed { error, .. }
                | OwnSubmissionResult::SessionDeletionFailed { error, .. }
                | OwnSubmissionResult::WorkspaceIconSetFailed { error, .. },
            )
            | TuiAnswer::Renamed(
                ApplicationEvent::SessionTitleSetFailed { error, .. }
                | ApplicationEvent::TitleProposed {
                    result: Err(error), ..
                },
            )
            | TuiAnswer::Models(ModelPickerResult::Failed { error, .. }) => error,
            _ => panic!("a refusal is a failure"),
        }
    }

    /// Each says so in the words it would have been refused in before it was
    /// asked, as the desktop app does, and not in the Server's.
    #[tokio::test]
    async fn what_a_remote_does_not_allow_is_refused_in_the_words_every_client_uses() {
        let origin = Outlook::Remote("studio".to_owned());
        let session = SessionReference::new(origin.clone(), SessionId::new());
        let session_id = session.session_id;
        let refusals = Refusals::default;

        for operation in [
            OwnSessionOperation::DeleteSession { session_id },
            OwnSessionOperation::SetSessionIcon {
                session_id,
                icon: "rocket".to_owned(),
            },
        ] {
            let (results, answered) = answers(TuiAnswer::Submission);
            spawn_own_session_operation(
                refused(),
                session.clone(),
                None,
                operation,
                refusals(),
                results,
            );
            assert_eq!(told(answered).await, READ_ONLY);
        }

        let (results, answered) = answers(TuiAnswer::Submission);
        spawn_approval_posture_update(
            refused(),
            session.clone(),
            None,
            UpdateApprovalPostureRequest { posture: None },
            refusals(),
            results,
        );
        assert_eq!(told(answered).await, READ_ONLY);

        let (results, answered) = answers(TuiAnswer::Submission);
        spawn_workspace_icon_set(
            refused(),
            origin.clone(),
            WorkspaceId("workspace".to_owned()),
            "rocket".to_owned(),
            refusals(),
            results,
        );
        assert_eq!(told(answered).await, READ_ONLY);

        let (results, answered) = answers(TuiAnswer::Models);
        spawn_model_listing(
            refused(),
            ModelListRequest::new(1, origin),
            refusals(),
            results,
        );
        assert_eq!(told(answered).await, READ_ONLY);

        let (results, answered) = answers(TuiAnswer::Renamed);
        spawn_session_title_set(
            refused(),
            session.clone(),
            "A better title".to_owned(),
            refusals(),
            results,
        );
        assert_eq!(told(answered).await, READ_ONLY);

        let (results, answered) = answers(TuiAnswer::Renamed);
        spawn_title_proposal(
            refused(),
            session,
            uuid::Uuid::new_v4(),
            refusals(),
            results,
        );
        assert_eq!(told(answered).await, READ_ONLY);
    }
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
                unreachable,
                ..SessionError::new(
                    code,
                    format!("this server holds no login at the relay at {RELAY}"),
                )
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
                    account: Box::new(crate::protocol::RelayAccount {
                        provider: "github".to_owned(),
                        username: "octocat".to_owned(),
                    }),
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
            Err::<bool, _>(anyhow::Error::new(SessionError::new(
                code,
                "the server's own words",
            )))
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
