//! The commands a Peer may ask of a Server's work, and the readers of its
//! Sessions, catalog and Subagent trees, all sent over a transport:
//! `shaman-managed-client`'s loopback one, or the Pairing transport to a Remote reached over
//! its Pairing alone. Nothing here learns which.
//!
//! These are exactly the commands whose routes the Serving side lets a Peer
//! ask. What only a Client's own Server answers — its Settings, its
//! Onboarding, its Pairings and Relays — is its administration, which is
//! `shaman-managed-client`'s and is sent to that Server alone.

use std::{fmt::Display, future::Future, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use http::{Method, header::CONTENT_TYPE};
use http_body_util::BodyExt;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Serialize, de::DeserializeOwned};

use crate::protocol::{
    AdmitPromptRequest, AgentSelection, AttachmentDescriptor, AttachmentId, CreateSessionRequest,
    Health, InterruptOutcome, ModelCatalog, MoveOutcome, MoveSessionRequest, Prompt, PromptId,
    ResolveWorkspaceRequest, SESSION_ERROR_CODE_HEADER, SessionApprovalPosture, SessionError,
    SessionErrorCode, SessionId, SessionListItem, SessionListing, SessionSnapshot, SessionSummary,
    SessionTitleProposal, SessionTitleProposalOffer, SetSessionIconRequest, SetSessionTitleRequest,
    SetWorkspaceDescriptionRequest, SetWorkspaceIconRequest, SettleSessionRequest, SkillCatalog,
    SkillCatalogRequest, UpdateAgentSelectionRequest, UpdateApprovalPostureRequest,
    ViewSessionRequest, WorkspaceId, WorkspaceListing,
};

use crate::{
    SessionCatalogSubscription, SessionSubscription, SubagentTreeSubscription,
    transport::{Transport, TransportResponse},
};

/// The commands a Peer may ask of the one Server's work a transport reaches.
#[derive(Clone)]
pub struct SessionCommands {
    transport: Arc<dyn Transport>,
    timings: SessionCommandTimings,
}

/// Default silence timeout for a single open Session stream before refreshing
/// it from an authoritative snapshot (ADR-0123, Spec #1168, #1187).
///
/// The Server sends `: keep-alive` SSE comments every 10 s, so a quiet agent
/// on a healthy stream resets this deadline every 10 s and is left alone.
pub const DEFAULT_SESSION_SILENCE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the commands and readers wait: a reader's backoff between
/// reconnections, the deadline a whole Attachment request is held to, and how
/// long a single open Session stream may remain completely silent (including
/// keepalives) before refreshing from a fresh snapshot.
#[derive(Clone, Copy, Debug)]
pub struct SessionCommandTimings {
    pub initial_recovery_backoff: Duration,
    pub max_recovery_backoff: Duration,
    pub attachment_fetch_timeout: Duration,
    pub session_silence_timeout: Duration,
}

impl SessionCommands {
    pub fn new(transport: Arc<dyn Transport>, timings: SessionCommandTimings) -> Self {
        Self { transport, timings }
    }

    pub fn recovery_backoff(&self) -> (Duration, Duration) {
        (
            self.timings.initial_recovery_backoff,
            self.timings.max_recovery_backoff,
        )
    }

    /// Waits until the Server, having refused what takes `wanted`, is worth
    /// asking for it again, as [`Transport::allowed_again`] says.
    pub async fn allowed_again(&self, wanted: Option<crate::protocol::PeerCapability>) {
        self.transport.allowed_again(wanted).await;
    }

    /// Waits until automatic stream/subscription reconnection is permitted by
    /// the underlying transport (ADR-0123).
    pub async fn wait_for_stream_reconnect(&self) {
        self.transport.wait_for_stream_reconnect().await;
    }

    /// Signal that the underlying ordinary connection was replaced.
    pub fn connection_replaced(&self) -> crate::ConnectionChanges {
        self.transport.connection_replaced()
    }

    pub fn subscribe_catalog(&self) -> SessionCatalogSubscription {
        SessionCatalogSubscription::open_attached(
            self.transport.clone(),
            self.timings.initial_recovery_backoff,
            self.timings.max_recovery_backoff,
        )
    }

    pub fn subscribe_subagent_tree(&self, session_id: SessionId) -> SubagentTreeSubscription {
        SubagentTreeSubscription::open(
            self.transport.clone(),
            session_id,
            self.timings.initial_recovery_backoff,
            self.timings.max_recovery_backoff,
        )
    }

