//! What the window holds of its Server: the shared model (`shaman-client-model`'s [`ClientModel`], the TUI's too),
//! living in Rune's state for the window, how what the run hands over lands in it, and what the reader's acts ask.
//!
//! The model lives on another thread than the runtime, which drives it through what the app supplies the runtime
//! ([`crate::run::Desktop`]). So what lands here keeps the contract [`shaman_client_runtime::Runtime::run`] states for a
//! model held so: every reply goes back through the one [`Replier`] the run handed over
//! ([`StartEvent::Running`](crate::start::StartEvent::Running)); each handed event is taken through [`Replier::take`],
//! which refuses it where the model has moved past it; a reader's act is replied to as it is applied, before the model
//! takes anything else, which Rune's handlers, running one at a time on the window's thread, give for nothing; the asks
//! each of the model's outcomes owes are asked by [`shaman_client_runtime::owed`]; and what the window wants kept rides
//! on every reply, the one that answers an event among them.
//!
//! What the model's entrance takes as the runtime hands it is translated once, by
//! [`shaman_client_runtime::taking::model_event`]. The rest is the window's, as it is any Client's that drives the
//! model's entrance: a listing into the Sidebar's listing the model holds, a stream that ended into a new subscription,
//! a lifecycle event's Session catalog into that listing. The timers the window waits on with the model are the
//! runtime's, asked for in what the window wants: the grace timers for recovering Origins, when a Session on its way
//! open or a Subagent tree is to say it is loading, the per-tree Subagent subscription, and the ticks a running
//! command the reader can see grows into its live tail on, all of which the model keeps.
//!
//! The composer's text, caret and selection are the window's own; the draft it edits is the model's, kept under the
//! Session in view. Each edit is handed to that draft as it is made, and the composer shows that draft afresh whenever
//! the Session in view changes or the model changes the draft itself, as it does when it sends it or gives a Prompt
//! back.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use rune::{LiveRegion, Tx};
use shaman_client_model::{
    announcements::AnnouncementPriority,
    client::CommandAvailability,
    commands::{
        SemanticCommandId, slash_command_invocation_on, slash_text_invocation_on,
        tui_command_unavailable_message, unknown_slash_command_on,
    },
    draft::DraftKey,
    entrance::{
        Applied, ClientEvent, CommandContext, CommandSubject, ReaderAct, SemanticSessionCommand,
    },
    events::{ManagedEvent, SessionEvent},
    landing::ResolvedCheckout,
    listing::{SessionListSurface, listed_context},
    notifications::{NotificationCall, NotificationChange},
    remotes::{OutlookLeftRemote, RemoteRenames, RemotesChanged},
    sidebar::SidebarListingScope,
};
use shaman_client_runtime::{
    Event, Reply, RuntimeEvent, RuntimeRequest, Wants, Whereabouts, owed, taking,
};
use shaman_protocol::{
    Message, MessageRole, MessageStatus, Outlook, PromptDelivery, SessionChange, SessionReference,
    Workspace,
};

use crate::os::NotificationPress;
use crate::run::{Ask, Desktop, Handed, Replier};
use crate::theme::{self, Form};
use crate::window::Window;

/// How the Sidebar's scope and listing follow an Outlook turn.
enum OutlookScopeUpdate {
    /// Deliberate turn via "Look into": show the new Outlook under "All workspaces".
    ResetToAllWorkspaces,
    /// Opening a Session from Everywhere (or another surface): preserve Everywhere via `turn_listing`, otherwise
    /// reset to "All workspaces" and revisit the new Outlook.
    PreserveEverywhereFromRow,
    /// The current Outlook's Remote was removed: keep Everywhere or All workspaces, reset a Workspace scope from the
    /// removed Remote to All workspaces, and revisit Local.
    RemovedRemoteToLocal,
}

impl Window {
    /// The form the window is pinned to paint in, or none, where it paints in the OS's: the one `appearance.mode`
    /// pins in the Server's Settings as the model holds them, and until they arrive the one the window opened pinned
    /// to.
    pub(crate) fn pinned(&self) -> Option<Form> {
        if self.model.settings_received() {
            theme::pinned(Some(self.model.settings().appearance.mode))
        } else {
            self.opened_pinned
        }
    }

