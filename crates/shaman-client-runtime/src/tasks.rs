//! The Session-scoped work the runtime owns: the live event subscription and
//! the tasks establishing it, attaching a Session, the listings, the catalog
//! streams of the Origins a Client lists, the Subagent tree it follows, the
//! Workspace resolutions in flight and the thumbnails and Forge images being
//! fetched.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
};

use anyhow::Result;
use shaman_client_model::{
    agent_selection::NewSessionAgentRequest,
    attachments::ThumbnailRequest,
    forge_media::ForgeMediaRequest,
    listing::SessionListRequest,
    model_picker::ModelListRequest,
    submission::CreationAttempt,
    visuals::{VisualDocumentRequest, VisualExportRequest, VisualStillRequest},
    workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface},
};
use shaman_managed_client::{Administration, ManagedClient, SessionCommands, SessionSubscription};
use shaman_protocol::{
    Origin, RecentWorkspaceRequest, ResolveWorkspaceRequest, ResolvedWorkspace, SessionReference,
    SkillCatalogRequest,
};
use tokio::task::JoinHandle;

use crate::{
    attach::{AttachOperationId, AttachOutcome, SessionAttach},
    spawn::{
        Arrival, Arrivals, SkillCatalogOperation, finish_listing, replace_listing,
        spawn_model_listing, spawn_new_session_agent_reading, spawn_origin_catalog_forwarder,
        spawn_origin_catalog_retry_forwarder, spawn_session_attach, spawn_session_listing,
        spawn_session_listing_after, spawn_session_subscription, spawn_skill_catalog_operation,
        spawn_workspace_listing, spawn_workspace_resolution,
    },
};

/// Aborts each of `fetching` whose request is not `awaited`, and forgets it.
fn abort_unawaited<R: Eq + std::hash::Hash>(
    fetching: &mut HashMap<R, JoinHandle<()>>,
    awaited: &HashSet<R>,
) {
    fetching.retain(|request, task| {
        let keep = awaited.contains(request);
        if !keep {
            task.abort();
        }
        keep
    });
}

#[derive(Default)]
pub(crate) struct SessionTasks {
    pub(crate) subscription: Option<SessionSubscription>,
    /// The Session the live subscription is of, where the runtime was told.
    stream_of: Option<SessionReference>,
    /// Which stream is held, counted afresh each time one is adopted or let
    /// go, so an event of a stream let go of since is told from one of the
    /// stream held.
    pub(crate) stream: u64,
    subscribing: Option<(SessionReference, JoinHandle<()>)>,
    /// The Session attach the reader is waiting on, correlated so that
    /// only their newest choice can land.
    session_attach: SessionAttach,
    /// One in-flight Session listing per surface and Origin: the picker and
    /// Sidebar list at once, and each may ask several Servers
    /// concurrently. A fresh request supersedes only that exact
    /// surface-and-Origin conversation.
    listing_sessions: HashMap<
        (shaman_client_model::listing::SessionListSurface, Origin),
        (SessionListRequest, JoinHandle<()>),
    >,
    /// The Workspace Picker's one listing in flight, superseded by the next
    /// opening.
    listing_workspaces: Option<(WorkspaceListRequest, JoinHandle<()>)>,
    /// The Model Picker's one listing in flight, superseded by the next
    /// opening or retry.
    listing_models: Option<(ModelListRequest, JoinHandle<()>)>,
    listing_skills: Option<((Origin, SkillCatalogRequest), JoinHandle<()>)>,
    reading_new_session_agent: Option<(NewSessionAgentRequest, JoinHandle<()>)>,
    catalog_sequence: u64,
    catalog_origins: HashMap<Origin, (u64, JoinHandle<()>)>,
    /// The per-tree subscription a Client follows, named by the Session it
    /// was asked through.
    subagent_tree: Option<(SessionReference, JoinHandle<()>)>,
    resolving_workspaces: HashMap<WorkspaceResolutionSurface, (u64, JoinHandle<()>)>,
    /// Each thumbnail fetch in flight, by the request its answer names.
    pub(crate) fetching_thumbnails: HashMap<ThumbnailRequest, JoinHandle<()>>,
    fetching_forge_media: HashMap<ForgeMediaRequest, JoinHandle<()>>,
    fetching_visual_stills: HashMap<VisualStillRequest, JoinHandle<()>>,
    fetching_visual_documents: HashMap<VisualDocumentRequest, JoinHandle<()>>,
    fetching_visual_exports: HashMap<VisualExportRequest, JoinHandle<()>>,
    /// The Session creation request currently in flight, if any; replaced and
    /// aborted whenever a retry supersedes it.
    creating_session: Option<(CreationAttempt, JoinHandle<()>)>,
    /// An in-flight Title derivation task, aborted on cancel or when superseded.
    title_proposal: Option<JoinHandle<()>>,
}