    /// The Session's stream, read to its end and not reopened.
    pub async fn subscribe_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        SessionSubscription::open(self.transport.as_ref(), session_id).await
    }

    /// The Session's stream, reopened whenever it drops, over the transport
    /// an attached stream runs over: one bound to the Server as it stands,
    /// where the transport can tell, so the stream ends once that Server is
    /// replaced and its reader attaches afresh.
    pub async fn attach_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        SessionSubscription::open_attached(
            self.transport.clone().attached(),
            session_id,
            self.timings.initial_recovery_backoff,
            self.timings.max_recovery_backoff,
            self.timings.session_silence_timeout,
        )
        .await
    }

    pub async fn resolve_workspace(
        &self,
        request: ResolveWorkspaceRequest,
    ) -> Result<crate::protocol::ResolvedWorkspace> {
        self.post_json("/v1/workspaces/resolve", &request, "Workspace resolution")
            .await
    }

    pub async fn list_directory(
        &self,
        request: crate::protocol::ListDirectoryRequest,
    ) -> Result<crate::protocol::DirectoryListing> {
        let path = with_query("/v1/workspaces/directory", &request)?;
        let response = self
            .send(bodiless(Method::GET, &path)?, "directory listing")
            .await?;
        decode_api_response(response, "Directory listing").await
    }

    /// The Usage Metrics of the Server this transport reaches. The query
    /// rides the body, as the Server's route asks.
    pub async fn usage_metrics(
        &self,
        query: &crate::protocol::UsageMetricsQuery,
    ) -> Result<crate::protocol::UsageMetricsReport> {
        self.post_json("/v1/usage-metrics", query, "Usage Metrics read")
            .await
    }

    /// The Insights of the Server this transport reaches, asked as its Usage
    /// Metrics are.
    pub async fn insights(
        &self,
        query: &crate::protocol::InsightsQuery,
    ) -> Result<crate::protocol::InsightsReport> {
        self.post_json("/v1/usage-metrics/insights", query, "Insights read")
            .await
    }

    /// The Sidekick Workspace of the Server this transport reaches, which
    /// that Server makes the first time it is asked for.
    pub async fn sidekick_workspace(&self) -> Result<crate::protocol::ResolvedWorkspace> {
        self.post_without_body("/v1/workspaces/sidekick", "Sidekick Workspace")
            .await
    }

    pub async fn list_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.post_json("/v1/skills", &request, "Skill Catalog listing")
            .await
    }

    pub async fn refresh_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.post_json("/v1/skills/refresh", &request, "Skill Catalog refresh")
            .await
    }

    /// What the Server says of itself: its lifecycle, the Agent Selection its
    /// Landing has stored and the one a Session begun with none would get.
    pub async fn health(&self) -> Result<Health> {
        self.get_json("/health", "Health").await
    }

    pub async fn list_models(&self) -> Result<ModelCatalog> {
        self.get_json("/v1/models", "Model listing").await
    }

    pub async fn refresh_models(&self) -> Result<ModelCatalog> {
        self.post_without_body("/v1/models/refresh", "Model catalog refresh")
            .await
    }

    pub async fn warm_models(&self) -> Result<()> {
        let response = self
            .send(
                bodiless(Method::POST, "/v1/models/warm")?,
                "Model catalog warm-up",
            )
            .await?;
        decode_empty_api_response(response, "Model catalog warm-up").await
    }

    pub async fn preview_checkout_removal(
        &self,
        target: crate::protocol::CheckoutRemovalTarget,
    ) -> Result<crate::protocol::CheckoutRemovalPreview> {
        self.post_json(
            "/v1/checkouts/removal-preview",
            &target,
            "Worktree removal preview",
        )
        .await
    }

    pub async fn remove_checkout(
        &self,
        request: crate::protocol::RemoveCheckoutRequest,
    ) -> Result<crate::protocol::RemoveCheckoutResult> {
        self.post_json("/v1/checkouts/remove", &request, "Worktree removal")
            .await
    }

    pub async fn prepare_checkout(
        &self,
        request: crate::protocol::PrepareCheckoutRequest,
    ) -> Result<crate::protocol::PrepareCheckoutResult> {
        self.post_json("/v1/checkouts/prepare", &request, "Worktree preparation")
            .await
    }

    pub async fn create_session(&self, request: CreateSessionRequest) -> Result<SessionSnapshot> {
        self.post_json("/v1/sessions", &request, "Session creation")
            .await
    }

    pub async fn admit_prompt(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
    ) -> Result<Prompt> {
        self.post_json(
            &session_path(session_id, "/prompts"),
            &request,
            "Prompt admission",
        )
        .await
    }

    /// Runs one Attachment request, `action` naming it, within the
    /// Attachment deadline. The deadline covers the whole request — its
    /// headers and all of its body — so a Server that takes it and then
    /// stalls fails it rather than leaving it pending for good.
    async fn within_attachment_deadline<T>(
        &self,
        action: &str,
        request: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let deadline = self.timings.attachment_fetch_timeout;
        tokio::time::timeout(deadline, request)
            .await
            .unwrap_or_else(|_| Err(anyhow!("{action} timed out after {deadline:?}")))
    }

    /// Uploads an image's PNG bytes as an Attachment on the Server this
    /// transport reaches, answering with what it was stored as. A refusal is
    /// the Server's own `SessionError`, whose message a client can show as it
    /// stands.
    pub async fn upload_attachment(&self, png: Vec<u8>) -> Result<AttachmentDescriptor> {
        self.within_attachment_deadline("Attachment upload", async {
            let request = http::Request::post(crate::protocol::ATTACHMENTS_PATH)
                .header(CONTENT_TYPE, "image/png")
                .body(Bytes::from(png))
                .context("build Attachment upload")?;
            let response = self.send(request, "Attachment upload").await?;
            decode_api_response(response, "Attachment upload").await
        })
        .await
    }

    /// Fetches a stored Attachment's bytes, with the type they were stored as,
    /// or a Picture's, which the same route hands over. A body past the
    /// 10 MiB a Picture may be is refused as it arrives, rather than read to
    /// its end: nothing the Server keeps is that large, so nothing that large
    /// is taken for either.
    pub async fn fetch_attachment(
        &self,
        attachment_id: &AttachmentId,
    ) -> Result<(String, Vec<u8>)> {
        self.within_attachment_deadline("Attachment fetch", self.read_attachment(attachment_id))
            .await
    }

    async fn read_attachment(&self, attachment_id: &AttachmentId) -> Result<(String, Vec<u8>)> {
        let response = self
            .send(
                bodiless(Method::GET, &attachment_path(attachment_id))?,
                "Attachment fetch",
            )
            .await?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Attachment fetch").await);
        }
        // The route hands over a Picture too, which may be larger than an
        // Attachment (ADR-0088).
        typed_bytes(
            response,
            crate::protocol::MAX_PICTURE_BYTES,
            "Attachment fetch",
            "the fetched Attachment is larger than a Picture may be",
        )
        .await
    }

    /// How the forge hosts of the Server this transport reaches stand,
    /// redacted as any reader may know them (ADR-0109).
    pub async fn forge_status(&self) -> Result<crate::protocol::ForgeStatus> {
        self.get_json(crate::protocol::FORGE_STATUS_PATH, "forge status")
            .await
    }

    /// The Issue Scopes the Server this transport reaches derives from its
    /// Workspaces, and the issue URLs its trackers recognise (ADR-0110).
    pub async fn issue_scopes(&self) -> Result<crate::protocol::IssueScopes> {
        self.get_json(crate::protocol::ISSUE_SCOPES_PATH, "issue scopes")
            .await
    }

    /// Search issues and pull requests for a composer token.
    pub async fn composer_references(
        &self,
        request: &crate::protocol::ReferenceSearchRequest,
    ) -> Result<crate::protocol::ReferenceSearchResults> {
        self.post_json(
            crate::protocol::COMPOSER_REFERENCES_PATH,
            request,
            "composer references",
        )
        .await
    }

    /// A page of issues across the Server's Issue Scopes.
    pub async fn list_issues(
        &self,
        request: &crate::protocol::IssueListRequest,
    ) -> Result<crate::protocol::IssueListing> {
        self.post_json(crate::protocol::ISSUE_LIST_PATH, request, "issue listing")
            .await
    }

    /// The issue a URL names, where the Server's trackers recognise it.
    pub async fn resolve_issue_url(&self, url: &str) -> Result<crate::protocol::ResolvedIssueUrl> {
        self.post_json(
            crate::protocol::ISSUE_RESOLVE_URL_PATH,
            &crate::protocol::IssueUrlRequest {
                url: url.to_owned(),
            },
            "issue URL",
        )
        .await
    }

    /// One issue whole.
    pub async fn issue_detail(
        &self,
        request: &crate::protocol::IssueDetailRequest,
    ) -> Result<crate::protocol::IssueDetail> {
        self.post_json(crate::protocol::ISSUE_DETAIL_PATH, request, "issue detail")
            .await
    }

    /// How several issues stand now.
    pub async fn issue_statuses(
        &self,
        request: &crate::protocol::IssueStatusesRequest,
    ) -> Result<crate::protocol::IssueStatuses> {
        self.post_json(
            crate::protocol::ISSUE_STATUSES_PATH,
            request,
            "issue statuses",
        )
        .await
    }

    /// How several pull requests stand now, each read or why it could not
    /// be, in order.
    pub async fn pull_request_statuses(
        &self,
        request: &crate::protocol::PullRequestStatusesRequest,
    ) -> Result<crate::protocol::PullRequestStatuses> {
        self.post_json(
            crate::protocol::PULL_REQUEST_STATUSES_PATH,
            request,
            "pull request statuses",
        )
        .await
    }

    /// An issue's comments before a cursor.
    pub async fn issue_comments(
        &self,
        request: &crate::protocol::IssueCommentsRequest,
    ) -> Result<crate::protocol::IssueCommentPage> {
        self.post_json(
            crate::protocol::ISSUE_COMMENTS_LIST_PATH,
            request,
            "issue comments",
        )
        .await
    }

    /// Whom an issue in a scope may be assigned to, and its labels.
    pub async fn issue_candidates(
        &self,
        request: &crate::protocol::IssueCandidatesRequest,
    ) -> Result<crate::protocol::IssueCandidates> {
        self.post_json(
            crate::protocol::ISSUE_CANDIDATES_PATH,
            request,
            "issue candidates",
        )
        .await
    }

    /// The templates a scope offers new issues.
    pub async fn issue_templates(
        &self,
        request: &crate::protocol::IssueTemplatesRequest,
    ) -> Result<crate::protocol::IssueTemplates> {
        self.post_json(
            crate::protocol::ISSUE_TEMPLATES_PATH,
            request,
            "issue templates",
        )
        .await
    }

    /// Files a new issue.
    pub async fn create_issue(
        &self,
        request: &crate::protocol::CreateIssueRequest,
    ) -> Result<crate::protocol::IssueDetail> {
        self.post_json(
            crate::protocol::ISSUE_CREATE_PATH,
            request,
            "issue creation",
        )
        .await
    }

    /// Changes an issue's title, body, labels or assignees.
    pub async fn update_issue(
        &self,
        request: &crate::protocol::UpdateIssueRequest,
    ) -> Result<crate::protocol::IssueDetail> {
        self.post_json(crate::protocol::ISSUE_UPDATE_PATH, request, "issue update")
            .await
    }

    /// Moves an issue to one of the states its detail offers.
    pub async fn set_issue_state(
        &self,
        request: &crate::protocol::SetIssueStateRequest,
    ) -> Result<crate::protocol::IssueDetail> {
        self.post_json(crate::protocol::ISSUE_STATE_PATH, request, "issue state")
            .await
    }

    /// Comments on an issue.
    pub async fn comment_on_issue(
        &self,
        request: &crate::protocol::CommentOnIssueRequest,
    ) -> Result<crate::protocol::IssueComment> {
        self.post_json(
            crate::protocol::ISSUE_COMMENTS_PATH,
            request,
            "issue comment",
        )
        .await
    }

    /// Adds or takes away a reaction on an issue or one of its comments.
    pub async fn react_to_issue(
        &self,
        request: &crate::protocol::IssueReactionRequest,
    ) -> Result<crate::protocol::IssueReactions> {
        self.post_json(
            crate::protocol::ISSUE_REACTIONS_PATH,
            request,
            "issue reaction",
        )
        .await
    }

    /// Which of the Server's Sessions link each of several issues.
    pub async fn issue_linked_sessions(
        &self,
        request: &crate::protocol::IssueLinkedSessionsRequest,
    ) -> Result<crate::protocol::IssueLinkedSessions> {
        self.post_json(
            crate::protocol::ISSUE_LINKED_SESSIONS_PATH,
            request,
            "issue linked sessions",
        )
        .await
    }

    /// Links an issue to a top-level Session, answering its links after.
    pub async fn link_session_issue(
        &self,
        session_id: SessionId,
        request: &crate::protocol::LinkSessionIssueRequest,
    ) -> Result<crate::protocol::SessionIssueLinks> {
        self.post_json(&session_path(session_id, "/issues"), request, "issue link")
            .await
    }

    /// Takes an issue's link from a Session, answering its links after.
    pub async fn unlink_session_issue(
        &self,
        session_id: SessionId,
        request: &crate::protocol::UnlinkSessionIssueRequest,
    ) -> Result<crate::protocol::SessionIssueLinks> {
        let response = self
            .send(
                json(
                    Method::DELETE,
                    &session_path(session_id, "/issues"),
                    request,
                )?,
                "issue unlink command",
            )
            .await?;
        decode_api_response(response, "issue unlink").await
    }

    /// How the branch a directory's Worktree has checked out stands, and what
    /// is changed there.
    pub async fn working_tree_status(
        &self,
        request: &crate::protocol::WorkingTreeStatusRequest,
    ) -> Result<crate::protocol::WorkingTreeStatus> {
        self.post_json(
            crate::protocol::GIT_WORKING_TREE_STATUS_PATH,
            request,
            "working tree status",
        )
        .await
    }

    /// Which pull request a branch has.
    pub async fn branch_pull_request_status(
        &self,
        request: &crate::protocol::BranchPullRequestStatusRequest,
    ) -> Result<crate::protocol::BranchPullRequestStatus> {
        self.post_json(
            crate::protocol::GIT_BRANCH_PR_STATUS_PATH,
            request,
            "branch pull request status",
        )
        .await
    }

    /// The pull request a person wrote of.
    pub async fn resolve_pull_request(
        &self,
        request: &crate::protocol::ResolvePullRequestRequest,
    ) -> Result<crate::protocol::ResolvedPullRequest> {
        self.post_json(
            crate::protocol::GIT_RESOLVE_PR_PATH,
            request,
            "pull request",
        )
        .await
    }

    /// Checks a pull request out to work on.
    pub async fn check_out_pull_request(
        &self,
        request: &crate::protocol::CheckoutPullRequestRequest,
    ) -> Result<crate::protocol::PullRequestCheckout> {
        self.post_json(
            crate::protocol::GIT_CHECKOUT_PR_PATH,
            request,
            "pull request checkout",
        )
        .await
    }

    /// Writes a commit message for what a Worktree has changed.
    pub async fn generate_commit_message(
        &self,
        request: &crate::protocol::GenerateCommitMessageRequest,
    ) -> Result<crate::protocol::GeneratedCommitMessage> {
        self.post_json(
            crate::protocol::GIT_GENERATE_COMMIT_MESSAGE_PATH,
            request,
            "commit message",
        )
        .await
    }

    /// Writes a pull request's title and description.
    pub async fn generate_pull_request_draft(
        &self,
        request: &crate::protocol::GeneratePullRequestDraftRequest,
    ) -> Result<crate::protocol::GeneratedPullRequestDraft> {
        self.post_json(
            crate::protocol::GIT_GENERATE_PR_DRAFT_PATH,
            request,
            "pull request draft",
        )
        .await
    }

    /// Begins a stacked git action, answering which it is once its Server has
    /// found nothing against it.
    pub async fn begin_git_action(
        &self,
        request: &crate::protocol::StackedGitActionRequest,
    ) -> Result<crate::protocol::GitActionId> {
        self.post_json::<crate::protocol::StackedGitActionStarted>(
            crate::protocol::GIT_STACKED_ACTIONS_PATH,
            request,
            "git action",
        )
        .await
        .map(|started| started.action_id)
    }

    /// Follows a stacked git action from its first event to its last, taken up
    /// again past the last one heard whenever the stream is lost.
    pub fn follow_git_action(
        &self,
        action_id: crate::protocol::GitActionId,
    ) -> crate::GitActionSubscription {
        crate::GitActionSubscription::open(
            self.transport.clone(),
            action_id,
            self.timings.initial_recovery_backoff,
            self.timings.max_recovery_backoff,
        )
    }

    /// Asks a stacked git action to stop. What it did already stands.
    pub async fn cancel_git_action(&self, action_id: crate::protocol::GitActionId) -> Result<()> {
        let path = crate::protocol::git_stacked_action_cancel_path(action_id);
        let response = self
            .send(
                bodiless(Method::POST, &path)?,
                "git action cancellation command",
            )
            .await?;
        decode_empty_api_response(response, "git action cancellation").await
    }

    /// Links a pull request to a top-level Session, answering its links after.
    pub async fn link_pull_request(
        &self,
        session_id: SessionId,
        request: &crate::protocol::LinkPullRequestRequest,
    ) -> Result<crate::protocol::SessionPullRequestLinks> {
        self.post_json(
            &session_path(session_id, "/pull-requests"),
            request,
            "pull request link",
        )
        .await
    }

    /// Takes a pull request's link from a Session, its Watch with it,
    /// answering its links after.
    pub async fn unlink_pull_request(
        &self,
        session_id: SessionId,
        request: &crate::protocol::UnlinkPullRequestRequest,
    ) -> Result<crate::protocol::SessionPullRequestLinks> {
        let path = session_path(session_id, "/pull-requests");
        let response = self
            .send(
                json(Method::DELETE, &path, request)?,
                "pull request unlink command",
            )
            .await?;
        decode_api_response(response, "pull request unlink").await
    }

    /// Has a top-level Session watch a pull request, or changes until when it
    /// does, answering its links after.
    pub async fn watch_pull_request(
        &self,
        session_id: SessionId,
        request: &crate::protocol::WatchPullRequestRequest,
    ) -> Result<crate::protocol::WatchPullRequestAnswer> {
        let path = session_path(session_id, "/pull-requests/watch");
        let response = self
            .send(
                json(Method::PUT, &path, request)?,
                "pull request watch command",
            )
            .await?;
        decode_api_response(response, "pull request watch").await
    }

    /// Has a Session watch a pull request no more, answering its links after.
    pub async fn unwatch_pull_request(
        &self,
        session_id: SessionId,
        request: &crate::protocol::UnwatchPullRequestRequest,
    ) -> Result<crate::protocol::SessionPullRequestLinks> {
        let path = session_path(session_id, "/pull-requests/watch");
        let response = self
            .send(
                json(Method::DELETE, &path, request)?,
                "pull request unwatch command",
            )
            .await?;
        decode_api_response(response, "pull request unwatch").await
    }

    /// The watches this session's server still runs, including quiet ones.
    pub async fn session_watches(
        &self,
        session_id: SessionId,
    ) -> Result<crate::protocol::SessionWatches> {
        self.get_json(&session_path(session_id, "/watches"), "session watches")
            .await
    }

    /// Watch a specific workflow run without linking a pull request.
    pub async fn watch_workflow_run(
        &self,
        session_id: SessionId,
        request: &crate::protocol::WatchWorkflowRunRequest,
    ) -> Result<crate::protocol::SessionWatches> {
        let path = session_path(session_id, "/watches");
        let response = self
            .send(
                json(Method::PUT, &path, request)?,
                "workflow run watch command",
            )
            .await?;
        decode_api_response(response, "workflow run watch").await
    }

    /// Stop an individual watch, leaving the run or pull request alone.
    pub async fn stop_server_watch(
        &self,
        session_id: SessionId,
        request: &crate::protocol::StopServerWatchRequest,
    ) -> Result<crate::protocol::SessionWatches> {
        let path = session_path(session_id, "/watches");
        let response = self
            .send(json(Method::DELETE, &path, request)?, "stop watch command")
            .await?;
        decode_api_response(response, "stop watch").await
    }

    /// The Saved Views the Server keeps.
    pub async fn saved_views(&self) -> Result<crate::protocol::IssueSavedViews> {
        self.get_json(crate::protocol::ISSUE_SAVED_VIEWS_PATH, "saved views")
            .await
    }

    /// Keeps a new Saved View on the Server.
    pub async fn add_saved_view(
        &self,
        input: &crate::protocol::IssueSavedViewInput,
    ) -> Result<crate::protocol::IssueSavedView> {
        self.post_json(crate::protocol::ISSUE_SAVED_VIEWS_PATH, input, "saved view")
            .await
    }

    /// Replaces a Saved View the Server keeps.
    pub async fn replace_saved_view(
        &self,
        view_id: &str,
        input: &crate::protocol::IssueSavedViewInput,
    ) -> Result<crate::protocol::IssueSavedView> {
        let response = self
            .send(
                json(Method::PUT, &saved_view_path(view_id), input)?,
                "saved view command",
            )
            .await?;
        decode_api_response(response, "saved view").await
    }

    /// Removes a Saved View the Server keeps.
    pub async fn remove_saved_view(&self, view_id: &str) -> Result<()> {
        let response = self
            .send(
                bodiless(Method::DELETE, &saved_view_path(view_id))?,
                "saved view removal",
            )
            .await?;
        decode_empty_api_response(response, "saved view removal").await
    }

    /// An image a forge serves, fetched by the Server this transport reaches
    /// with its own credentials: its type, as its own bytes say, and its
    /// bytes.
    pub async fn forge_media(
        &self,
        query: &crate::protocol::ForgeMediaQuery,
    ) -> Result<(String, Vec<u8>)> {
        let path = with_query(crate::protocol::FORGE_MEDIA_PATH, query)?;
        let response = self
            .send(bodiless(Method::GET, &path)?, "forge image fetch")
            .await?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "forge image fetch").await);
        }
        typed_bytes(
            response,
            crate::protocol::FORGE_MEDIA_BYTES,
            "forge image fetch",
            "the forge image is larger than one may be",
        )
        .await
    }

    /// Whether the Server stores an Attachment under `attachment_id`, asked
    /// with a `HEAD` of its fetch route so none of its bytes are sent. Only a
    /// Not Found whose code header says `attachment_not_found` means it is
    /// not stored there: any other refusal, a Remote this Server no longer
    /// knows among them, is an error, so the Attachment is not taken for gone.
    pub async fn attachment_exists(&self, attachment_id: &AttachmentId) -> Result<bool> {
        let response = self
            .within_attachment_deadline(
                "Attachment check",
                self.send(
                    bodiless(Method::HEAD, &attachment_path(attachment_id))?,
                    "Attachment check",
                ),
            )
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(true);
        }
        let code = response
            .headers()
            .get(SESSION_ERROR_CODE_HEADER)
            .and_then(|code| code.to_str().ok())
            .unwrap_or("none");
        if status == http::StatusCode::NOT_FOUND
            && code == SessionErrorCode::AttachmentNotFound.wire_name()
        {
            return Ok(false);
        }
        Err(anyhow!(
            "Attachment check failed with HTTP {status} (error code {code})"
        ))
    }

    pub async fn update_agent_selection(
        &self,
        session_id: SessionId,
        request: UpdateAgentSelectionRequest,
    ) -> Result<AgentSelection> {
        self.post_json(
            &session_path(session_id, "/agent-selection"),
            &request,
            "Agent Selection update",
        )
        .await
    }

    pub async fn update_approval_posture(
        &self,
        session_id: SessionId,
        request: UpdateApprovalPostureRequest,
    ) -> Result<SessionApprovalPosture> {
        self.post_json(
            &session_path(session_id, "/approval-posture"),
            &request,
            "Approval Posture update",
        )
        .await
    }

    pub async fn confirm_landing_agent_selection(
        &self,
        selection: AgentSelection,
    ) -> Result<AgentSelection> {
        let response = self
            .send(
                json(Method::PUT, "/v1/landing-agent-selection", &selection)?,
                "landing Agent Selection update command",
            )
            .await?;
        decode_api_response(response, "Landing Agent Selection update").await
    }

    pub async fn promote_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.post_without_body(
            &session_path(
                session_id,
                &format!("/prompts/{}/promote", segment(prompt_id)),
            ),
            "Prompt promotion",
        )
        .await
    }

    pub async fn cancel_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.post_without_body(
            &session_path(
                session_id,
                &format!("/prompts/{}/cancel", segment(prompt_id)),
            ),
            "Prompt cancellation",
        )
        .await
    }

    pub async fn submit_questionnaire(
        &self,
        session_id: SessionId,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    ) -> Result<()> {
        self.post_json_answering_nothing(
            &session_path(session_id, &format!("/questionnaires/{}", segment(id))),
            &submission,
            "Questionnaire submission",
        )
        .await
    }

    pub async fn submit_decision(
        &self,
        session_id: SessionId,
        id: crate::protocol::ApprovalId,
        decision: crate::protocol::Decision,
    ) -> Result<()> {
        self.post_json_answering_nothing(
            &session_path(session_id, &format!("/approvals/{}/decision", segment(id))),
            &decision,
            "Approval Decision",
        )
        .await
    }

    pub async fn interrupt_session(&self, session_id: SessionId) -> Result<()> {
        self.interrupt_session_reporting_outcome(session_id)
            .await
            .map(|_| ())
    }

    pub async fn compact_session(
        &self,
        session_id: SessionId,
        request: crate::protocol::CompactSessionRequest,
    ) -> Result<()> {
        self.post_json_answering_nothing(
            &session_path(session_id, "/compact"),
            &request,
            "Session compaction",
        )
        .await
    }

    /// Interrupts the Session and reports what the interrupt did, so a client
    /// that withdrew an undelivered Prompt can return its text to the composer
    /// it was submitted from (ADR 0024). Stopping work answers with no body at
    /// all, which is [`InterruptOutcome::StoppedWork`].
    pub async fn interrupt_session_reporting_outcome(
        &self,
        session_id: SessionId,
    ) -> Result<InterruptOutcome> {
        let response = self
            .send(
                bodiless(Method::POST, &session_path(session_id, "/interrupt"))?,
                "Session interruption command",
            )
            .await?;
        if !response.status().is_success() {
            return Err(decode_api_error(response, "Session interruption").await);
        }
        let body = read_body(response)
            .await
            .context("read Session interruption outcome")?;
        if body.is_empty() {
            return Ok(InterruptOutcome::StoppedWork);
        }
        serde_json::from_slice(&body).context("decode Session interruption outcome")
    }

    pub async fn read_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
        self.get_json(&session_path(session_id, ""), "Session read")
            .await
    }

    pub async fn context_breakdown(
        &self,
        session_id: SessionId,
    ) -> Result<crate::protocol::ContextBreakdown> {
        self.get_json(&session_path(session_id, "/context"), "Context Breakdown")
            .await
    }

    /// The diffs the Session's File Change `activity_id` keeps (ADR-0085).
    /// A Server from before it kept any knows no such route, and is read as
    /// keeping none, as a File Change recorded before then is.
    pub async fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: crate::protocol::ActivityId,
    ) -> Result<crate::protocol::FileChangeDiffs> {
        let path = crate::protocol::file_change_diffs_path(session_id, activity_id);
        match self.get_json(&path, "File Change diffs").await {
            Err(error)
                if error
                    .downcast_ref::<SessionError>()
                    .is_some_and(|refusal| refusal.code == SessionErrorCode::ServerTooOld) =>
            {
                Ok(crate::protocol::FileChangeDiffs::default())
            }
            answered => answered,
        }
    }

    /// Lightweight metadata for one published visual owned by `session_id`
    /// (without raw HTML or still PNG bytes), bounded to
    /// [`crate::protocol::MAX_PUBLISHED_VISUAL_BYTES`].
    pub async fn fetch_visual_summary(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<crate::protocol::PublishedVisualSummary> {
        let path = crate::protocol::session_visual_path(session_id, visual_id);
        self.within_attachment_deadline("Published visual summary", async move {
            let response = self
                .send(bodiless(Method::GET, &path)?, "Published visual summary")
                .await?;
            if !response.status().is_success() {
                return Err(decode_api_error(response, "Published visual summary").await);
            }
            let body = read_body_bounded(
                response,
                crate::protocol::MAX_PUBLISHED_VISUAL_BYTES,
                "Published visual summary",
                "the fetched visual summary exceeds the published visual size limit",
            )
            .await?;
            serde_json::from_slice(&body).context("decode Published visual summary response")
        })
        .await
    }

    /// Fetches the captured still preview bytes for one published visual owned
    /// by `session_id`, bounded to [`crate::protocol::MAX_PUBLISHED_VISUAL_BYTES`].
    pub async fn fetch_visual_still(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        let path = crate::protocol::session_visual_still_path(session_id, visual_id);
        self.within_attachment_deadline("Published visual still fetch", async move {
            let response = self
                .send(
                    bodiless(Method::GET, &path)?,
                    "Published visual still fetch",
                )
                .await?;
            if !response.status().is_success() {
                return Err(decode_api_error(response, "Published visual still fetch").await);
            }
            typed_bytes(
                response,
                crate::protocol::MAX_PUBLISHED_VISUAL_BYTES,
                "Published visual still fetch",
                "the fetched visual still exceeds the published visual size limit",
            )
            .await
        })
        .await
    }

    /// Fetches the immutable authored HTML document bytes for one published
    /// visual owned by `session_id`, bounded to
    /// [`crate::protocol::MAX_PUBLISHED_VISUAL_BYTES`].
    pub async fn fetch_visual_document(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        let path = crate::protocol::session_visual_document_path(session_id, visual_id);
        self.within_attachment_deadline("Published visual document fetch", async move {
            let response = self
                .send(
                    bodiless(Method::GET, &path)?,
                    "Published visual document fetch",
                )
                .await?;
            if !response.status().is_success() {
                return Err(decode_api_error(response, "Published visual document fetch").await);
            }
            typed_bytes(
                response,
                crate::protocol::MAX_PUBLISHED_VISUAL_BYTES,
                "Published visual document fetch",
                "the fetched visual document exceeds the published visual size limit",
            )
            .await
        })
        .await
    }

    /// Fetches one captured asset bound to `(session_id, visual_id)` under
    /// `content_hash`, bounded to [`crate::protocol::MAX_PUBLISHED_VISUAL_BYTES`].
    pub async fn fetch_visual_asset(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
        content_hash: &str,
    ) -> Result<(String, Vec<u8>)> {
        let encoded_hash = segment(content_hash);
        let path = crate::protocol::session_visual_asset_path(session_id, visual_id, &encoded_hash);
        self.within_attachment_deadline("Published visual asset fetch", async move {
            let response = self
                .send(
                    bodiless(Method::GET, &path)?,
                    "Published visual asset fetch",
                )
                .await?;
            if !response.status().is_success() {
                return Err(decode_api_error(response, "Published visual asset fetch").await);
            }
            typed_bytes(
                response,
                crate::protocol::MAX_PUBLISHED_VISUAL_BYTES,
                "Published visual asset fetch",
                "the fetched visual asset exceeds the published visual size limit",
            )
            .await
        })
        .await
    }

    /// Fetches a single self-contained offline standalone HTML export for one
    /// published visual owned by `session_id`, bounded to
    /// [`crate::protocol::MAX_EXPORTED_VISUAL_HTML_BYTES`].
    pub async fn fetch_visual_export(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        let path = crate::protocol::session_visual_export_path(session_id, visual_id);
        self.within_attachment_deadline("Published visual HTML export fetch", async move {
            let response = self
                .send(
                    bodiless(Method::GET, &path)?,
                    "Published visual HTML export fetch",
                )
                .await?;
            if !response.status().is_success() {
                return Err(decode_api_error(response, "Published visual HTML export fetch").await);
            }
            typed_bytes(
                response,
                crate::protocol::MAX_EXPORTED_VISUAL_HTML_BYTES,
                "Published visual HTML export fetch",
                "the fetched standalone HTML export exceeds the visual export size limit",
            )
            .await
        })
        .await
    }

    pub async fn delete_session(&self, session_id: SessionId) -> Result<()> {
        let response = self
            .send(
                bodiless(Method::DELETE, &session_path(session_id, ""))?,
                "Session deletion",
            )
            .await?;
        decode_empty_api_response(response, "Session deletion").await
    }

    /// Sets a Session aside as done for now, or brings it back. Which of the
    /// two is stated rather than toggled, so a client acting on a listing that
    /// has moved on cannot flip a Session it meant to leave alone.
    pub async fn settle_session(
        &self,
        session_id: SessionId,
        settled: bool,
    ) -> Result<SessionSummary> {
        self.post_json(
            &session_path(session_id, "/settlement"),
            &SettleSessionRequest { settled },
            "Session settlement",
        )
        .await
    }

    /// Sets a Session's Icon to a user's own choice from the Icon Catalog by
    /// name, on the Server this transport reaches: the Session's Origin,
    /// wherever a caller turned it toward that.
    pub async fn set_session_icon(
        &self,
        session_id: SessionId,
        icon: &str,
    ) -> Result<SessionSummary> {
        self.post_json(
            &session_path(session_id, "/icon"),
            &SetSessionIconRequest {
                icon: icon.to_owned(),
            },
            "Session Icon",
        )
        .await
    }

    /// Renames a Session to a Title the user wrote, on its Origin.
    pub async fn set_session_title(
        &self,
        session_id: SessionId,
        title: &str,
    ) -> Result<SessionSummary> {
        self.post_json(
            &session_path(session_id, "/title"),
            &SetSessionTitleRequest {
                title: title.to_owned(),
            },
            "Session Title",
        )
        .await
    }

    /// Moves a Session to another directory of its Origin, which reads the
    /// destination against its own directories.
    pub async fn move_session(
        &self,
        session_id: SessionId,
        request: &MoveSessionRequest,
    ) -> Result<MoveOutcome> {
        self.post_json(&session_path(session_id, "/move"), request, "Session Move")
            .await
    }

    /// Asks the Session's Origin whether it would derive a Title proposal
    /// for it, as the derivation Setting in force there decides.
    pub async fn session_title_proposal_offered(&self, session_id: SessionId) -> Result<bool> {
        self.get_json::<SessionTitleProposalOffer>(
            &session_path(session_id, "/title/proposal"),
            "Title proposal offer",
        )
        .await
        .map(|offer| offer.offered)
    }

    /// Asks the Session's Origin to derive a Title proposal from its Prompts
    /// so far. Dropping the future abandons the request, and the Errand
    /// behind it with it.
    pub async fn propose_session_title(&self, session_id: SessionId) -> Result<String> {
        self.post_without_body::<SessionTitleProposal>(
            &session_path(session_id, "/title/proposal"),
            "Title proposal",
        )
        .await
        .map(|proposal| proposal.title)
    }

    /// Sets a Workspace's Icon to a user's own choice from the Icon Catalog by
    /// name, on the Server this transport reaches: the Workspace's Origin,
    /// wherever a caller turned it toward that. The Workspace's identity
    /// travels in the request body rather than a path segment, since a
    /// `WorkspaceId`'s inner string may itself contain path characters.
    pub async fn set_workspace_icon(&self, workspace_id: &WorkspaceId, icon: &str) -> Result<()> {
        self.post_json_answering_nothing(
            "/v1/workspaces/icon",
            &SetWorkspaceIconRequest {
                workspace_id: workspace_id.clone(),
                icon: icon.to_owned(),
            },
            "Workspace Icon",
        )
        .await
    }

    /// Sets a Workspace's Description, or clears it where the text is blank,
    /// on the Workspace's Origin, exactly as [`Self::set_workspace_icon`]
    /// sets its Icon.
    pub async fn set_workspace_description(
        &self,
        workspace_id: &WorkspaceId,
        path: Option<&Path>,
        description: &str,
    ) -> Result<()> {
        self.post_json_answering_nothing(
            "/v1/workspaces/description",
            &SetWorkspaceDescriptionRequest {
                workspace_id: workspace_id.clone(),
                path: path.map(Path::to_path_buf),
                description: description.to_owned(),
            },
            "Workspace Description",
        )
        .await
    }

    /// Reports that this Client has the Session open in its main view.
    pub async fn view_session(
        &self,
        session_id: SessionId,
        request: ViewSessionRequest,
    ) -> Result<SessionSummary> {
        self.post_json(
            &session_path(session_id, "/viewed"),
            &request,
            "Session viewed",
        )
        .await
    }

    pub async fn list_workspace_sessions(
        &self,
        workspace: Option<&WorkspaceId>,
    ) -> Result<Vec<SessionListItem>> {
        let path = match workspace {
            Some(workspace) => with_query("/v1/sessions", &[("workspace_id", &workspace.0)])?,
            None => "/v1/sessions".to_owned(),
        };
        self.get_json::<SessionListing>(&path, "Session listing")
            .await
            .map(|listing| listing.0)
    }

    pub async fn list_sessions(&self, workspace: Option<&Path>) -> Result<Vec<SessionListItem>> {
        let path = match workspace {
            Some(workspace) => with_query("/v1/sessions", &[("workspace", workspace)])?,
            None => "/v1/sessions".to_owned(),
        };
        self.get_json::<SessionListing>(&path, "Session listing")
            .await
            .map(|listing| listing.0)
    }

    pub async fn list_workspaces(&self) -> Result<WorkspaceListing> {
        self.get_json("/v1/workspaces", "Workspace listing").await
    }

    /// Sends `request` over the transport, a failure to reach the Server at
    /// all said to be one of sending `operation`.
    async fn send(
        &self,
        request: http::Request<Bytes>,
        operation: &str,
    ) -> Result<TransportResponse> {
        self.transport
            .send(request)
            .await
            .map_err(|failure| unanswered(failure).context(format!("send {operation}")))
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str, operation: &str) -> Result<T> {
        let response = self.send(bodiless(Method::GET, path)?, operation).await?;
        decode_api_response(response, operation).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &(impl Serialize + ?Sized),
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(
                json(Method::POST, path, body)?,
                &format!("{operation} command"),
            )
            .await?;
        decode_api_response(response, operation).await
    }

    async fn post_json_answering_nothing(
        &self,
        path: &str,
        body: &(impl Serialize + ?Sized),
        operation: &str,
    ) -> Result<()> {
        let response = self
            .send(json(Method::POST, path, body)?, operation)
            .await?;
        decode_empty_api_response(response, operation).await
    }

    async fn post_without_body<T: DeserializeOwned>(
        &self,
        path: &str,
        operation: &str,
    ) -> Result<T> {
        let response = self
            .send(
                bodiless(Method::POST, path)?,
                &format!("{operation} command"),
            )
            .await?;
        decode_api_response(response, operation).await
    }
}