    /// Where the window is, as every reply says to the run: the Server it is turned toward and the Session it has
    /// open.
    pub(crate) fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            outlook: self.model.outlook().clone(),
            session: self.model.open().reference().cloned(),
            held_posture: self.model.held_posture().cloned(),
        }
    }

    /// What the run is to keep as the window stands: the 1-second grace timers for recovering Origins (including this
    /// machine's own Server, whose loss stands the reconnect overlay after its grace), the timer that ends the quiet
    /// time of a Session on its way open, the per-tree subscription and its quiet-time deadline while the Aside stands
    /// open, and ticks while a running command or Tool Call the reader can see is still owed its growth into its live
    /// tail, which `transcript.commandAutoExpand` gives it on a tick past its delay; what else moves of its own
    /// accord, Rune moves.
    fn wants(&self) -> Wants {
        Wants {
            awaiting_reconnecting: self.model.connection().origins_awaiting_reconnecting(),
            awaiting_grace: self.model.connection().origins_awaiting_grace(),
            opening_loading: self.model.open().loading_deadline(),
            tree_loading: self
                .panes
                .aside
                .is_open()
                .then(|| {
                    self.model
                        .subagent_tree()
                        .loading_deadline(self.model.open().route(), Instant::now())
                })
                .flatten(),
            subagent_tree: self.model.subagent_tree_request(),
            skills: self
                .skill_catalog_request()
                // No composer stands to complete them in.
                .filter(|_| self.model.why_no_composer().is_none())
                .filter(|request| !self.has_skill_catalog_for(request)),
            thumbnails: self.pictures.awaited_requests(),
            forge_media: self.forge_media.awaited(),
            visual_stills: self.visuals.awaited(),
            visual_documents: self.visuals.awaited_documents(),
            visual_exports: self.visuals.awaited_exports(),
            notification_hold: self.model.next_notification_deadline(),
            ticking: self.model.owes_live_output_growth(),
        }
    }

    /// Remote catalog streams the runtime must keep open for the window: every Remote the Sidebar's scope follows,
    /// the current Outlook where it is a Remote, any Remote carrying Sessions in the followed Subagent tree, and every
    /// paired non-Revoked Remote held for Notifications.
    pub(crate) fn catalog_origins(&self) -> HashSet<Outlook> {
        let mut origins = self.model.sidebar().catalog_origins();
        if matches!(self.model.outlook(), Outlook::Remote(_)) {
            origins.insert(self.model.outlook().clone());
        }
        origins.extend(self.model.subagent_tree().catalog_origins());
        origins.extend(self.model.notification_catalog_origins());
        origins
    }

    /// A run began, its client just attached: the window lists this machine's Sessions, asks its Server where its Landing
    /// stands where it has never asked, and stays in the Session it had open, if any, as a run that ended left it,
    /// asking the new run to attach it afresh. A Session keeps its id
    /// across Servers, so it is attached afresh from whichever Server this run's is, and the reading judged as after
    /// the loss the run's end noted: what a stop withdrew comes back to the composer. One this run's Server does not
    /// hold, where that Server is another instance than the one it was read from, sends the reader to the list with
    /// their draft; one deleted from the very Server it was read from answers as any opening that fails does, saying
    /// so where it stood.
    pub(crate) fn begin_run(&mut self, replier: Replier) {
        self.replier = Some(replier);
        self.model.sidebar_mut().ask_for_sessions();
        let mut asks = self.listing_asks();
        let catalog_origins = self.catalog_origins();
        if !catalog_origins.is_empty()
            && !asks.iter().any(|ask| {
                matches!(
                    ask,
                    Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins { .. })
                )
            })
        {
            asks.push(Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins,
                requests: Vec::new(),
            }));
        }
        if let Some(route) = self.model.open().route() {
            if self.model.is_subagent_session() || self.model.is_subagent_in_tree(route) {
                asks.push(owed::opening_subagent(route.clone()));
            } else {
                asks.push(owed::opening(route.clone()));
            }
        }
        asks.extend(self.resolve_landing());
        if self.metrics.is_open() {
            asks.extend(self.ask_metrics_reads(true));
        }
        self.reread_issues();
        self.collect_visible_picture_asks(&mut asks);
        self.collect_visible_visual_asks(&mut asks);
        self.reply(asks);
    }

    /// The run ended, as its Server stopped or was of another release, or as it failed: nothing more crosses. The
    /// model stays as it stood, its Settings painting the window still and its open Session open, until the next
    /// run's Server says otherwise, and is told its run ended, which none of the run's streams said: what it holds
    /// waiting there is judged as after a loss when next read, and a Session its claim asked for, unanswered, is asked
    /// again of the next run's Server. An instance the start asked for and no Server
    /// answered is asked for no longer.
    pub(crate) fn end_run(&mut self) {
        self.interactive_setup = None;
        self.end_interactive();
        self.offer_setup = false;
        self.model.reset_pairing();
        self.close_invite();
        self.replier = None;
        self.restart.clear();
        self.update.surface = crate::update::Surface::Closed;
        self.close_wsl_quietly();
        self.model.identity_step = Default::default();
        self.settings.close_and_clear();
        self.metrics.clear_in_flight();
        self.onboarding.close();
        let _ = self.dialogs.close_all();
        self.close_palette_quietly();
        self.close_work_quietly();
        let _ = self.close_all_pickers();
        if self.model.diff_sheet().is_some() {
            self.close_diff_sheet();
        }
        if self.pictures.viewer.take().is_some() {
            self.pictures.viewer_zoom.reset();
        }
        self.pictures.clear_in_flight();
        self.forge_media.end_run();
        self.visuals.end_run();
        self.notices
            .withdraw_kind(&crate::notice_strip::StripNoticeKind::VisualCaptureFailure);
        self.mermaid.close_viewer_quietly();
        self.abandon_all_uploads();
        self.composer_attachments.drop_veil = None;
        self.skill_catalog.clear();
        self.composer_completion.reset();
        self.synced_surface = None;
        self.model.note_run_ended();
        // A start that launched a Server and then failed asked for an instance that will not answer.
        self.model.forget_new_instance_asked();
    }

    /// Notes that a start of this window's launched a Server, as "Start server" after a Manual stop and "Try again" may:
    /// the Server the next run attaches to is one this window asked for, whose answering tells the reader of no
    /// restart.
    pub(crate) fn note_new_instance_asked(&mut self) {
        self.model.note_new_instance_asked();
    }

    fn remote_edit_ask(&mut self) -> Option<Ask> {
        self.model
            .remote_editor()
            .take()
            .map(|edit| Ask::Runtime(shaman_client_runtime::RuntimeRequest::RemoteEdit(edit)))
    }

    /// Hands the run what the reader's act asks, at once, as the act is applied. With no run, there is no Server to
    /// ask anything of, and nothing is.
    pub(crate) fn reply(&mut self, mut asks: Vec<Ask>) {
        if self.replier.is_none() {
            // What the model asks of the updater stays its own until a run can carry it out.
            return;
        }
        asks.extend(self.update_asks());
        asks.extend(self.wsl_asks());
        asks.extend(self.relay_asks());
        asks.extend(Ask::discovery(&mut self.model.discovery));
        asks.extend(self.remote_edit_ask());
        asks.extend(self.forge_asks());
        // Before the issues', which carry the statuses of the pull requests it shows.
        asks.extend(self.work_asks());
        asks.extend(self.issues_asks());
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
    }

    /// Takes one event the run handed over and answers it, or, where the model has replied since the run judged it
    /// still awaited, refuses it, to be judged again.
    pub(crate) fn answer(&mut self, tx: &mut Tx, handed: Handed) {
        let whereabouts = self.whereabouts();
        let Some(replier) = self.replier.as_mut() else {
            // The run this was handed by has ended.
            return;
        };
        let Some((ticket, event)) = replier.take(handed, whereabouts) else {
            return;
        };
        let mut asks = self.take(tx, event);
        if !self.approval_presentation_blocked()
            && !self.model.has_open_intervention()
            && self.model.pending_intervention_count() > 0
            && let Some(request) = self
                .model
                .present_intervention(false, std::time::Instant::now())
        {
            asks.push(Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
                session: request.session,
                activity_id: request.activity_id,
                revision: request.revision,
            }));
        }
        self.sync_diffs();
        self.sync_questionnaire_input();
        self.sync_notices();
        if let Some(ask) = self.model.resume_invite_draft() {
            asks.push(Ask::Runtime(
                shaman_client_runtime::RuntimeRequest::VerifyInvite(ask),
            ));
        }
        for origin in self.model.take_login_retries() {
            let request = self.model.sidebar_mut().retry_origin(origin);
            asks.push(Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(request)));
        }
        self.sync_composer_skills_and_completion();
        self.collect_visible_picture_asks(&mut asks);
        self.collect_visible_visual_asks(&mut asks);
        asks.extend(self.update_asks());
        asks.extend(self.wsl_asks());
        asks.extend(self.relay_asks());
        asks.extend(Ask::discovery(&mut self.model.discovery));
        asks.extend(self.remote_edit_ask());
        asks.extend(self.forge_asks());
        // Before the issues', which carry the statuses of the pull requests it shows.
        asks.extend(self.work_asks());
        asks.extend(self.issues_asks());
        self.speak_announcements(tx);
        let reply = Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
        self.show_draft();
    }

    /// Lands one event the run handed over in the model, answering what it owes.
    fn take(&mut self, tx: &mut Tx, event: Event<Desktop>) -> Vec<Ask> {
        let event = match event {
            Event::Runtime(event) => event,
            Event::Thumbnail {
                request,
                attachment_id,
                drawable,
                ..
            } => {
                self.pictures.finish_fetch(request, attachment_id, drawable);
                return Vec::new();
            }
            Event::Own(answer) => return self.take_own(tx, answer),
        };
        let mut catalog_was_unreachable: Option<Outlook> = None;
        let mut remote_failed_origin: Option<Outlook> = None;
        let event = match event {
            RuntimeEvent::Lifecycle(event) => return self.take_lifecycle(tx, event),
            RuntimeEvent::SessionStreamEnded => {
                return owed::after_stream_ended(&self.whereabouts())
                    .into_iter()
                    .collect();
            }
            RuntimeEvent::SessionsListed { request, sessions } => {
                match request.surface() {
                    SessionListSurface::Sidebar => {
                        self.model.sidebar_mut().load(&request, sessions);
                    }
                    SessionListSurface::Notifications => {
                        let moment = Instant::now();
                        let _ = self.apply(ClientEvent::SessionsListed {
                            request,
                            sessions,
                            moment,
                        });
                    }
                    _ => {}
                }
                return self.listing_asks();
            }
            RuntimeEvent::SessionListingFailed { request, error } => {
                match request.surface() {
                    SessionListSurface::Sidebar => {
                        self.model.sidebar_mut().fail_listing(&request, error);
                    }
                    SessionListSurface::Notifications => {
                        let _ = self.apply(ClientEvent::SessionListingFailed { request, error });
                    }
                    _ => {}
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceResolved {
                outlook,
                surface,
                request_id,
                result,
            } => {
                let mut asks = if outlook == *self.model.outlook() {
                    self.take_resolution(surface, request_id, result)
                } else {
                    Vec::new()
                };
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::WorkspacesListed { request, listing } => {
                if request.outlook() == self.model.outlook() {
                    self.model.workspace_picker_mut().load(&request, listing);
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceListingFailed { request, error } => {
                if request.outlook() == self.model.outlook()
                    && (!self.model.connection().is_unreachable(request.outlook())
                        || self.model.workspace_picker().is_loading())
                {
                    self.model
                        .workspace_picker_mut()
                        .fail_listing(&request, error);
                }
                return Vec::new();
            }
            RuntimeEvent::DirectoryListed { listing_id, result } => {
                let server = self.model.directory_browser().server().clone();
                if result.is_err()
                    && self.model.connection().is_unreachable(&server)
                    && !self.model.directory_browser().rows().is_empty()
                {
                    return Vec::new();
                }
                let ask = self.model.directory_browser_mut().load(listing_id, result);
                let field = self.model.directory_browser().field().to_owned();
                if self.pickers.browser_path.text != field {
                    crate::pickers::sync_edit(&mut self.pickers.browser_path, &field);
                }
                let outlook = self.model.directory_browser().server().clone();
                return ask
                    .into_iter()
                    .map(|ask| {
                        Ask::Runtime(RuntimeRequest::ListDirectory {
                            outlook: outlook.clone(),
                            listing_id: ask.listing_id,
                            request: ask.request,
                        })
                    })
                    .collect();
            }
            RuntimeEvent::WorkspaceDescriptionSaved {
                origin,
                workspace_id,
            } => {
                let was_open = self.model.workspace_picker().description_editor_is_open();
                self.model
                    .workspace_picker_mut()
                    .description_saved(&origin, &workspace_id);
                if was_open && !self.model.workspace_picker().description_editor_is_open() {
                    let query = self.model.workspace_picker().query().to_owned();
                    crate::pickers::sync_edit(&mut self.pickers.workspace_search, &query);
                    self.pickers.workspace_search.focused = true;
                }
                return Vec::new();
            }
            RuntimeEvent::WorkspaceDescriptionSetFailed {
                origin,
                workspace_id,
                error,
            } => {
                if origin == *self.model.outlook() {
                    let reopened = self.model.workspace_picker_mut().description_save_failed(
                        &origin,
                        &workspace_id,
                        error,
                    );
                    if reopened
                        && let Some(draft) = self
                            .model
                            .workspace_picker()
                            .description_editor()
                            .map(|editor| editor.text.to_owned())
                    {
                        crate::pickers::sync_edit(&mut self.pickers.description_edit, &draft);
                        self.pickers.description_edit.focused = true;
                    }
                }
                return Vec::new();
            }
            RuntimeEvent::CheckoutRemoval { request_id, result } => {
                return self.take_checkout_removal(request_id, result.map(|outcome| *outcome));
            }
            RuntimeEvent::ModelsListed { request, catalog } => {
                let current = self.model.agent_selection().cloned();
                self.model
                    .model_picker_mut()
                    .load(&request, catalog, current.as_ref());
                return Vec::new();
            }
            RuntimeEvent::ModelsRefreshed { request, catalog } => {
                let current = self.model.agent_selection().cloned();
                let picker = self.model.model_picker_mut();
                picker.load(&request, catalog, current.as_ref());
                picker.finish(&request);
                return Vec::new();
            }
            RuntimeEvent::ModelListingFailed { request, error } => {
                self.model.model_picker_mut().fail(&request, &error);
                return Vec::new();
            }
            RuntimeEvent::SkillsListed { request, catalog } => {
                self.load_skill_catalog(self.model.outlook().clone(), request, catalog);
                return Vec::new();
            }
            RuntimeEvent::SkillListingFailed { request, error } => {
                self.fail_skill_catalog(self.model.outlook().clone(), request, error);
                return Vec::new();
            }
            RuntimeEvent::ApprovalPostureUpdated { session } => {
                self.model.note_posture_update_succeeded(&session);
                return Vec::new();
            }
            RuntimeEvent::ApprovalPostureUpdateFailed { session, error } => {
                self.model.note_posture_update_failed(session);
                self.model.say(error);
                return Vec::new();
            }
            RuntimeEvent::SettingMutated {
                request_id,
                snapshot,
            } => {
                let was = self.pinned();
                let had_settings = self.model.settings_received();
                self.settings.complete_request(request_id);
                let applied = self.apply(ClientEvent::SettingsReported(snapshot));
                self.adopt_settings_effects(tx, had_settings, was, true);
                self.onboarding_settle_setting(request_id, None);
                let mut asks = owed::owed(applied);
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::SettingMutationFailed { request_id, error } => {
                if !self.onboarding_settle_setting(request_id, Some(&error)) {
                    self.handle_setting_mutation_failed(tx, request_id);
                }
                return Vec::new();
            }
            RuntimeEvent::TitleProposalOffered {
                opening_id,
                offered,
            } => {
                self.land_title_proposal_offer(opening_id, offered);
                return Vec::new();
            }
            RuntimeEvent::TitleProposed { request_id, result } => {
                self.land_title_proposal(request_id, result);
                return Vec::new();
            }
            RuntimeEvent::SessionTitleSaved { session } => {
                self.land_session_title_saved(&session);
                return Vec::new();
            }
            RuntimeEvent::SessionTitleSetFailed { session, error } => {
                self.land_session_title_failed(&session, error);
                return Vec::new();
            }
            RuntimeEvent::SessionDeleted { session } => {
                self.land_session_deleted(&session);
                return Vec::new();
            }
            RuntimeEvent::SessionDeletionFailed {
                session,
                code,
                error,
            } => {
                self.land_session_deletion_failed(&session, code, error);
                return Vec::new();
            }
            RuntimeEvent::SessionIconSet { .. } | RuntimeEvent::WorkspaceIconSet { .. } => {
                return Vec::new();
            }
            RuntimeEvent::SessionIconSetFailed { error, .. } => {
                self.land_session_icon_failed(error);
                return Vec::new();
            }
            RuntimeEvent::WorkspaceIconSetFailed { origin, error, .. } => {
                self.land_workspace_icon_failed(&origin, error);
                return Vec::new();
            }
            RuntimeEvent::ContextBreakdownRead { request_id, result } => {
                if self.aside_state.context.expects(request_id) {
                    let _ = self.aside_state.context.receive(request_id, result);
                } else {
                    self.land_context_breakdown(request_id, result);
                }
                return Vec::new();
            }
            RuntimeEvent::UsageMetricsRead { request_id, result } => {
                return self.take_usage_metrics_read(request_id, result.map(|r| *r));
            }
            // The shared model holds what the updater answered, and raises a
            // rollback's Notice where this app was given it.
            RuntimeEvent::Update(answer) => {
                if let Some(handoff) = self.take_update_answer(answer) {
                    self.follow_update(tx, handoff);
                }
                return Vec::new();
            }
            RuntimeEvent::RemoteEdit(answer) => {
                self.remote_edit_answer(answer, tx);
                return Vec::new();
            }
            RuntimeEvent::Interactive(id, update) => {
                if let Some(attempt) = &mut self.interactive {
                    attempt.apply(id, update);
                }
                return Vec::new();
            }
            RuntimeEvent::Discovery(request, answer) => {
                self.model.discovery.receive(request, answer);
                return Vec::new();
            }
            RuntimeEvent::RelayEntries(answer) => {
                self.relay_answer(answer, tx);
                return Vec::new();
            }
            RuntimeEvent::PairingFinished(_, id, result) => {
                self.model.finish_pairing(id, result.as_ref().as_ref());
                return Vec::new();
            }
            RuntimeEvent::InviteVerification(answer) => {
                self.model.receive_verification(answer);
                return Vec::new();
            }
            RuntimeEvent::Identity(answer) => {
                let action = self.model.identity_step.receive(answer);
                if matches!(
                    action,
                    shaman_client_model::identity_step::IdentityStepAction::ServingChanged { .. }
                ) {
                    tx.focus_when_shown(crate::settings::row_key("serving.enabled"), true);
                }
                self.advance_identity(action);
                return Vec::new();
            }
            RuntimeEvent::Wsl(answer) => {
                self.model.wsl_mut().take_answer(answer);
                self.sync_wsl_after_update(tx);
                return Vec::new();
            }
            // The shared Integrations state holds what a Forge answered; the
            // settings view draws it.
            RuntimeEvent::Forge(answer) => {
                self.take_forge_answer(answer, tx);
                return Vec::new();
            }
            // Why one came to nothing is the runtime's Log's: the image stands as a link.
            RuntimeEvent::ForgeMediaFetched { request, result } => {
                self.land_forge_media(request, result);
                return Vec::new();
            }
            RuntimeEvent::VisualStillFetched { request, result } => {
                self.land_visual_still(request, result);
                return Vec::new();
            }
            RuntimeEvent::VisualDocumentFetched { request, result } => {
                self.land_visual_document(request, result, tx);
                return Vec::new();
            }
            RuntimeEvent::VisualExportFetched { request, result } => {
                self.land_visual_export(request, result, tx);
                return Vec::new();
            }
            // The shared Issues state takes what its Servers answer; the
            // browser draws it.
            RuntimeEvent::Issues(answer) => {
                self.take_issues_answer(*answer, tx);
                return Vec::new();
            }
            RuntimeEvent::PullRequestStatuses(answer) => {
                self.model.pull_requests_mut().take_answer(*answer);
                return Vec::new();
            }
            // The shared model holds what the work on pull requests comes to; the band and its sheets draw it.
            RuntimeEvent::Work(answer) => {
                self.take_work(*answer, tx);
                return Vec::new();
            }
            RuntimeEvent::InsightsRead { request_id, result } => {
                self.take_insights_read(request_id, result.map(|r| *r));
                return Vec::new();
            }
            RuntimeEvent::AttachmentUploaded { paste, descriptor } => {
                self.receive_uploaded_attachment(paste, descriptor);
                return Vec::new();
            }
            RuntimeEvent::AttachmentUploadFailed { paste, reason } => {
                self.receive_upload_failed(paste, reason);
                return Vec::new();
            }
            RuntimeEvent::AttachmentsChecked { check, result } => {
                self.receive_attachments_checked(check, result);
                return Vec::new();
            }
            RuntimeEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                result,
            } => {
                let mut asks = self.take_preparation(attempt, prompt_id, *result);
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::CheckoutPreparationFailed {
                attempt,
                prompt_id,
                failure,
            } => {
                let mut asks = owed::owed(self.apply(ClientEvent::CheckoutPreparationFailed {
                    attempt,
                    prompt_id,
                    failure,
                }));
                asks.extend(self.listing_asks());
                return asks;
            }
            RuntimeEvent::Catalog { origin, event } => {
                if self.model.connection().is_unreachable(&origin) {
                    catalog_was_unreachable = Some(origin.clone());
                }
                if matches!(event, ManagedEvent::RemoteFailed { .. }) {
                    remote_failed_origin = Some(origin.clone());
                }
                self.take_sidebar_catalog_event(&origin, &event);
                RuntimeEvent::Catalog { origin, event }
            }
            RuntimeEvent::SessionStreamFailed { origin, event } => {
                if matches!(event, ManagedEvent::RemoteFailed { .. }) {
                    remote_failed_origin = Some(origin.clone());
                }
                RuntimeEvent::SessionStreamFailed { origin, event }
            }
            event => event,
        };
        // What no surface of the first window asks for, or is still the TUI's to take, the model does not take.
        // Streaming Agent Message updates arrive unprompted from the Server; ask Rune to animate the
        // commit so growth rows glide open under `FAST_FEATHER` without enabling `El::streaming`
        // (whose `stream_height_lag` clips and fades a short final line while the Message stays open).
        let streamed_for_open = match &event {
            RuntimeEvent::Session(SessionEvent::Updated(update))
                if self
                    .model
                    .open()
                    .reference()
                    .is_some_and(|open| open.session_id == update.session_id)
                    && update.changes.iter().any(|change| {
                        matches!(
                            change,
                            SessionChange::MessageContentAppended { .. }
                                | SessionChange::MessageAdded {
                                    message: Message {
                                        role: MessageRole::Agent,
                                        status: MessageStatus::Streaming,
                                        ..
                                    },
                                }
                        )
                    }) =>
            {
                Some(update.revision)
            }
            _ => None,
        };
        let reattached_snapshot_session = match &event {
            RuntimeEvent::Session(SessionEvent::Snapshot(snapshot)) => Some(snapshot.session.id),
            _ => None,
        };
        let before_origins = self.catalog_origins();
        let Ok(event) = taking::model_event(event, Instant::now()) else {
            return Vec::new();
        };
        let mut applied = self.apply_runtime_event(tx, event);
        if let Some(session_id) = reattached_snapshot_session
            && let Some(open) = self.model.open().reference().cloned()
            && open.session_id == session_id
        {
            self.visuals.clear_transient_failures_for(&open);
        }
        if let Some(revision) = streamed_for_open
            && self
                .model
                .open()
                .snapshot()
                .is_some_and(|snapshot| snapshot.revision == revision)
        {
            tx.animated();
        }
        let outlook_left_remote = applied.outlook_left_remote.take();
        let left_workspace = applied
            .taken
            .as_ref()
            .and_then(|taken| taken.left_workspace.clone());
        if applied.edited_prompt {
            self.hand_draft_over(crate::composer::Caret::End);
            if !self.overlay_open()
                && !self.model.has_open_intervention()
                && !self.model.subagent_picker().is_open()
                && !self.aside_focused
                && !self.sidebar.search.focused
                && !self.sidebar.choosing_scope
                && self.sidebar.menu.is_none()
                && self.sidebar.unreachable_menu.is_none()
            {
                self.queue.focused = false;
                self.composer.focused = true;
                tx.focus_when_shown("composer", false);
            }
        }
        let mut asks = owed::owed(applied);
        if let Some(left) = left_workspace {
            self.follow_open_session_move(&left, &mut asks);
        }
        if let Some(left_remote) = outlook_left_remote {
            self.finish_leaving_remote_to_local(tx, &left_remote, &mut asks);
        } else if let Some(origin) = remote_failed_origin {
            self.cleanup_desktop_remote_origin(&origin);
        }
        if let Some(origin) = catalog_was_unreachable
            && !self.model.connection().is_unreachable(&origin)
        {
            self.visuals.clear_transient_failures_for_origin(&origin);
            self.skill_catalog.clear_origin(&origin);
            self.carry_on_pickers_after_recovery(&origin, &mut asks);
            if *self.model.outlook() == origin
                && self.resolves_places_on(&origin)
                && self.resolution.take_deferred_remote_outlook(&origin)
            {
                asks.push(self.resolve_outlook_landing(origin));
            }
        }
        asks.extend(self.listing_asks());
        let after_origins = self.catalog_origins();
        if after_origins != before_origins
            && !asks.iter().any(|ask| {
                matches!(
                    ask,
                    Ask::Runtime(
                        RuntimeRequest::ReconcileCatalogOrigins { .. }
                            | RuntimeRequest::TurnOutlook { .. }
                    )
                )
            })
        {
            asks.push(Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins: after_origins,
                requests: Vec::new(),
            }));
        }
        asks
    }

    /// Updates the Sidebar's listing and reachability tracking for one Origin's catalog event.
    fn take_sidebar_catalog_event(&mut self, origin: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::SessionTitleChanged(changed) => {
                self.note_session_title_changed(
                    &SessionReference::new(origin.clone(), changed.session_id),
                    &changed.title,
                );
            }
            ManagedEvent::SessionDeleted(deleted) => {
                self.note_session_deleted_in_dialogs(&SessionReference::new(
                    origin.clone(),
                    deleted.session_id,
                ));
            }
            ManagedEvent::SkillCatalogUpdated(catalog) => {
                self.take_skill_catalog_updated(origin.clone(), catalog);
            }
            _ => {}
        }
        let sidebar = self.model.sidebar_mut();
        match event {
            ManagedEvent::Recovering(_) => sidebar.mark_origin_recovering(origin.clone()),
            ManagedEvent::RemoteRemoved | ManagedEvent::RemoteForbidden(_) => {
                sidebar.end_origin_recovery(origin);
            }
            ManagedEvent::RemoteRecovered => sidebar.mark_origin_answering(origin, true),
            ManagedEvent::SessionCatalogReconciled(_) => {
                sidebar.mark_origin_catalog_current(origin);
                sidebar.mark_origin_answering(origin, true);
                sidebar.take_catalog_event(origin, event, true);
            }
            ManagedEvent::RemoteFailed { .. } => sidebar.end_origin(origin),
            _ => {
                sidebar.take_catalog_event(origin, event, true);
            }
        }
    }

    fn apply_runtime_event(&mut self, tx: &mut Tx, event: ClientEvent) -> Applied {
        let refresh = self.composer_completion.completing_model() && event.changes_model_mentions();
        let applied = self.apply(event);
        if refresh {
            self.sync_composer_completion_only();
            crate::composer::completion::reveal_active(self, tx);
        }
        applied
    }

    /// Lands one event of the Server's lifecycle in the model, answering what it owes: the native frame forced into the
    /// form the Settings now pin, where that moved, the Session catalog it carries taken into the Sidebar's listing,
    /// and any change to paired Remotes carried across the Sidebar, Everywhere, and open Session.
    fn take_lifecycle(&mut self, tx: &mut Tx, event: ManagedEvent) -> Vec<Ask> {
        let was = self.pinned();
        let had_settings = self.model.settings_received();
        let before_origins = self.catalog_origins();
        let wsl_status_pushed = matches!(event, ManagedEvent::WslStatus(_));
        let identity_told = matches!(event, ManagedEvent::IdentityStanding(_));
        if let ManagedEvent::IdentityStanding(next) = &event
            && self.model.identity_changed(next)
        {
            self.settings.clear_identity_confirmations();
        }
        let offers_told = matches!(event, ManagedEvent::PairBack(_));
        let peers_told = matches!(event, ManagedEvent::Peers(_));
        let pairings_told = peers_told || matches!(event, ManagedEvent::Remotes(_));
        let machine = pairings_told.then(|| self.focused_machine(tx)).flatten();
        let map_evidence_changed = matches!(
            event,
            ManagedEvent::Remotes(_)
                | ManagedEvent::Peers(_)
                | ManagedEvent::OwnFingerprint(_)
                | ManagedEvent::SettingsSnapshot(_)
        );
        if matches!(
            event,
            ManagedEvent::Recovering(_) | ManagedEvent::ServerShutdown(_)
        ) {
            self.close_invite();
            self.settings.clear_transient();
            self.settings.serving.reset_passive_connectivity();
            self.reset_remote_topology_epoch();
        }
        if matches!(event, ManagedEvent::Connected(_)) {
            self.restart.clear_overlay();
            self.settings.clear_transient();
            self.settings.serving.reset_passive_connectivity();
            self.reset_remote_topology_epoch();
            self.reconcile_network_map();
            self.onboarding.reset_for_connection();
            if self.platform == crate::platform::Platform::Windows {
                self.model.wsl_mut().server_answered();
            }
        }
        // Another window, the TUI or the Server itself may have changed a Provider: read them again where shown.
        let providers_pushed = matches!(
            event,
            ManagedEvent::SettingsSnapshot(_) | ManagedEvent::ModelCatalog(_)
        );
        // So may it the GitHub hosts, which a Server answering afresh is asked for again too.
        let answered = matches!(event, ManagedEvent::Connected(_));
        let forge_was = self.model.settings().forge.clone();
        // The lifecycle stream is this machine's Server's, so the catalog it carries is its own.
        match &event {
            ManagedEvent::SessionTitleChanged(changed) => {
                self.note_session_title_changed(
                    &SessionReference::new(Outlook::Local, changed.session_id),
                    &changed.title,
                );
            }
            ManagedEvent::SessionDeleted(deleted) => {
                self.note_session_deleted_in_dialogs(&SessionReference::new(
                    Outlook::Local,
                    deleted.session_id,
                ));
            }
            ManagedEvent::SkillCatalogUpdated(catalog) => {
                self.take_skill_catalog_updated(Outlook::Local, catalog);
            }
            _ => {}
        }
        self.model
            .sidebar_mut()
            .take_catalog_event(&Outlook::Local, &event, true);
        let settings_landed = matches!(event, ManagedEvent::SettingsSnapshot(_));
        let mut applied = match taking::model_event(RuntimeEvent::Lifecycle(event), Instant::now())
        {
            Ok(event) => self.apply_runtime_event(tx, event),
            Err(_) => unreachable!("the model takes every lifecycle event"),
        };
        let remotes_changed = applied.remotes.take();
        let outlook_left_remote = applied.outlook_left_remote.take();
        // This machine's Server answered as the build an apply moved to: the window quits for it where the apply's
        // helper opens it again, and stays on the new build, reconnected, where it does not.
        if let Some(handoff) = applied.update_handoff.take() {
            self.follow_update(tx, handoff);
        }
        self.adopt_settings_effects(tx, had_settings, was, settings_landed);
        let mut asks = owed::owed(applied);
        if let Some(changed) = remotes_changed {
            self.finish_remotes_changed(
                tx,
                changed,
                outlook_left_remote,
                &before_origins,
                &mut asks,
            );
        }
        asks.extend(owed::after_lifecycle(&self.whereabouts()));
        asks.extend(self.listing_asks());
        asks.extend(self.sync_onboarding());
        if providers_pushed {
            asks.extend(self.providers_follow_push());
        }
        if answered || self.model.settings().forge != forge_was {
            self.reread_integrations();
        }
        if wsl_status_pushed {
            self.sync_wsl_after_update(tx);
        }
        if pairings_told {
            self.settings
                .peers
                .retain_paired(self.model.peers(), self.model.remotes().listed());
        }
        if identity_told && self.model.reviewed_identity().is_none() {
            self.settings.identity.invalidate_review();
        }
        if identity_told
            && self.model.identity_step.is_open()
            && let Some(notice) = self
                .model
                .identity_standing()
                .and_then(|s| s.record.as_ref())
                .and_then(shaman_client_model::identity_step::saved_notice)
        {
            let action = self.model.identity_step.ready(notice);
            self.advance_identity(action);
        }
        self.reconcile_removal(tx);
        if offers_told {
            self.follow_offer(tx);
        }
        if peers_told {
            self.peers_told(tx);
        }
        if let Some(machine) = machine {
            self.restore_machine(machine, tx);
        }
        if map_evidence_changed {
            self.reconcile_network_map();
        }
        asks
    }

    /// Reconciles desktop-side presentation effects after any Settings snapshot lands: first-arrival pane layout,
    /// pending settings-view edits, and forcing the native frame appearance.
    fn adopt_settings_effects(
        &mut self,
        tx: &mut Tx,
        had_settings: bool,
        was_pinned: Option<Form>,
        settings_landed: bool,
    ) {
        // The window opens under its Server's Settings as they first arrive.
        if !had_settings && self.model.settings_received() {
            self.take_opening();
        }
        if self.model.settings_received() {
            self.settings
                .reconcile_settings(self.model.settings(), |key| self.model.is_pinned(key));
            if settings_landed {
                self.sync_live_file_errors(tx);
            }
        }
        let pinned = self.pinned();
        if pinned != was_pinned {
            self.services.appearance.force(tx, pinned);
        }
        let display_mode = self.visual_display_mode();
        self.visuals.apply_display_mode(display_mode);
    }

    /// Clears desktop-only UI state referencing `origin` once that Remote has
    /// been removed, revoked, or marked incompatible.
    fn cleanup_desktop_remote_origin(&mut self, origin: &Outlook) {
        if self
            .sidebar
            .resting_on
            .as_ref()
            .is_some_and(|reference| reference.origin == *origin)
        {
            self.sidebar.resting_on = None;
        }
        if let Some(crate::sessions::SidebarItem::Session(reference)) = &self.sidebar.highlighted
            && reference.origin == *origin
        {
            self.sidebar.highlighted = None;
        }
        if self
            .sidebar
            .menu
            .as_ref()
            .is_some_and(|menu| menu.session.origin == *origin)
        {
            self.sidebar.menu = None;
        }
        if self
            .sidebar
            .unreachable_menu
            .as_ref()
            .is_some_and(|menu| menu.origin == *origin)
        {
            self.sidebar.unreachable_menu = None;
        }
        if let Some(ask) = self.dialogs.cleanup_origin(origin) {
            self.reply(vec![ask]);
        }
        self.resolution.remove_deferred_remote(origin);
        self.skill_catalog.clear_origin(origin);
        self.abandon_uploads_for_origin(origin);
        if self
            .composing
            .as_ref()
            .is_some_and(|key| matches!(key, DraftKey::Session(r) if r.origin == *origin))
        {
            self.composing = None;
        }
    }

    /// Completes leaving a Remote for this machine's Landing after the model
    /// closed any open Session, moved its draft to the Landing, turned the
    /// Outlook to `Outlook::Local`, and raised the Notice for the strip: shuts
    /// any standing overlays, pickers, menus, and palette, clears the composer
    /// line so the Notice stands in the strip alone, reconciles Sidebar and
    /// Landing surfaces, and returns focus to the Landing's composer.
    fn finish_leaving_remote_to_local(
        &mut self,
        tx: &mut Tx,
        left: &OutlookLeftRemote,
        asks: &mut Vec<Ask>,
    ) {
        self.cleanup_desktop_remote_origin(&left.origin);
        self.withdrawn_on_focus = None;
        self.leave_aside();
        self.intervention_focused = None;
        self.intervention_arming = None;
        self.sync_questionnaire_input();
        self.armed = None;
        self.queue.focused = false;
        self.subagent_focus = crate::subagent::SubagentFocus::default();
        self.close_palette_quietly();
        if let Some(ask) = self.dialogs.close_all() {
            asks.push(ask);
        }
        self.leave_look_into();
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.resting_on = None;
        self.sidebar.search.focused = false;
        // The desktop app states the cause in the notice strip, not duplicated
        // on the composer line.
        self.model.clear_composer_line();
        self.finish_turning_outlook_surfaces(
            Outlook::Local,
            (
                Workspace::directory(PathBuf::from(".")),
                Some(PathBuf::from(".")),
            ),
            None,
            OutlookScopeUpdate::RemovedRemoteToLocal,
        );
        self.composing = None;
        self.hand_draft_over(crate::composer::Caret::End);
        asks.push(owed::turning(self.catalog_origins()));
        asks.push(self.resolve_outlook_landing(Outlook::Local));
        if self.metrics.is_open() {
            asks.extend(self.ask_metrics_reads(true));
        }
        self.set_model_focus(shaman_client_model::keys::FocusedSurface::Main);
        self.synced_surface = None;
        if !self.reconnect_overlay_open()
            && !self.restart_dialog_open()
            && !self.settings.is_open()
            && !self.metrics.is_open()
            && !self.issues_open()
            && !self.model.wsl().is_open()
        {
            self.composer.focused = true;
            tx.focus_when_shown("composer", false);
        }
    }

    /// Carries a pushed `ManagedEvent::Remotes` update across desktop-only state and queues the catalog and listing
    /// reconciliation it owes: purges removed Remotes first, finishes returning to this machine's Landing if the
    /// current Outlook was removed, re-keys renamed Remotes atomically, re-subscribes an open Session on a renamed
    /// Remote, and joins newly gained Remotes into Everywhere.
    fn finish_remotes_changed(
        &mut self,
        tx: &mut Tx,
        changed: RemotesChanged,
        outlook_left_remote: Option<OutlookLeftRemote>,
        before_origins: &HashSet<Outlook>,
        asks: &mut Vec<Ask>,
    ) {
        for name in &changed.removed {
            self.cleanup_desktop_remote_origin(&Outlook::Remote(name.clone()));
        }
        for (name, _) in &changed.status_failed {
            self.cleanup_desktop_remote_origin(&Outlook::Remote(name.clone()));
        }
        if let Some(left_remote) = outlook_left_remote {
            self.finish_leaving_remote_to_local(tx, &left_remote, asks);
        }
        let renames = RemoteRenames::from_renamed(&changed.renamed);
        if !renames.is_empty() {
            if let Some(resting) = &mut self.sidebar.resting_on {
                renames.apply_reference(resting);
            }
            if let Some(crate::sessions::SidebarItem::Session(highlighted)) =
                &mut self.sidebar.highlighted
            {
                renames.apply_reference(highlighted);
            }
            if let Some(menu) = &mut self.sidebar.menu {
                renames.apply_reference(&mut menu.session);
            }
            if let Some(menu) = &mut self.sidebar.unreachable_menu {
                renames.apply_origin(&mut menu.origin);
            }
            self.resolution.rename_origins(&renames);
            if let Some(composing) = &mut self.composing {
                renames.apply_draft_key(composing);
            }
            self.diffs.rename_origins(&renames);
            self.dialogs.rename_origins(&renames);
            self.aside_state.rename_origins(&renames);
            self.band_state.rename_origins(&renames);
            self.subagent_focus.rename_origins(&renames);
            self.skill_catalog.rename_origins(&renames);
            self.composer_attachments.rename_origins(&renames);
            self.pictures.rename_origins(&renames);
            self.visuals.rename_origins(&renames);
            self.notices.rename_origins(&renames);
            self.mermaid.rename_origins(&renames);
            self.metrics.rename_origins(&renames);
        }
        if let Some(outlook_renamed) = &changed.outlook_renamed
            && let Some(session) = &outlook_renamed.open_session
        {
            if outlook_renamed.hydrated {
                asks.push(Ask::Runtime(RuntimeRequest::LeaveSession));
                asks.push(Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                    catalog_origins: self.catalog_origins(),
                    requests: Vec::new(),
                }));
                asks.push(Ask::Runtime(RuntimeRequest::Subscribe(session.clone())));
            } else {
                asks.push(owed::turning(self.catalog_origins()));
                if self.model.is_subagent_session() || self.model.is_subagent_in_tree(session) {
                    asks.push(owed::opening_subagent(session.clone()));
                } else {
                    asks.push(owed::opening(session.clone()));
                }
            }
        }
        self.access_told(asks);
        self.reconcile_remote_checks();
        let listed = self.model.remotes().listed().to_vec();
        let requests = self.model.sidebar_mut().take_remotes(&listed);
        let catalog_origins = self.catalog_origins();
        if !requests.is_empty() || !changed.is_empty() || catalog_origins != *before_origins {
            asks.push(Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins,
                requests,
            }));
        }
    }

    /// Closes the pickers that choose what a Session on the Landing begins with, as its Server comes to let this side
    /// begin none; the Workspace Picker still lists what may be read.
    pub(crate) fn let_go_of_landing_pickers(&mut self) {
        let setting = self.model.model_picker().purpose()
            == shaman_client_model::model_picker::ModelPickerPurpose::Setting;
        if (self.model.model_picker().is_open() && !setting) || self.model.worktree_picker().open {
            self.close_pickers_and_focus_composer();
        }
    }

    /// Closes open pickers as the Outlook turns to another Server whose Workspaces and Worktrees differ.
    fn close_pickers_for_outlook_turn(&mut self) {
        self.model.model_picker_mut().close();
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        self.pickers.model_search.focused = false;
        self.pickers.workspace_menu = None;
    }

    /// Completes turning desktop surfaces (Landing, pickers, Sidebar, pending resolutions) toward `outlook` after
    /// the model's Outlook has moved there.
    fn finish_turning_outlook_surfaces(
        &mut self,
        outlook: Outlook,
        fallback: (Workspace, Option<PathBuf>),
        remember_checkout: Option<ResolvedCheckout>,
        scope_update: OutlookScopeUpdate,
    ) {
        self.model.landing_mut().take_new_worktree();
        self.close_pickers_for_outlook_turn();
        self.resolution.reset_for_outlook_turn();
        self.metrics.turn_toward(&outlook);
        self.skill_catalog.clear();
        self.composer_completion.reset();
        self.model.landing_mut().turn_to(&outlook, fallback);
        if let Some(checkout) = remember_checkout {
            self.model.landing_mut().remember_as(&outlook, checkout);
        }
        let workspace = self.model.landing().workspace().clone();
        self.model
            .workspace_picker_mut()
            .adopt_workspace(workspace.clone());
        self.model.sidebar_mut().adopt_workspace(workspace);
        match scope_update {
            OutlookScopeUpdate::ResetToAllWorkspaces => {
                self.model
                    .sidebar_mut()
                    .choose_scope(SidebarListingScope::AllWorkspaces);
                self.sidebar.shelf.reset_depth();
                self.model.sidebar_mut().adopt_outlook(outlook, true);
            }
            OutlookScopeUpdate::PreserveEverywhereFromRow => {
                if *self.model.sidebar().scope() == SidebarListingScope::Everywhere {
                    self.model.sidebar_mut().turn_listing(outlook);
                } else {
                    self.model
                        .sidebar_mut()
                        .choose_scope(SidebarListingScope::AllWorkspaces);
                    self.sidebar.shelf.reset_depth();
                    self.model.sidebar_mut().adopt_outlook(outlook, true);
                }
            }
            OutlookScopeUpdate::RemovedRemoteToLocal => {
                if matches!(
                    self.model.sidebar().scope(),
                    SidebarListingScope::Workspace(_)
                ) {
                    self.model
                        .sidebar_mut()
                        .choose_scope(SidebarListingScope::AllWorkspaces);
                }
                self.sidebar.shelf.reset_depth();
                self.model.sidebar_mut().adopt_outlook(outlook, true);
            }
        }
    }

    /// The listings the Sidebar's listing waits on, handed over once. Under Everywhere, feeds the paired Remotes this
    /// machine's Server has pushed so every participating Origin is listed and its catalog stream reconciled.
    pub(crate) fn listing_asks(&mut self) -> Vec<Ask> {
        let known = self.model.remotes().listed().to_vec();
        let sidebar = self.model.sidebar_mut();
        let mut loaded_everywhere = false;
        let mut requests = sidebar
            .take_everywhere_remote_request()
            .and_then(|request| {
                loaded_everywhere = true;
                sidebar.load_everywhere_remotes(request, known)
            })
            .unwrap_or_default();
        requests.extend(sidebar.take_listing_requests());
        requests.extend(self.model.take_notification_listing_requests());
        let catalog_origins = self.catalog_origins();
        if loaded_everywhere && !catalog_origins.is_empty() {
            vec![Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins,
                requests,
            })]
        } else {
            requests
                .into_iter()
                .map(|request| Ask::Runtime(RuntimeRequest::ListSessions(request)))
                .collect()
        }
    }

    /// Applies `event` to the model. What it cannot take, a stream's change landing on a Session it no longer holds
    /// as one that runs on past a Session left may send, it passes over, asking nothing. A claim it lets go of, however
    /// it ended, sends the Landing back where it stood before the claim moved it, as `worktree.afterCreation` says.
    pub(crate) fn apply(&mut self, event: ClientEvent) -> Applied {
        let applied = self.model.apply(event).unwrap_or_default();
        if applied.released.is_some() {
            self.model.return_landing();
        }
        self.deliver_notifications(&applied.notifications);
        self.pending_announcements
            .extend(applied.announcements.iter().copied());
        self.sync_notices();
        applied
    }

    /// Speaks any queued open-Session Announcements decided by the model through Rune's announcer (spec E16).
    pub(crate) fn speak_announcements(&mut self, tx: &mut Tx) {
        for announcement in self.pending_announcements.drain(..) {
            let live = match announcement.priority() {
                AnnouncementPriority::Polite => LiveRegion::Polite,
                AnnouncementPriority::Assertive => LiveRegion::Assertive,
            };
            tx.announce(announcement.words(), live);
        }
    }

    /// Hands every Notification raise, replacement, or withdrawal decided by the model to the process's one poster,
    /// clearing any focus-withdrawal cache entry superseded by an external change.
    pub(crate) fn deliver_notifications(&mut self, changes: &[NotificationChange]) {
        if changes.is_empty() {
            return;
        }
        if let Some((_, saved)) = &self.withdrawn_on_focus {
            let superseded = changes.iter().any(|change| match change {
                NotificationChange::Raise(call) => call.session == saved.session,
                NotificationChange::Withdraw(session) => *session == saved.session,
            });
            if superseded {
                self.withdrawn_on_focus = None;
            }
        }
        self.post_notification_changes(changes);
    }

    fn post_notification_changes(&self, changes: &[NotificationChange]) {
        if changes.is_empty() {
            return;
        }
        self.services.notifications.apply_changes(changes, |call| {
            crate::notifications::format_place(self.model.checkouts_and_paths(), call)
        });
    }

    /// Native window focus transition (`App::on_focus`): tells the model whether the window holds the reader's
    /// attention, withdrawing any standing Notification for the open Session when focus returns.
    pub(crate) fn focus_changed(&mut self, focused: bool, _tx: &mut Tx) {
        if focused && !self.model.notifications().has_attention() {
            self.settings.notification_permission.refresh();
        }
        if !focused {
            self.hide_in_place_network_map_revealed_details();
        }
        self.pr.inactive = !focused;
        self.withdrawn_on_focus = None;
        let applied = self
            .model
            .apply(ClientEvent::AttentionChanged(focused))
            .unwrap_or_default();
        if focused {
            for change in &applied.notifications {
                if let NotificationChange::Withdraw(session) = change
                    && let Some(call) = self.services.notifications.standing_by_session(session)
                {
                    let id = crate::notifications::notification_id(&call.session);
                    self.withdrawn_on_focus = Some((id, call));
                    break;
                }
            }
        }
        self.post_notification_changes(&applied.notifications);
        self.sync_notices();
        self.sync_diffs();
        self.reply(owed::owed(applied));
    }

    /// Turns the Outlook deliberately toward `outlook`, as the Sidebar's "Look into" menu asks: leaves the open
    /// Session, stands the Landing where it last stood on `outlook` (or resolves `outlook`'s working directory),
    /// shows `outlook`'s listing under "All workspaces", reconciles Remote catalog streams, and lists its Sessions.
    pub(crate) fn turn_outlook(&mut self, outlook: Outlook) {
        self.leave_look_into();
        if *self.model.outlook() == outlook {
            return;
        }
        self.withdrawn_on_focus = None;
        self.leave_aside();
        self.model.close_subagent_picker();
        if let Some(ask) = self.dialogs.close_all() {
            self.reply(vec![ask]);
        }
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.resting_on = None;
        self.abandon_uploads_for_draft(&DraftKey::Landing);
        let turned = self.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(outlook.clone())));
        let directory = self
            .model
            .why_browsing_not_allowed(&outlook)
            .is_none()
            .then(|| PathBuf::from("."));
        self.finish_turning_outlook_surfaces(
            outlook.clone(),
            // Its Server says where this is, or, not letting this side ask, nowhere.
            (Workspace::directory(PathBuf::from(".")), directory),
            None,
            OutlookScopeUpdate::ResetToAllWorkspaces,
        );
        let mut asks = vec![owed::turning(self.catalog_origins())];
        asks.extend(owed::owed(turned));
        asks.extend(self.listing_asks());
        if self.resolves_places_on(&outlook) {
            asks.push(self.resolve_outlook_landing(outlook));
        } else {
            self.resolution.defer_remote_outlook(outlook);
        }
        if self.metrics.is_open() {
            asks.extend(self.ask_metrics_reads(true));
        }
        self.sync_diffs();
        self.reply(asks);
        self.hand_draft_over(crate::composer::Caret::End);
        self.show_draft();
    }

    /// Opens `session`, as the reader choosing its row does: the main view is carried into it at once, and its attach
    /// asked for. Where `session` lives on another Server than the current Outlook (such as opening a Remote's Session
    /// from an Everywhere listing), the Outlook turns toward its Origin first, remembering its Workspace or adopting
    /// the opened Session's own while keeping Everywhere chosen.
    pub(crate) fn open_session(&mut self, session: SessionReference) {
        self.open_session_inner(OpenedFrom::Listing(session));
    }

    /// Opens `session` from the Subagents Section, Subagent Picker, band trail,
    /// or a Transcript Subagent row: a Session of the tree the reader is in, on
    /// whichever Server it lives. The Outlook stays on the tree's heading
    /// Origin, so the Sidebar stays put and New Session keeps its target.
    /// Subagent Sessions attach without being reported Viewed
    /// (`owed::opening_subagent`); top-level Sessions attach as themselves
    /// (`owed::opening`).
    pub(crate) fn open_tree_entry(&mut self, session: SessionReference) {
        self.open_session_inner(OpenedFrom::Tree(session));
    }

    /// Carries the main view into the Session `opened` opens, attaching it as a Subagent's where it is one, and turning
    /// the Outlook first toward the Server of the Session `opened` looks from, where the Outlook faces another.
    fn open_session_inner(&mut self, opened: OpenedFrom) {
        let session = opened.session().clone();
        let as_subagent = match &opened {
            OpenedFrom::Listing(_) => false,
            OpenedFrom::Tree(session) => self.model.is_subagent_in_tree(session),
            OpenedFrom::Notification(call) => call.is_subagent(),
        };
        self.withdrawn_on_focus = None;
        self.close_metrics_quietly();
        self.close_issues_quietly();
        self.leave_aside();
        self.model.close_subagent_picker();
        if self.model.open().settled_route() == Some(&session) {
            return;
        }
        self.dialogs.context.close();
        let mut asks = self.close_move_pickers();
        if let Some((listed, workspace)) = opened.looks_from()
            && listed.origin != *self.model.outlook()
        {
            let origin = listed.origin.clone();
            let context = self
                .model
                .sidebar()
                .listed_session(listed)
                .and_then(|listed| listed.readable())
                .or_else(|| self.model.notifications().listing().readable(listed))
                .map(listed_context);
            let remembers = self.model.landing().remembers(&origin);
            let (fallback, remember_checkout) = if let Some(context) = context {
                let checkout = (!remembers).then(|| ResolvedCheckout::of(&context));
                (
                    (
                        context.workspace,
                        context.execution_directory.map(|directory| directory.path),
                    ),
                    checkout,
                )
            } else if let Some(workspace) = workspace {
                let path = workspace.path.clone();
                ((workspace.clone(), Some(path)), None)
            } else {
                (
                    (
                        Workspace::directory(PathBuf::from(".")),
                        Some(PathBuf::from(".")),
                    ),
                    None,
                )
            };
            self.abandon_uploads_for_draft(&DraftKey::Landing);
            let turned = self.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(origin.clone())));
            self.finish_turning_outlook_surfaces(
                origin,
                fallback,
                remember_checkout,
                OutlookScopeUpdate::PreserveEverywhereFromRow,
            );
            asks.push(owed::turning(self.catalog_origins()));
            asks.extend(owed::owed(turned));
        } else {
            asks.extend(self.cancel_route_resolutions());
        }
        asks.extend(owed::owed(
            self.apply(ClientEvent::Reader(opened.act(Instant::now()))),
        ));
        if self.model.open().waiting_for_remote().is_none() {
            if as_subagent {
                asks.push(owed::opening_subagent(session));
            } else {
                asks.push(owed::opening(session));
            }
        }
        asks.extend(self.listing_asks());
        self.sync_diffs();
        self.reply(asks);
        self.show_draft();
    }

    /// Returns from an open Subagent's Session to the Session that spawned it,
    /// answering whether a Subagent's Session was open.
    pub(crate) fn leave_subagent(&mut self) -> bool {
        let Some(parent) = self.model.open_subagent_parent() else {
            return false;
        };
        self.open_tree_entry(parent);
        true
    }

    /// Stops one working Subagent (or working Sidekick-tracked Session) at
    /// once, without asking first; the Server cascades the stop to any
    /// Subagents it spawned.
    pub(crate) fn stop_subagent(&mut self, session: SessionReference) {
        self.apply_and_reply(ClientEvent::Reader(ReaderAct::StopSubagent(session)));
    }

    /// Leaves the Session the main view has open for the Landing, as the reader beginning anew does, the new-Session
    /// affordance among them; with no run, the next run begins with nothing open.
    pub(crate) fn leave_session(&mut self) {
        self.withdrawn_on_focus = None;
        self.close_metrics_quietly();
        self.close_issues_quietly();
        self.leave_aside();
        self.model.close_subagent_picker();
        self.dialogs.context.close();
        let mut asks = self.close_move_pickers();
        asks.extend(self.cancel_route_resolutions());
        self.abandon_uploads_for_session_new();
        asks.extend(owed::owed(self.apply(ClientEvent::Reader(
            ReaderAct::Command(SemanticSessionCommand::on_view(
                SemanticCommandId::SessionNew,
            )),
        ))));
        self.reply(asks);
        self.show_draft();
    }

    /// Hands the model the composer's text as the reader has just edited it, as the draft of the Session in view: as
    /// the span the edit changed, the text the two hold alike before and after it standing, so that what the draft
    /// binds outside the edit (a picture's label, a paste) stands too, as the model's own edits keep it, and
    /// reconciling any inline Skill Invocation, Attachment, and Collapsed Paste pills carried by Rune's editor
    /// (including after Undo).
    pub(crate) fn composed(&mut self) {
        self.leave_aside();
        self.reconcile_attachment_pills_after_edit();
        let was_skill_completion = self.composer_completion.is_skill_completion();
        let key = self.model.draft_in_view();
        let pill_invocations: Vec<_> = self
            .composer
            .pills()
            .filter_map(|(span, id)| self.composer_pills.skill_invocation_at(id, span))
            .collect();
        let active_skill_spans: Vec<_> = pill_invocations
            .iter()
            .map(|invocation| invocation.span.range())
            .collect();
        let pill_references: Vec<_> = self
            .composer
            .pills()
            .filter_map(|(span, id)| {
                Some(shaman_protocol::ReferenceBinding {
                    target: self.composer_pills.reference(id)?.clone(),
                    span: span.into(),
                })
            })
            .collect();
        let pill_attachments: Vec<_> = self
            .composer
            .pills()
            .filter_map(|(span, id)| {
                let attachment = self.composer_pills.attachment(id)?;
                match &attachment.state {
                    crate::composer::completion::AttachmentPillState::Uploaded {
                        attachment_id,
                    } => Some((span, attachment_id.clone(), attachment.label.clone())),
                    crate::composer::completion::AttachmentPillState::Uploading { .. }
                    | crate::composer::completion::AttachmentPillState::Failed => None,
                }
            })
            .collect();
        let pill_pastes: Vec<_> = self
            .composer
            .pills()
            .filter_map(|(span, id)| {
                let paste = self.composer_pills.paste(id)?;
                Some((span, paste.clone()))
            })
            .collect();
        let draft = self.model.drafts_mut().draft_mut(key.clone());
        let (changed, written) = edited(draft.text(), &self.composer.text);
        draft.replace(changed, written);
        draft.retain_explicit_skills(|span| active_skill_spans.contains(span));
        for invocation in &pill_invocations {
            draft.bind_skill_invocation(invocation);
        }
        draft.retain_references(|span| pill_references.iter().any(|r| r.span.range() == *span));
        for reference in &pill_references {
            draft.bind_reference(reference);
        }
        draft.retain_attachments(|span, bound| {
            pill_attachments.iter().any(|(s, id, label)| {
                s == span && id == bound.attachment_id() && label == bound.label()
            })
        });
        for (span, attachment_id, label) in pill_attachments {
            draft.bind_attachment(span, attachment_id, label);
        }
        draft.retain_pastes(|span| pill_pastes.iter().any(|(s, _)| s == span));
        for (span, paste) in pill_pastes {
            draft.bind_paste_in(span, paste.label, paste.text, paste.scope);
        }
        crate::composer::completion::sync_model_marks(&mut self.composer, draft);
        self.composing = Some(key);
        self.reconcile_uploading_pills();
        self.sync_composer_skills_and_completion();
        self.request_completions(was_skill_completion);
    }

    /// Shows the draft of the Session in view in the composer, where the Session in view is another than the one it
    /// shows or the model has changed that draft since the reader last edited it. The keys stay where they were, and
    /// where the Session in view is another, the view under the field replaced, they are put in the composer again.
    pub(crate) fn show_draft(&mut self) {
        let key = self.model.draft_in_view();
        let replaced = self.composing.as_ref() != Some(&key);
        if replaced || self.model.drafts().text(&key) != self.composer.text {
            self.hand_draft_over(crate::composer::Caret::End);
            if !self.overlay_open()
                && !self.model.has_open_intervention()
                && !self.model.is_subagent_session()
                && !self.model.subagent_picker().is_open()
                && !self.aside_focused
            {
                self.composer.focused |= replaced;
            }
        }
    }

    /// Applies `event`, one of the reader's acts, to the model and replies with what it owes, at once, as any act is
    /// replied to.
    pub(crate) fn apply_and_reply(&mut self, event: ClientEvent) {
        let applied = self.apply(event);
        self.sync_diffs();
        let mut asks = owed::owed(applied);
        self.collect_visible_picture_asks(&mut asks);
        self.collect_visible_visual_asks(&mut asks);
        self.reply(asks);
    }

    /// Executes a known Slash Command (`command`) with optional trailing text (`text_arg`) as typed in the composer
    /// or chosen from completion: answers TUI-only commands on the composer line keeping the draft, refuses commands
    /// blocked by an unreachable Remote or by `command_availability` with that sentence on the composer line, and
    /// clears the draft when the command carries out.
    pub(crate) fn execute_slash_command(
        &mut self,
        command: SemanticCommandId,
        text_arg: Option<String>,
        tx: &mut Tx,
    ) {
        let key = self.model.draft_in_view();
        if let Some(tui_message) = tui_command_unavailable_message(command) {
            self.model.say(tui_message);
            return;
        }
        // `/models`, `/options` and `/posture` all open the one Model Picker on desktop.
        let target = match command {
            SemanticCommandId::ModelOptions | SemanticCommandId::ApprovalPostureOpen => {
                SemanticCommandId::ModelList
            }
            other => other,
        };
        // Check unreachable Remote before availability so a command submitted inside the 1-second grace ends
        // grace and reveals the standing unreachable line immediately.
        if self.refuse_command_if_unreachable(target) {
            self.show_draft();
            return;
        }
        let ctx = self.availability_context();
        if let CommandAvailability::Unavailable(reason) =
            self.model.command_availability(target, &ctx)
        {
            self.model.say(reason);
            return;
        }
        if target == SemanticCommandId::ModelList
            && self.model.open().route().is_none()
            && self.model.provisional().is_some()
        {
            self.model
                .say("Wait for the session to open before choosing a model".to_owned());
            return;
        }
        let ran = match target {
            SemanticCommandId::SessionCompact => {
                let context = CommandContext {
                    in_sidekick_workspace: ctx.in_sidekick_workspace,
                };
                self.apply_and_reply(ClientEvent::Reader(ReaderAct::Command(
                    SemanticSessionCommand {
                        id: SemanticCommandId::SessionCompact,
                        subject: text_arg.map_or(CommandSubject::View, CommandSubject::Text),
                        context,
                    },
                )));
                true
            }
            SemanticCommandId::SessionRename => self.open_rename_dialog_for_open_session(text_arg),
            SemanticCommandId::SessionMove => self.invoke_session_move(text_arg),
            SemanticCommandId::Watch => self.watch_from_command(text_arg.as_deref()),
            SemanticCommandId::PullRequestCheckout => {
                self.open_pull_request_checkout(text_arg);
                true
            }
            SemanticCommandId::VisualSaveHtml => self.invoke_visual_save_html_slash(text_arg, tx),
            _ => self.run_command(target, tx),
        };
        if ran {
            self.model.drafts_mut().draft_mut(key.clone()).clear();
            if self.model.draft_in_view() == key {
                self.hand_draft_over(crate::composer::Caret::End);
            }
        }
    }

    /// Sends the draft in view as a Prompt, or executes a Slash Command (such as `/models`, `/options`, `/posture`,
    /// `/compact`, or a TUI-only command answered on the composer line), as Return or Alt+Return asks.
    pub(crate) fn submit_tx(&mut self, delivery: PromptDelivery, tx: &mut Tx) {
        if self.model.intercept_invite(self.model.draft_in_view()) {
            self.present_invite();
            return;
        }
        let key = self.model.draft_in_view();
        let written = self.model.drafts().text(&key).to_owned();
        let platform = crate::chords::chord_platform(self.platform);
        if let Some(command) = slash_command_invocation_on(&written, platform) {
            let text_arg = slash_text_invocation_on(&written, platform).and_then(|(_, text)| text);
            self.composer_completion.dismiss_active();
            self.execute_slash_command(command, text_arg, tx);
            // Never fall through to `self.submit(delivery)` for a matched known slash command: a known slash command
            // that cannot run (refused, TUI-only, or without a desktop action) must never be sent on as a literal user
            // Prompt.
            return;
        }
        if let Some(name) = unknown_slash_command_on(&written, platform) {
            self.composer_completion.dismiss_active();
            self.model.say(format!("Unknown command /{name}"));
            return;
        }
        self.submit(delivery);
    }

    /// Sends the draft in view as a Prompt, as Return or Alt+Return asks: to the Session in view, delivered as
    /// `delivery`, or from the Landing, as the first Prompt of a Session begun where the Landing stands, which shows at
    /// once as the Provisional Session. The model takes the draft as it sends it, emptying the composer with it; a
    /// draft it refuses stays, and the composer line says why. A refused Provisional Session is asked for again, with
    /// the same Prompt where nothing is typed.
    pub(crate) fn submit(&mut self, delivery: PromptDelivery) {
        if self.block_submit_if_uploading() {
            return;
        }
        let draft = self
            .model
            .drafts()
            .text(&self.model.draft_in_view())
            .to_owned();
        if self
            .model
            .refuse_slash_if_unreachable(&draft, shaman_protocol::ClientKind::Desktop)
            .is_some()
        {
            self.show_draft();
            return;
        }
        self.sync_composer_skills_and_completion();
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Submit {
            delivery,
            landing: self.model.landing_place(self.landing_wait()),
        }));
        let submitted = applied.submitted;
        let mut asks = owed::owed(applied);
        if let Some(shaman_client_model::entrance::SubmissionOutcome::SkillRefused { asks_again }) =
            submitted
        {
            self.composer_completion.dismiss_active();
            if asks_again && let Some(request) = self.carried_skills_retry_request() {
                asks.push(self.refresh_skills_ask(request));
            }
        }
        self.reply(asks);
        self.show_draft();
    }

    /// Closes every sheet, picker, modal, and popover standing over the window as Esc would close it, and reconciles
    /// keyboard focus with the main view's foot surface.
    pub(crate) fn close_sheets_and_pickers(&mut self) {
        self.cancel_restart_dialog();
        if let Some(ask) = self.dialogs.close_all() {
            self.reply(vec![ask]);
        }
        self.close_work_quietly();
        self.dismiss_settings();
        self.onboarding.close();
        self.close_wsl_quietly();
        self.close_palette_quietly();
        if self.model.diff_sheet().is_some() {
            self.close_diff_sheet();
        }
        if self.pictures.viewer.take().is_some() {
            self.pictures.viewer_zoom.reset();
        }
        self.forge_media.close_lightbox_quietly();
        self.visuals.close_viewer_quietly();
        self.mermaid.close_viewer_quietly();
        if self.has_picker_open() {
            self.close_pickers_and_focus_composer();
        }
        if self.model.subagent_picker().is_open() {
            self.close_subagent_picker();
        }
        self.leave_look_into();
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.resting_on = None;
        self.sidebar.search.focused = false;
        self.leave_aside();
        self.set_model_focus(shaman_client_model::keys::FocusedSurface::Main);
        self.synced_surface = None;
    }

    /// Handles a press on a standing OS Notification (E15).
    ///
    /// A press that races an external withdrawal (no longer standing in the process poster) opens nothing. When a
    /// press on macOS triggers `App::on_focus(true)` ahead of the click callback for the already-open Session, the
    /// focus-withdrawal cache still allows the press to close any standing sheet or picker. Otherwise brings the
    /// window forward, restores it if minimised, and when attached without the reconnect overlay or a busy restart
    /// dialog standing, closes any sheet or picker as Esc would and opens the Session that owes the reader: a
    /// Subagent's own Session for its Intervention, inside the top-level Session's tree wherever the Subagent lives,
    /// and the top-level Session otherwise. The Outlook turns toward the top-level Session's Origin where it faces
    /// another, never toward a remote Subagent's.
    pub(crate) fn notification_pressed(&mut self, press: NotificationPress) {
        let call = if let Some(call) = self.services.notifications.standing_by_id(&press.id) {
            self.withdrawn_on_focus = None;
            call
        } else if self.withdrawn_on_focus.as_ref().is_some_and(|(id, call)| {
            id == &press.id && self.model.open().route() == Some(call.target())
        }) {
            self.withdrawn_on_focus
                .take()
                .expect("checked Some above")
                .1
        } else {
            return;
        };
        self.open_from_notification(
            OpenedFrom::Notification(Box::new(call)),
            press.activation_token.as_deref(),
        );
    }

    /// Handles a direct notification click in tests that exercise the reconnect/whole-window guard without raising
    /// through the poster first.
    #[cfg(test)]
    pub(crate) fn notification_clicked(&mut self, session: SessionReference) {
        self.open_from_notification(OpenedFrom::Listing(session), None);
    }

    fn open_from_notification(&mut self, opened: OpenedFrom, activation_token: Option<&str>) {
        self.services.window.bring_forward(activation_token);
        if !matches!(self.server, crate::whole_window::ServerStanding::Attached)
            || self.reconnect_overlay_open()
            || self
                .restart
                .dialog
                .as_ref()
                .is_some_and(|dialog| dialog.busy)
        {
            return;
        }
        self.close_sheets_and_pickers();
        self.open_session_inner(opened);
    }
}