impl SessionTasks {
    /// Tracks a newly spawned Session creation task, aborting any superseded
    /// earlier creation attempt so a delayed failure cannot race with a retry.
    pub(crate) fn replace_creation(&mut self, attempt: CreationAttempt, task: JoinHandle<()>) {
        if let Some((_, previous)) = self.creating_session.replace((attempt, task)) {
            previous.abort();
        }
    }

    /// Replaces any in-flight Title derivation task, aborting the previous one.
    pub(crate) fn replace_title_proposal(&mut self, task: JoinHandle<()>) {
        if let Some(previous) = self.title_proposal.replace(task) {
            previous.abort();
        }
    }

    /// Aborts any in-flight Title derivation task.
    pub(crate) fn cancel_title_proposal(&mut self) {
        if let Some(previous) = self.title_proposal.take() {
            previous.abort();
        }
    }

    /// Returns whether `attempt` matches the active creation (clearing it when
    /// it does) or `false` when a newer retry has already superseded it.
    pub(crate) fn take_creation_failure(&mut self, attempt: CreationAttempt) -> bool {
        match self.creating_session.as_ref() {
            Some((current, _)) if *current != attempt => false,
            Some(_) => {
                self.creating_session = None;
                true
            }
            None => true,
        }
    }

    /// Clears the tracked Session creation once a Session is created.
    pub(crate) fn finish_creation(&mut self) {
        self.creating_session = None;
    }

    /// Drops the live subscription, leaving any attempt to establish a new one
    /// running: the Session itself is still current.
    pub(crate) fn end_subscription(&mut self) {
        self.subscription = None;
        self.stream_of = None;
        self.stream = self.stream.wrapping_add(1);
    }

    /// Drops the live subscription along with any attempt to re-establish it,
    /// so nothing reconnects to a Session left behind.
    ///
    /// A Session attach is left alone: this is also the housekeeping a client
    /// with no Session open does, and a reader attaching one from the Landing
    /// has no Session open yet.
    pub(crate) fn detach(&mut self) {
        self.end_subscription();
        self.abort_subscribing();
    }

    /// The reader left the Session they were on — for the Landing, another
    /// Workspace, or another Origin. Nothing that was being loaded for them is
    /// still an answer to where they are, so the Session attach goes with the
    /// subscription.
    pub(crate) fn leave_session(&mut self) {
        self.detach();
        self.session_attach.abandon();
    }