/// A failure the transport answers in a Server's place: no Server was
/// reached to answer at all, so nothing refused the command. It is no
/// [`SessionError`], so a caller telling a Server's refusal from a failure
/// to ask finds none here, as it found none where loopback was asked
/// directly. Its message carries the cause the transport gave.
#[derive(Debug)]
pub struct NotReached(SessionError);

impl std::fmt::Display for NotReached {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0.message)
    }
}

impl std::error::Error for NotReached {}

/// A fetched response exceeded the client's byte bound for its kind and was
/// aborted before reading further.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PayloadTooLarge {
    pub limit: usize,
    pub message: String,
}

impl std::fmt::Display for PayloadTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PayloadTooLarge {}

/// A transport's `failure` as a command's error: one it answered in a
/// Server's place is [`NotReached`], and any other is the refusal it says,
/// as a Pairing's, answered for a Remote, is today through the proxy.
fn unanswered(failure: SessionError) -> anyhow::Error {
    match failure.code {
        SessionErrorCode::ServerUnreachable | SessionErrorCode::ServerReplaced => {
            anyhow::Error::new(NotReached(failure))
        }
        _ => anyhow::Error::new(failure),
    }
}

/// What a path segment holds, every byte but the unreserved encoded, so an
/// id spells one segment whatever it holds.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn segment(value: impl Display) -> String {
    utf8_percent_encode(&value.to_string(), SEGMENT).to_string()
}