/// Where the reader opened a Session from, which says what opening it asks of the model and whether the Outlook
/// turns.
enum OpenedFrom {
    /// A listing's row, or any way to a Session as itself: the Outlook turns toward its Server.
    Listing(SessionReference),
    /// An entry of the tree the reader is in, on whichever Server it lives: the Outlook stays on the tree's heading
    /// Origin.
    Tree(SessionReference),
    /// A Notification, which opens what it targets inside the tree of the top-level Session it speaks for: the
    /// Outlook turns toward that Session's Server, never a remote Subagent's.
    Notification(Box<NotificationCall>),
}

impl OpenedFrom {
    /// The Session the main view is carried into.
    fn session(&self) -> &SessionReference {
        match self {
            Self::Listing(session) | Self::Tree(session) => session,
            Self::Notification(call) => call.target(),
        }
    }

    /// The Session whose Server the Outlook looks from, where opening may turn it, with the Workspace the Landing
    /// stands in there where no listing names one.
    fn looks_from(&self) -> Option<(&SessionReference, Option<&Workspace>)> {
        match self {
            Self::Listing(session) => Some((session, None)),
            Self::Tree(_) => None,
            Self::Notification(call) => Some((&call.session, Some(&call.workspace))),
        }
    }

    /// What opening it asks of the model at `moment`.
    fn act(&self, moment: Instant) -> ReaderAct {
        match self {
            Self::Listing(session) | Self::Tree(session) => {
                ReaderAct::OpenSession(session.clone(), moment)
            }
            Self::Notification(call) => call.open_act(moment),
        }
    }
}