    /// The Session a subscription is being established for, if any.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn subscribing(&self) -> Option<&SessionReference> {
        self.subscribing.as_ref().map(|(reference, _)| reference)
    }

    pub(crate) fn abort_subscribing(&mut self) {
        if let Some((_, task)) = self.subscribing.take() {
            task.abort();
        }
    }

    /// Keeps exactly the per-tree subscription wanted: the one asked through
    /// `wanted`, or none. A subscription asked through the same Session is
    /// kept, whichever Session of its tree the reader moves to.
    pub(crate) fn follow_subagent_tree(
        &mut self,
        client: &ManagedClient,
        wanted: Option<SessionReference>,
        arrivals: &Arrivals,
    ) {
        if self.subagent_tree.as_ref().map(|(through, _)| through) == wanted.as_ref() {
            return;
        }
        if let Some((_, task)) = self.subagent_tree.take() {
            task.abort();
        }
        let Some(through) = wanted else {
            return;
        };
        let mut subscription = client
            .session_commands_for(through.origin.clone())
            .subscribe_subagent_tree(through.session_id);
        let arrivals = arrivals.clone();
        let forwarded = through.clone();
        let task = tokio::spawn(async move {
            while let Some(event) = subscription.next().await {
                if arrivals
                    .send(Arrival::Tree {
                        through: forwarded.clone(),
                        event,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        self.subagent_tree = Some((through, task));
    }

    pub(crate) fn reset_skill_listing(&mut self) {
        if let Some((_, task)) = self.listing_skills.take() {
            task.abort();
        }
    }

    pub(crate) fn fetch_thumbnail(&mut self, request: ThumbnailRequest, task: JoinHandle<()>) {
        self.fetching_thumbnails.insert(request, task);
    }

    /// Aborts every thumbnail fetch whose answer nothing waits on any longer —
    /// its Session left, its Landing moved, the Setting or the Client's
    /// drawing changed, the label that bound it deleted — and forgets those
    /// already answered. An answer sent before the abort is still dropped by
    /// its request.
    pub(crate) fn abort_unawaited_thumbnails(&mut self, awaited: &HashSet<ThumbnailRequest>) {
        abort_unawaited(&mut self.fetching_thumbnails, awaited);
    }

    pub(crate) fn fetch_forge_media(&mut self, request: ForgeMediaRequest, task: JoinHandle<()>) {
        self.fetching_forge_media.insert(request, task);
    }

    /// Aborts every fetch of a Forge's image whose answer nothing waits on
    /// any longer, as [`Self::abort_unawaited_thumbnails`] does.
    pub(crate) fn abort_unawaited_forge_media(&mut self, awaited: &HashSet<ForgeMediaRequest>) {
        abort_unawaited(&mut self.fetching_forge_media, awaited);
    }

    pub(crate) fn fetch_visual_still(&mut self, request: VisualStillRequest, task: JoinHandle<()>) {
        self.fetching_visual_stills.insert(request, task);
    }

    pub(crate) fn abort_unawaited_visual_stills(&mut self, awaited: &HashSet<VisualStillRequest>) {
        abort_unawaited(&mut self.fetching_visual_stills, awaited);
    }

    pub(crate) fn fetch_visual_document(
        &mut self,
        request: VisualDocumentRequest,
        task: JoinHandle<()>,
    ) {
        self.fetching_visual_documents.insert(request, task);
    }

    pub(crate) fn abort_unawaited_visual_documents(
        &mut self,
        awaited: &HashSet<VisualDocumentRequest>,
    ) {
        abort_unawaited(&mut self.fetching_visual_documents, awaited);
    }

    pub(crate) fn fetch_visual_export(
        &mut self,
        request: VisualExportRequest,
        task: JoinHandle<()>,
    ) {
        self.fetching_visual_exports.insert(request, task);
    }

    pub(crate) fn abort_unawaited_visual_exports(
        &mut self,
        awaited: &HashSet<VisualExportRequest>,
    ) {
        abort_unawaited(&mut self.fetching_visual_exports, awaited);
    }
    pub(crate) fn reconcile_catalog_origins(
        &mut self,
        client: &ManagedClient,
        wanted: HashSet<Origin>,
        arrivals: &Arrivals,
    ) {
        self.catalog_origins.retain(|origin, (_, task)| {
            let keep = wanted.contains(origin) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for origin in wanted {
            if self.catalog_origins.contains_key(&origin) {
                continue;
            }
            self.catalog_sequence = self.catalog_sequence.wrapping_add(1).max(1);
            let id = self.catalog_sequence;
            let task = spawn_origin_catalog_forwarder(
                client.for_origin(origin.clone()).subscribe_catalog(),
                origin.clone(),
                id,
                arrivals.clone(),
            );
            self.catalog_origins.insert(origin, (id, task));
        }
    }

    /// Whether `id` is still the live catalog stream task tracked for `origin`.
    pub(crate) fn is_current_catalog_origin(&self, origin: &Origin, id: u64) -> bool {
        self.catalog_origins
            .get(origin)
            .is_some_and(|(current, _)| *current == id)
    }

    /// Drops the catalog stream entry for `origin` when its task `id` ends (as
    /// on removal or terminal failure), so no finished task lingers or blocks
    /// a future stream under the same name.
    pub(crate) fn finish_catalog_origin(&mut self, origin: &Origin, id: u64) {
        if self.is_current_catalog_origin(origin, id) {
            self.catalog_origins.remove(origin);
        }
    }

    /// Replaces one Remote's recovering subscription and refreshes its Session
    /// listing so a reader's explicit retry completes its `?wake=true` probe
    /// strictly before either the SSE reconnect or the passive `list_sessions`
    /// request is sent (ADR-0104).
    pub(crate) fn retry_catalog_origin(
        &mut self,
        client: &ManagedClient,
        commands: SessionCommands,
        request: SessionListRequest,
        arrivals: &Arrivals,
    ) {
        let origin = request.origin().clone();
        if let Some((_, task)) = self.catalog_origins.remove(&origin) {
            task.abort();
        }
        self.catalog_sequence = self.catalog_sequence.wrapping_add(1).max(1);
        let id = self.catalog_sequence;
        let (wake_done_tx, wake_done_rx) = tokio::sync::oneshot::channel();
        let task = spawn_origin_catalog_retry_forwarder(
            client.administration(),
            client.for_origin(origin.clone()),
            origin.clone(),
            id,
            wake_done_tx,
            arrivals.clone(),
        );
        self.catalog_origins.insert(origin, (id, task));

        let key = (request.surface(), request.origin().clone());
        if let Some((_, superseded)) = self.listing_sessions.remove(&key) {
            superseded.abort();
        }
        let listing = spawn_session_listing_after(
            commands,
            request.clone(),
            Some(wake_done_rx),
            arrivals.clone(),
        );
        self.listing_sessions.insert(key, (request, listing));
    }

    pub(crate) fn resolve_workspace(
        &mut self,
        commands: SessionCommands,
        origin: Origin,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        request: ResolveWorkspaceRequest,
        arrivals: &Arrivals,
    ) {
        self.schedule_workspace_resolution(
            origin,
            surface,
            request_id,
            async move { commands.resolve_workspace(request).await },
            arrivals,
        );
    }

    /// Asks the Client's own Server where a Client with no directory of its own
    /// to begin in opens, answering as the Landing resolution `request_id`: it
    /// is where the Landing stands as the Client opens, as resolving the
    /// directory a Client was run in is for one that has one.
    pub(crate) fn resolve_recent_workspace(
        &mut self,
        commands: Administration,
        request_id: u64,
        request: RecentWorkspaceRequest,
        arrivals: &Arrivals,
    ) {
        self.schedule_workspace_resolution(
            Origin::Local,
            WorkspaceResolutionSurface::Landing,
            request_id,
            async move { commands.recent_workspace(request).await },
            arrivals,
        );
    }

    /// Asks `origin`'s Server for its Sidekick Workspace, answering as the
    /// Sidekick resolution `request_id`; a later `/sidekick` supersedes it.
    pub(crate) fn resolve_sidekick_workspace(
        &mut self,
        commands: SessionCommands,
        origin: Origin,
        request_id: u64,
        arrivals: &Arrivals,
    ) {
        self.schedule_workspace_resolution(
            origin,
            WorkspaceResolutionSurface::Sidekick,
            request_id,
            async move { commands.sidekick_workspace().await },
            arrivals,
        );
    }

    /// Runs `resolution` as `surface`'s resolution `request_id`, answering on
    /// `arrivals`, and aborts whatever that surface was still resolving: only
    /// its latest request is answered.
    fn schedule_workspace_resolution(
        &mut self,
        origin: Origin,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        resolution: impl Future<Output = Result<ResolvedWorkspace>> + Send + 'static,
        arrivals: &Arrivals,
    ) {
        let task =
            spawn_workspace_resolution(origin, surface, request_id, resolution, arrivals.clone());
        if let Some((_, superseded)) = self
            .resolving_workspaces
            .insert(surface, (request_id, task))
        {
            superseded.abort();
        }
    }

    pub(crate) fn finish_workspace_resolution(
        &mut self,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
    ) {
        if self
            .resolving_workspaces
            .get(&surface)
            .is_some_and(|(active, _)| *active == request_id)
        {
            self.resolving_workspaces.remove(&surface);
        }
    }

    pub(crate) fn cancel_workspace_resolution(&mut self, surface: WorkspaceResolutionSurface) {
        if let Some((_, task)) = self.resolving_workspaces.remove(&surface) {
            task.abort();
        }
    }

    pub(crate) fn reset_workspace_resolutions(&mut self) {
        for (_, (_, task)) in self.resolving_workspaces.drain() {
            task.abort();
        }
    }

    /// Takes over a subscription a spawned task established.
    pub(crate) fn adopt(
        &mut self,
        of: Option<SessionReference>,
        subscription: SessionSubscription,
    ) {
        self.subscription = Some(subscription);
        self.stream_of = of;
        self.stream = self.stream.wrapping_add(1);
    }

    /// The Session the live subscription is of, where the runtime was told.
    pub(crate) fn stream_of(&self) -> Option<&SessionReference> {
        self.stream_of.as_ref()
    }

    /// The Session the attach awaited is of, for a test.
    #[cfg(test)]
    pub(crate) fn attaching(&self) -> Option<(AttachOperationId, &SessionReference)> {
        self.session_attach.awaited()
    }

    /// Subscribes to `reference`, abandoning any subscription attempt already
    /// in flight for an earlier Session.
    pub(crate) fn resubscribe(
        &mut self,
        commands: SessionCommands,
        reference: SessionReference,
        arrivals: &Arrivals,
    ) {
        self.abort_subscribing();
        self.spawn_subscribe(commands, reference, arrivals);
    }

    /// Subscribes to `reference` only when no attempt is already in flight,
    /// so stream recovery never restarts a connection that is still retrying.
    pub(crate) fn subscribe_if_idle(
        &mut self,
        commands: SessionCommands,
        reference: SessionReference,
        arrivals: &Arrivals,
    ) {
        if self.subscribing.is_none() {
            self.spawn_subscribe(commands, reference, arrivals);
        }
    }

    fn spawn_subscribe(
        &mut self,
        commands: SessionCommands,
        reference: SessionReference,
        arrivals: &Arrivals,
    ) {
        self.subscribing = Some((
            reference.clone(),
            spawn_session_subscription(commands, reference, arrivals.clone()),
        ));
    }

    /// Forgets the subscription attempt for `reference` now that it connected.
    pub(crate) fn finish_subscribing(&mut self, reference: &SessionReference) {
        if self
            .subscribing
            .as_ref()
            .is_some_and(|(subscribing, _)| subscribing == reference)
        {
            self.subscribing = None;
        }
    }

    /// Attaches to `reference`, superseding whatever attach was already in
    /// flight: the Session the reader just chose is the one they are waiting
    /// on. The live subscription is left alone until the target hydrates, so
    /// the Session on screen keeps its stream throughout.
    pub(crate) fn attach(
        &mut self,
        commands: SessionCommands,
        reference: SessionReference,
        arrivals: &Arrivals,
    ) {
        let arrivals = arrivals.clone();
        self.session_attach.begin(reference, |target, operation| {
            spawn_session_attach(commands, target, operation, arrivals)
        });
    }

    /// Begins an attach of `reference` whose work `spawn` makes, for a test
    /// that answers it by hand.
    #[cfg(test)]
    pub(crate) fn attach_with(
        &mut self,
        reference: SessionReference,
        spawn: impl FnOnce(SessionReference, AttachOperationId) -> JoinHandle<()>,
    ) {
        self.session_attach.begin(reference, spawn);
    }

    /// Whether a finished attach is still the one the reader is waiting
    /// on, forgetting nothing.
    pub(crate) fn awaits_attach(&self, operation: AttachOperationId) -> bool {
        self.session_attach.awaits(operation)
    }

    /// Whether a finished attach is still the one the reader is waiting
    /// on, forgetting it when it is.
    pub(crate) fn settle_attach(&mut self, operation: AttachOperationId) -> AttachOutcome {
        self.session_attach.settle(operation)
    }

    pub(crate) fn finish_listing_sessions(&mut self, request: &SessionListRequest) {
        let key = (request.surface(), request.origin().clone());
        if self
            .listing_sessions
            .get(&key)
            .is_some_and(|(active, _)| active == request)
        {
            self.listing_sessions.remove(&key);
        }
    }

    pub(crate) fn finish_listing_workspaces(&mut self, request: &WorkspaceListRequest) {
        finish_listing(&mut self.listing_workspaces, request);
    }

    pub(crate) fn list_workspaces(
        &mut self,
        commands: SessionCommands,
        request: WorkspaceListRequest,
        arrivals: &Arrivals,
    ) {
        let arrivals = arrivals.clone();
        replace_listing(&mut self.listing_workspaces, request, |request| {
            spawn_workspace_listing(commands, request, arrivals)
        });
    }

    pub(crate) fn finish_listing_models(&mut self, request: &ModelListRequest) {
        finish_listing(&mut self.listing_models, request);
    }

    pub(crate) fn list_models(
        &mut self,
        commands: SessionCommands,
        request: ModelListRequest,
        arrivals: &Arrivals,
    ) {
        let arrivals = arrivals.clone();
        replace_listing(&mut self.listing_models, request, |request| {
            spawn_model_listing(commands, request, arrivals)
        });
    }

    pub(crate) fn list_sessions(
        &mut self,
        commands: SessionCommands,
        request: SessionListRequest,
        arrivals: &Arrivals,
    ) {
        let arrivals = arrivals.clone();
        let key = (request.surface(), request.origin().clone());
        if let Some((_, superseded)) = self.listing_sessions.remove(&key) {
            superseded.abort();
        }
        let task = spawn_session_listing(commands, request.clone(), arrivals);
        self.listing_sessions.insert(key, (request, task));
    }

    pub(crate) fn finish_reading_new_session_agent(&mut self, request: &NewSessionAgentRequest) {
        finish_listing(&mut self.reading_new_session_agent, request);
    }

    pub(crate) fn read_new_session_agent_if_needed(
        &mut self,
        commands: SessionCommands,
        request: NewSessionAgentRequest,
        arrivals: &Arrivals,
    ) {
        if self
            .reading_new_session_agent
            .as_ref()
            .is_some_and(|(active, _)| *active == request)
        {
            return;
        }
        let arrivals = arrivals.clone();
        replace_listing(&mut self.reading_new_session_agent, request, |request| {
            spawn_new_session_agent_reading(commands, request, arrivals)
        });
    }

    pub(crate) fn list_skills_if_needed(
        &mut self,
        commands: SessionCommands,
        origin: Origin,
        request: SkillCatalogRequest,
        arrivals: &Arrivals,
    ) {
        let qualified_request = (origin, request);
        if self
            .listing_skills
            .as_ref()
            .is_some_and(|(active, _)| active == &qualified_request)
        {
            return;
        }
        let arrivals = arrivals.clone();
        replace_listing(
            &mut self.listing_skills,
            qualified_request,
            |(origin, request)| {
                spawn_skill_catalog_operation(
                    commands,
                    origin,
                    request,
                    arrivals,
                    SkillCatalogOperation::List,
                )
            },
        );
    }

    pub(crate) fn refresh_skills(
        &mut self,
        commands: SessionCommands,
        origin: Origin,
        request: SkillCatalogRequest,
        arrivals: &Arrivals,
    ) {
        let arrivals = arrivals.clone();
        replace_listing(
            &mut self.listing_skills,
            (origin, request),
            |(origin, request)| {
                spawn_skill_catalog_operation(
                    commands,
                    origin,
                    request,
                    arrivals,
                    SkillCatalogOperation::Refresh,
                )
            },
        );
    }
}

impl Drop for SessionTasks {
    fn drop(&mut self) {
        self.leave_session();
        for (_, (_, task)) in self.listing_sessions.drain() {
            task.abort();
        }
        if let Some((_, task)) = self.listing_workspaces.take() {
            task.abort();
        }
        if let Some((_, task)) = self.listing_models.take() {
            task.abort();
        }
        if let Some((_, task)) = self.listing_skills.take() {
            task.abort();
        }
        if let Some((_, task)) = self.reading_new_session_agent.take() {
            task.abort();
        }
        for (_, (_, task)) in self.catalog_origins.drain() {
            task.abort();
        }
        if let Some((_, task)) = self.subagent_tree.take() {
            task.abort();
        }
        for (_, (_, task)) in self.resolving_workspaces.drain() {
            task.abort();
        }
        for (_, task) in self.fetching_thumbnails.drain() {
            task.abort();
        }
        for (_, task) in self.fetching_forge_media.drain() {
            task.abort();
        }
        for (_, task) in self.fetching_visual_stills.drain() {
            task.abort();
        }
        for (_, task) in self.fetching_visual_documents.drain() {
            task.abort();
        }
        for (_, task) in self.fetching_visual_exports.drain() {
            task.abort();
        }
        if let Some((_, task)) = self.creating_session.take() {
            task.abort();
        }
        if let Some(task) = self.title_proposal.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finish_catalog_origin_drops_only_matching_task_id() {
        let mut tasks = SessionTasks::default();
        let studio = Origin::Remote("studio".to_owned());
        let first = tokio::spawn(std::future::pending::<()>());
        tasks.catalog_origins.insert(studio.clone(), (1, first));

        // A stale id cannot drop a newer task.
        tasks.finish_catalog_origin(&studio, 2);
        assert!(tasks.is_current_catalog_origin(&studio, 1));

        // The matching id drops the entry so nothing finished lingers.
        tasks.finish_catalog_origin(&studio, 1);
        assert!(!tasks.catalog_origins.contains_key(&studio));
    }

    #[tokio::test]
    async fn retry_catalog_origin_completes_wake_probe_before_listing_sessions_or_sse() {
        use std::sync::{Arc, Mutex};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            sync::mpsc,
            time::{Duration, timeout},
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = events.clone();

        let build_id = shaman_managed_client::build_identity::for_current_executable().unwrap();
        let health_build_id = build_id.clone();

        // Minimal loopback HTTP/1.1 mock recording request order and delaying
        // the `?wake=true` probe response to expose any concurrent race with
        // passive `GET /v1/sessions` or SSE reconnect.
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let recorded = recorded.clone();
                let health_build_id = health_build_id.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let request_line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let target = request_line
                        .split_whitespace()
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" ");

                    if target == "GET /health" {
                        let health = shaman_protocol::Health::new(
                            shaman_protocol::ServerIdentity {
                                protocol_version: shaman_protocol::PROTOCOL_VERSION,
                                instance_id: uuid::Uuid::nil(),
                                pid: std::process::id(),
                                build_identity: health_build_id,
                            },
                            shaman_protocol::LifecycleState::Ready,
                        );
                        let body = serde_json::to_string(&health).unwrap();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }
                    if target == "GET /v1/events" || target.starts_with("GET /v1/session-events") {
                        // Keep local lifecycle & catalog streams open quietly.
                        let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        return;
                    }

                    recorded.lock().unwrap().push(format!("start:{target}"));
                    if target == "POST /v1/pairing/remotes/ubuntu/health?wake=true" {
                        // Delay the wake answer so a racing `list_sessions` would arrive first.
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let body = serde_json::to_string(&shaman_protocol::RemoteHealth {
                            protocol_version: Some(shaman_protocol::PROTOCOL_VERSION),
                            status: shaman_protocol::RemoteStatus::Available,
                            unreachable: None,
                            host: None,
                            wrong_pin: false,
                        })
                        .unwrap();
                        recorded.lock().unwrap().push(format!("end:{target}"));
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }
                    if target == "GET /v1/remotes/ubuntu/v1/sessions" {
                        let body =
                            serde_json::to_string(&shaman_protocol::SessionListing(Vec::new()))
                                .unwrap();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }
                    if target.starts_with("GET /v1/remotes/ubuntu/v1/session-events") {
                        let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                });
            }
        });

        let state_dir = tempfile::tempdir().unwrap();
        let channel = "retry-order-test";
        let channel_dir = state_dir.path().join(channel);
        std::fs::create_dir_all(&channel_dir).unwrap();
        let descriptor = shaman_protocol::RuntimeDescriptor {
            base_url: format!("http://{addr}"),
            token: "test-token".to_owned(),
            identity: shaman_protocol::ServerIdentity {
                protocol_version: shaman_protocol::PROTOCOL_VERSION,
                instance_id: uuid::Uuid::nil(),
                pid: std::process::id(),
                build_identity: build_id,
            },
        };
        std::fs::write(
            channel_dir.join("runtime.json"),
            serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();

        let client = ManagedClient::connect(
            shaman_managed_client::ManagedClientConfig::new(state_dir.path(), channel)
                .unwrap()
                .with_startup_timeout(Duration::from_millis(500)),
        )
        .await
        .unwrap();

        let ubuntu = Origin::Remote("ubuntu".to_owned());
        let mut sidebar = shaman_client_model::sidebar::SidebarListing::new(
            shaman_protocol::Workspace::directory(state_dir.path().to_path_buf()),
        );
        let request = sidebar.retry_origin(ubuntu.clone());
        let commands = client.session_commands_for(ubuntu);
        let (arrivals_tx, mut arrivals_rx) = mpsc::unbounded_channel();
        let arrivals_tx = Arrivals::new(arrivals_tx);

        let mut tasks = SessionTasks::default();
        tasks.retry_catalog_origin(&client, commands, request, &arrivals_tx);

        // Wait until the session listing answer arrives.
        timeout(Duration::from_secs(5), async {
            while let Some(arrival) = arrivals_rx.recv().await {
                if matches!(arrival, Arrival::Picker(_)) {
                    break;
                }
            }
        })
        .await
        .expect("session listing completes after wake");

        let log = events.lock().unwrap().clone();
        assert!(
            log.len() >= 3,
            "expected wake start, wake end, and listing/SSE, got {log:?}"
        );
        assert_eq!(
            log[0],
            "start:POST /v1/pairing/remotes/ubuntu/health?wake=true"
        );
        assert_eq!(
            log[1],
            "end:POST /v1/pairing/remotes/ubuntu/health?wake=true"
        );
        assert!(
            log[2..]
                .iter()
                .any(|entry| entry == "start:GET /v1/remotes/ubuntu/v1/sessions"),
            "passive list_sessions must arrive only after ?wake=true completes: {log:?}"
        );

        drop(tasks);
        server_task.abort();
    }
}