/// The path of `rest` beneath the Session `session_id`'s own route.
fn session_path(session_id: SessionId, rest: &str) -> String {
    format!("/v1/sessions/{}{rest}", segment(session_id))
}

fn attachment_path(attachment_id: &AttachmentId) -> String {
    format!("/v1/attachments/{}", segment(attachment_id))
}

/// `path` with `query` encoded as its query string.
fn with_query(path: &str, query: &impl Serialize) -> Result<String> {
    let query = serde_urlencoded::to_string(query).context("encode the request's query")?;
    Ok(if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    })
}

/// A request to `path` carrying nothing, refused where `path` is no
/// request URI at all: one too long to be, say, as a path a reader pasted
/// into a query can make it.
fn bodiless(method: Method, path: &str) -> Result<http::Request<Bytes>> {
    http::Request::builder()
        .method(method)
        .uri(path)
        .body(Bytes::new())
        .context("build the request")
}

/// The route of the Saved View `view_id`, its id escaped as a path segment.
fn saved_view_path(view_id: &str) -> String {
    format!(
        "{}/{}",
        crate::protocol::ISSUE_SAVED_VIEWS_PATH,
        segment(view_id)
    )
}

/// A request to `path` carrying `body` as JSON.
fn json(
    method: Method,
    path: &str,
    body: &(impl Serialize + ?Sized),
) -> Result<http::Request<Bytes>> {
    let body = serde_json::to_vec(body).context("encode the request's body")?;
    http::Request::builder()
        .method(method)
        .uri(path)
        .header(CONTENT_TYPE, "application/json")
        .body(Bytes::from(body))
        .context("build the request")
}