/// The span of `was` an edit that left `is` changed, and what it wrote there: the longest run the two begin with alike
/// and the longest they end with alike, each on a character's boundary, stand.
fn edited<'a>(was: &str, is: &'a str) -> (std::ops::Range<usize>, &'a str) {
    let before = was
        .char_indices()
        .zip(is.chars())
        .find(|((_, was), is)| was != is)
        .map_or(was.len().min(is.len()), |((at, _), _)| at);
    let after = was[before..]
        .chars()
        .rev()
        .zip(is[before..].chars().rev())
        .take_while(|(was, is)| was == is)
        .map(|(was, _)| was.len_utf8())
        .sum::<usize>();
    (before..was.len() - after, &is[before..is.len() - after])
}

#[cfg(test)]
mod tests {
    use super::edited;

    #[test]
    fn an_edit_is_the_span_it_changed_and_what_it_wrote_there() {
        assert_eq!(edited("abc", "abXc"), (2..2, "X"));
        assert_eq!(edited("abc", "ac"), (1..2, ""));
        assert_eq!(edited("abc", "abc"), (3..3, ""));
        assert_eq!(edited("", "hello"), (0..0, "hello"));
        assert_eq!(edited("aaa", "aaaa"), (3..3, "a"));
        assert_eq!(edited("héllo", "hallo"), (1..3, "a"));
        // Where the edit could be told more ways than one, the longest run alike before it stands.
        assert_eq!(edited("one two", "one three two"), (5..5, "hree t"));
    }
}