/// The length an answer says its body is, where it says.
fn content_length(response: &TransportResponse) -> Option<u64> {
    use http_body::Body as _;

    response
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse().ok())
        .or_else(|| response.body().size_hint().exact())
}

async fn read_body(response: TransportResponse) -> Result<Bytes> {
    Ok(response
        .into_body()
        .collect()
        .await
        .map_err(|error| anyhow!(error))?
        .to_bytes())
}

async fn read_body_bounded(
    response: TransportResponse,
    limit: usize,
    operation: &str,
    too_large: &str,
) -> Result<Vec<u8>> {
    if content_length(&response).is_some_and(|length| length > limit as u64) {
        return Err(anyhow::Error::new(PayloadTooLarge {
            limit,
            message: too_large.to_owned(),
        }));
    }
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame
            .map_err(|error| anyhow!(error))
            .with_context(|| format!("read what {operation} answered"))?;
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        if bytes.len() + chunk.len() > limit {
            return Err(anyhow::Error::new(PayloadTooLarge {
                limit,
                message: too_large.to_owned(),
            }));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The type `response` says its body is, and the body, refused as it arrives
/// once past `limit` bytes rather than read to its end: what `operation`
/// reads, and `too_large` says it is when it is.
async fn typed_bytes(
    response: TransportResponse,
    limit: usize,
    operation: &str,
    too_large: &str,
) -> Result<(String, Vec<u8>)> {
    let mime_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| anyhow!("{operation} answered without a content type"))?
        .to_owned();
    let bytes = read_body_bounded(response, limit, operation, too_large).await?;
    Ok((mime_type, bytes))
}

/// What a command was answered: the JSON of a `T`, or the Server's refusal.
pub async fn decode_api_response<T: DeserializeOwned>(
    response: TransportResponse,
    operation: &str,
) -> Result<T> {
    if !response.status().is_success() {
        return Err(decode_api_error(response, operation).await);
    }
    let body = read_body(response)
        .await
        .with_context(|| format!("decode {operation} response"))?;
    serde_json::from_slice(&body).with_context(|| format!("decode {operation} response"))
}

/// Whether a command answering nothing was taken, or the Server's refusal.
pub async fn decode_empty_api_response(response: TransportResponse, operation: &str) -> Result<()> {
    if response.status().is_success() {
        return Ok(());
    }
    Err(decode_api_error(response, operation).await)
}

/// The Server's refusal of `operation`, as the `SessionError` it sent where
/// it sent one, and as that Server being too old for it where it answered a
/// not-found saying nothing.
pub async fn decode_api_error(response: TransportResponse, operation: &str) -> anyhow::Error {
    let status = response.status();
    let error = read_body(response)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<SessionError>(&body).ok());
    match error {
        Some(error) => anyhow!(error),
        None if status == http::StatusCode::NOT_FOUND => {
            anyhow!(crate::remote_connection::too_old_for_this())
        }
        None => anyhow!("{operation} failed with HTTP {status}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use futures_util::StreamExt;

    use super::*;
    use crate::{
        protocol::{ListDirectoryRequest, MAX_PICTURE_BYTES},
        testing::{Answering, Recorder, streamed},
        transport::{ResponseBody, full_body},
    };

    fn timings() -> SessionCommandTimings {
        SessionCommandTimings {
            initial_recovery_backoff: Duration::from_millis(1),
            max_recovery_backoff: Duration::from_millis(1),
            attachment_fetch_timeout: Duration::from_secs(5),
            session_silence_timeout: DEFAULT_SESSION_SILENCE_TIMEOUT,
        }
    }

    /// An id or a path a command carries spells one segment of its route, or
    /// one value of its query, whatever it holds.
    #[tokio::test]
    async fn what_a_command_carries_is_encoded_whole() {
        let recorder = Recorder::new();
        let commands = SessionCommands::new(recorder.clone(), timings());

        let _ = commands
            .fetch_attachment(&AttachmentId::new("a/b?c#d"))
            .await;
        let _ = commands
            .list_sessions(Some(Path::new("work tree/a&b=c")))
            .await;
        let _ = commands
            .forge_media(&crate::protocol::ForgeMediaQuery {
                url: "https://github.com/a b?c=d&e".to_owned(),
                repo: Some("o/r".to_owned()),
            })
            .await;

        let asked: Vec<_> = recorder
            .take()
            .into_iter()
            .map(|(method, uri)| format!("{method} {uri}"))
            .collect();
        assert_eq!(
            asked,
            [
                "GET /v1/attachments/a%2Fb%3Fc%23d",
                "GET /v1/sessions?workspace=work+tree%2Fa%26b%3Dc",
                "GET /v1/forge/media?url=https%3A%2F%2Fgithub.com%2Fa+b%3Fc%3Dd%26e&repo=o%2Fr",
            ]
        );
    }

    /// A path too long for any request URI — one a reader pasted into the
    /// Directory Browser, say — fails the listing rather than its task, and
    /// nothing is sent.
    #[tokio::test]
    async fn a_listing_too_long_to_ask_is_refused_rather_than_sent() {
        let recorder = Recorder::new();
        let commands = SessionCommands::new(recorder.clone(), timings());

        let error = commands
            .list_directory(ListDirectoryRequest {
                path: PathBuf::from("a".repeat(70_000)),
                base: None,
            })
            .await
            .expect_err("no request URI holds a query that long");

        assert!(
            format!("{error:#}").starts_with("build the request"),
            "{error:#}"
        );
        assert!(recorder.take().is_empty(), "nothing is sent");
    }

    /// Commands over `transport`, whose Attachment requests are failed at
    /// `deadline`.
    fn commands_within(transport: Arc<dyn Transport>, deadline: Duration) -> SessionCommands {
        SessionCommands::new(
            transport,
            SessionCommandTimings {
                attachment_fetch_timeout: deadline,
                ..timings()
            },
        )
    }

    /// An answer of `body`, a PNG's worth of bytes.
    fn png(body: ResponseBody) -> Result<TransportResponse, SessionError> {
        let mut response = http::Response::new(body);
        response
            .headers_mut()
            .insert(CONTENT_TYPE, http::HeaderValue::from_static("image/png"));
        Ok(response)
    }

    /// The id a request for one Attachment names.
    fn attachment_named(request: &http::Request<Bytes>) -> String {
        request
            .uri()
            .path()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    /// Awaits `request`, which must end by itself: a guard long past any
    /// deadline a test sets fails the test rather than letting it hang.
    async fn ends_by_itself<T>(request: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .expect("the request ends at its own deadline")
    }

    /// The deadline a stalled request is failed at.
    const DEADLINE: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn a_fetch_the_server_stalls_fails_at_its_deadline() {
        // Stalls where the id says: `headers` before sending any, and `body`
        // after its first chunk.
        let commands = commands_within(
            Answering::new(|request| async move {
                if attachment_named(&request) == "headers" {
                    std::future::pending::<()>().await;
                }
                let first = futures_util::stream::once(async { Bytes::from(vec![0_u8; 1024]) });
                png(streamed(first.chain(futures_util::stream::pending())))
            }),
            DEADLINE,
        );

        for id in ["headers", "body"] {
            let refused = ends_by_itself(commands.fetch_attachment(&AttachmentId::new(id)))
                .await
                .expect_err("a stalled fetch fails");
            assert!(
                refused
                    .to_string()
                    .contains("Attachment fetch timed out after 50ms"),
                "{id}: {refused:#}"
            );
        }
    }

    #[tokio::test]
    async fn a_fetch_finished_within_its_deadline_is_taken() {
        // Its body comes in three chunks a few milliseconds apart.
        let commands = commands_within(
            Answering::new(|_| async {
                let chunks = futures_util::stream::iter(0..3).then(|_| async {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Bytes::from(vec![0_u8; 1024])
                });
                png(streamed(chunks))
            }),
            Duration::from_millis(500),
        );

        let (mime_type, bytes) = commands
            .fetch_attachment(&AttachmentId::new("trickled"))
            .await
            .expect("a body read to its end in time is an Attachment");
        assert_eq!(mime_type, "image/png");
        assert_eq!(bytes.len(), 3 * 1024);
    }

    #[tokio::test]
    async fn an_upload_or_a_check_the_server_stalls_fails_at_its_deadline() {
        let commands = commands_within(Answering::new(|_| std::future::pending()), DEADLINE);

        let upload = ends_by_itself(commands.upload_attachment(vec![0_u8; 16]))
            .await
            .expect_err("a stalled upload fails");
        assert!(
            upload
                .to_string()
                .contains("Attachment upload timed out after 50ms"),
            "{upload:#}"
        );
        let check = ends_by_itself(commands.attachment_exists(&AttachmentId::new("stored")))
            .await
            .expect_err("a stalled check fails");
        assert!(
            check
                .to_string()
                .contains("Attachment check timed out after 50ms"),
            "{check:#}"
        );
    }

    #[tokio::test]
    async fn a_fetch_over_a_pictures_cap_is_refused_and_one_at_it_is_taken() {
        // The id names the length: `exact` is the cap, `over` one byte past
        // it and saying so, and `streamed-over` one byte past it without
        // saying so up front.
        let commands = SessionCommands::new(
            Answering::new(|request| async move {
                match attachment_named(&request).as_str() {
                    "exact" => png(full_body(vec![0_u8; MAX_PICTURE_BYTES])),
                    "over" => png(full_body(vec![0_u8; MAX_PICTURE_BYTES + 1])),
                    _ => {
                        let chunks = (0..=MAX_PICTURE_BYTES / 65_536)
                            .map(|_| Bytes::from(vec![0_u8; 65_536]));
                        png(streamed(futures_util::stream::iter(chunks)))
                    }
                }
            }),
            timings(),
        );

        let (mime_type, bytes) = commands
            .fetch_attachment(&AttachmentId::new("exact"))
            .await
            .expect("a body at the cap is a Picture, an Attachment being smaller");
        assert_eq!(mime_type, "image/png");
        assert_eq!(bytes.len(), MAX_PICTURE_BYTES);

        for id in ["over", "streamed-over"] {
            let refused = commands
                .fetch_attachment(&AttachmentId::new(id))
                .await
                .expect_err("a body past the cap is refused");
            assert!(
                refused.to_string().contains("larger than a Picture may be"),
                "{id}: {refused:#}"
            );
        }
    }

    #[tokio::test]
    async fn only_a_not_found_naming_the_attachment_reads_as_not_stored() {
        // Answers a check as the id names: stored, not stored, a Remote the
        // proxy no longer knows, a Not Found that does not say why, and a
        // failure.
        let commands = SessionCommands::new(
            Answering::new(|request| async move {
                let answered = |status: http::StatusCode, code: Option<&'static str>| {
                    let mut response = http::Response::new(full_body(Bytes::new()));
                    *response.status_mut() = status;
                    if let Some(code) = code {
                        response.headers_mut().insert(
                            SESSION_ERROR_CODE_HEADER,
                            http::HeaderValue::from_static(code),
                        );
                    }
                    Ok(response)
                };
                match attachment_named(&request).as_str() {
                    "stored" => answered(http::StatusCode::OK, None),
                    "swept" => answered(http::StatusCode::NOT_FOUND, Some("attachment_not_found")),
                    "unpaired" => answered(http::StatusCode::NOT_FOUND, Some("remote_not_found")),
                    "silent" => answered(http::StatusCode::NOT_FOUND, None),
                    _ => answered(http::StatusCode::INTERNAL_SERVER_ERROR, None),
                }
            }),
            timings(),
        );
        let exists = |id: &str| {
            let commands = commands.clone();
            let id = AttachmentId::new(id);
            async move { commands.attachment_exists(&id).await }
        };

        assert!(exists("stored").await.expect("a stored Attachment answers"));
        assert!(!exists("swept").await.expect("a missing Attachment answers"));
        for id in ["unpaired", "silent", "broken"] {
            let error = exists(id)
                .await
                .expect_err("a refusal not about the Attachment is no answer");
            assert!(
                error.to_string().contains("Attachment check failed"),
                "{id}: {error:#}"
            );
        }
    }

    /// A command a Server answers with a bare not-found, as one older than
    /// the command answers a route it does not have, is refused as that
    /// Server being too old for it, naming the side to update.
    #[tokio::test]
    async fn a_command_an_older_server_does_not_know_reads_as_that_server_being_too_old() {
        let commands = SessionCommands::new(
            Answering::new(|_| async {
                let mut response = http::Response::new(full_body(Bytes::new()));
                *response.status_mut() = http::StatusCode::NOT_FOUND;
                Ok(response)
            }),
            timings(),
        );

        let session = SessionId::new();
        for error in [
            commands.read_session(session).await.unwrap_err(),
            commands.session_watches(session).await.unwrap_err(),
        ] {
            assert_eq!(
                error.to_string(),
                "That server is too old for this; update Shaman there"
            );
            assert_eq!(
                error
                    .downcast_ref::<SessionError>()
                    .map(|refusal| refusal.code),
                Some(SessionErrorCode::ServerTooOld)
            );
        }
    }

    /// A Server from before File Changes kept diffs answers their route with
    /// a bare not-found, which reads as a File Change keeping none; one that
    /// has the route and says what it did not find is still refused.
    #[tokio::test]
    async fn a_server_from_before_file_change_diffs_answers_that_it_has_none() {
        let answering = |status: http::StatusCode, body: &'static str| {
            SessionCommands::new(
                Answering::new(move |request| async move {
                    assert!(
                        request.uri().path().ends_with("/diffs"),
                        "{}",
                        request.uri()
                    );
                    let mut response = http::Response::new(full_body(Bytes::from(body)));
                    *response.status_mut() = status;
                    Ok(response)
                }),
                timings(),
            )
        };
        let ask = |commands: SessionCommands| async move {
            commands
                .file_change_diffs(SessionId::new(), crate::protocol::ActivityId::new())
                .await
        };

        let older = ask(answering(http::StatusCode::NOT_FOUND, "")).await;
        assert_eq!(
            older.expect("an older Server's not-found is an answer"),
            crate::protocol::FileChangeDiffs::default()
        );

        let kept = ask(answering(
            http::StatusCode::OK,
            r#"{"revision":2,"files":[{"path":"a.rs","patch":"--- a/a.rs\n+++ b/a.rs\n"}]}"#,
        ))
        .await
        .expect("a Server's diffs are read");
        assert_eq!(kept.revision, 2);
        assert_eq!(kept.files[0].path, std::path::PathBuf::from("a.rs"));

        let missing = ask(answering(
            http::StatusCode::NOT_FOUND,
            r#"{"code":"session_not_found","message":"Session does not exist"}"#,
        ))
        .await
        .expect_err("a Session the Server does not hold is no answer");
        assert_eq!(
            missing
                .downcast_ref::<SessionError>()
                .map(|refusal| refusal.code),
            Some(SessionErrorCode::SessionNotFound)
        );
    }

    /// What a Server answers every request with under a code a newer Server
    /// added, saying `SAID` beside it.
    fn refusing_under_an_unknown_code() -> SessionCommands {
        SessionCommands::new(
            Answering::new(|_| async {
                let body = serde_json::json!({
                    "code": "a_code_added_since_this_build",
                    "message": SAID,
                    "added_since_this_build": { "by": "a newer Server" },
                });
                let mut response = http::Response::new(full_body(body.to_string()));
                *response.status_mut() = http::StatusCode::CONFLICT;
                Ok(response)
            }),
            timings(),
        )
    }

    const SAID: &str = "That Session is being tidied away; try again in a moment";

    /// A refusal under a code a newer Server added is read as the generic
    /// code, and what a reader is shown is the message beside it.
    #[tokio::test]
    async fn a_command_refused_under_an_unknown_code_reads_as_the_generic_code_with_its_message_shown()
     {
        let error = refusing_under_an_unknown_code()
            .read_session(SessionId::new())
            .await
            .expect_err("the Server refused the read");

        assert_eq!(error.to_string(), SAID, "{error:#}");
        assert_eq!(
            error
                .downcast_ref::<SessionError>()
                .map(|refusal| refusal.code),
            Some(SessionErrorCode::Other)
        );
    }

    #[tokio::test]
    async fn a_session_stream_refused_under_an_unknown_code_shows_its_message() {
        let Err(error) = refusing_under_an_unknown_code()
            .subscribe_session(SessionId::new())
            .await
        else {
            panic!("the Server refused the stream");
        };

        assert!(format!("{error:#}").contains(SAID), "{error:#}");
    }

    /// A transport that cannot reach its Server fails a command as not
    /// reached, rather than as a Server's refusal, saying why.
    #[tokio::test]
    async fn a_command_its_transport_cannot_send_is_not_reached_rather_than_refused() {
        let error = SessionCommands::new(
            Answering::new(|_| async { Err(crate::testing::unreachable()) }),
            timings(),
        )
        .read_session(SessionId::new())
        .await
        .expect_err("nothing answered");

        assert!(error.downcast_ref::<NotReached>().is_some(), "{error:#}");
        assert!(error.downcast_ref::<SessionError>().is_none());
        assert!(
            format!("{error:#}").contains("nothing answered"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn visual_fetches_accept_payloads_beyond_picture_limit_and_refuse_above_visual_limit() {
        use crate::protocol::{MAX_PUBLISHED_VISUAL_BYTES, VisualId};

        let beyond_picture = MAX_PICTURE_BYTES + 4096;
        let session_id = SessionId::new();
        let beyond_id = VisualId::parse("vis_beyond_picture_limit").unwrap();
        let exact_id = VisualId::parse("vis_exact_visual_limit").unwrap();
        let over_id = VisualId::parse("vis_over_visual_limit").unwrap();
        let streamed_over_id = VisualId::parse("vis_streamed_over_visual_limit").unwrap();
        let older_id = VisualId::parse("vis_older_server").unwrap();
        let missing_id = VisualId::parse("vis_missing").unwrap();

        let commands = SessionCommands::new(
            Answering::new(move |request| async move {
                let path = request.uri().path().to_owned();
                let answered = |content_type: &'static str, body: ResponseBody| {
                    Ok(http::Response::builder()
                        .header(CONTENT_TYPE, content_type)
                        .body(body)
                        .unwrap())
                };
                if path.contains("vis_beyond_picture_limit") {
                    if path.ends_with("/document") {
                        answered(
                            "text/html; charset=utf-8",
                            full_body(vec![b'a'; beyond_picture]),
                        )
                    } else if path.ends_with("/still") {
                        answered("image/png", full_body(vec![0_u8; beyond_picture]))
                    } else {
                        answered(
                            "application/javascript",
                            full_body(vec![b'x'; beyond_picture]),
                        )
                    }
                } else if path.contains("vis_exact_visual_limit") {
                    answered(
                        "text/html; charset=utf-8",
                        full_body(vec![b'b'; MAX_PUBLISHED_VISUAL_BYTES]),
                    )
                } else if path.contains("vis_over_visual_limit") {
                    if path.ends_with("/document") {
                        answered(
                            "text/html; charset=utf-8",
                            full_body(vec![b'c'; MAX_PUBLISHED_VISUAL_BYTES + 1]),
                        )
                    } else {
                        answered(
                            "application/json",
                            full_body(vec![b' '; MAX_PUBLISHED_VISUAL_BYTES + 1]),
                        )
                    }
                } else if path.contains("vis_streamed_over_visual_limit") {
                    let chunks = (0..=MAX_PUBLISHED_VISUAL_BYTES / 65_536)
                        .map(|_| Bytes::from(vec![b'd'; 65_536]));
                    answered("image/png", streamed(futures_util::stream::iter(chunks)))
                } else if path.contains("vis_older_server") {
                    Ok(http::Response::builder()
                        .status(http::StatusCode::NOT_FOUND)
                        .body(full_body(Bytes::new()))
                        .unwrap())
                } else {
                    let body = serde_json::to_vec(&SessionError::new(
                        SessionErrorCode::VisualNotFound,
                        "Visual is not stored in this session",
                    ))
                    .unwrap();
                    Ok(http::Response::builder()
                        .status(http::StatusCode::NOT_FOUND)
                        .header(CONTENT_TYPE, "application/json")
                        .body(full_body(body))
                        .unwrap())
                }
            }),
            timings(),
        );

        let (doc_mime, doc_bytes) = commands
            .fetch_visual_document(session_id, &beyond_id)
            .await
            .expect("visual document past picture limit succeeds");
        assert_eq!(doc_mime, "text/html; charset=utf-8");
        assert_eq!(doc_bytes.len(), beyond_picture);

        let (still_mime, still_bytes) = commands
            .fetch_visual_still(session_id, &beyond_id)
            .await
            .expect("visual still past picture limit succeeds");
        assert_eq!(still_mime, "image/png");
        assert_eq!(still_bytes.len(), beyond_picture);

        let (asset_mime, asset_bytes) = commands
            .fetch_visual_asset(session_id, &beyond_id, "abc123")
            .await
            .expect("visual asset past picture limit succeeds");
        assert_eq!(asset_mime, "application/javascript");
        assert_eq!(asset_bytes.len(), beyond_picture);

        let (_, exact_bytes) = commands
            .fetch_visual_document(session_id, &exact_id)
            .await
            .expect("visual document at exact 25 MiB cap succeeds");
        assert_eq!(exact_bytes.len(), MAX_PUBLISHED_VISUAL_BYTES);

        let over_doc = commands
            .fetch_visual_document(session_id, &over_id)
            .await
            .expect_err("document above 25 MiB cap is refused");
        assert_eq!(
            over_doc.downcast_ref::<PayloadTooLarge>().map(|e| e.limit),
            Some(MAX_PUBLISHED_VISUAL_BYTES)
        );

        let over_summary = commands
            .fetch_visual_summary(session_id, &over_id)
            .await
            .expect_err("summary above 25 MiB cap is refused");
        assert_eq!(
            over_summary
                .downcast_ref::<PayloadTooLarge>()
                .map(|e| e.limit),
            Some(MAX_PUBLISHED_VISUAL_BYTES)
        );

        let streamed_over = commands
            .fetch_visual_still(session_id, &streamed_over_id)
            .await
            .expect_err("streamed still above 25 MiB cap is aborted");
        assert_eq!(
            streamed_over
                .downcast_ref::<PayloadTooLarge>()
                .map(|e| e.limit),
            Some(MAX_PUBLISHED_VISUAL_BYTES)
        );

        let older = commands
            .fetch_visual_still(session_id, &older_id)
            .await
            .expect_err("bare 404 from older server reads as ServerTooOld");
        let older_refusal = older.downcast_ref::<SessionError>().expect("SessionError");
        assert_eq!(older_refusal.code, SessionErrorCode::ServerTooOld);
        assert!(older_refusal.message.contains("update Shaman there"));
        let lowered = older_refusal.message.to_lowercase();
        assert!(!lowered.contains("version") && !lowered.contains("floor"));

        let missing = commands
            .fetch_visual_still(session_id, &missing_id)
            .await
            .expect_err("structured 404 reads as VisualNotFound");
        assert_eq!(
            missing.downcast_ref::<SessionError>().map(|e| e.code),
            Some(SessionErrorCode::VisualNotFound)
        );
    }
}
