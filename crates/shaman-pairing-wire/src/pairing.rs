//! Everything a Peer may ask of a Serving Server, by route, as this build
//! speaks it: the Serving listener's own routes, the pairing ceremony among
//! them, and the routes of the Session API it carries on to its Server's own
//! (`PEER_ROUTES` in `shaman-server`'s `serving` names them, each with the
//! Capability it takes).
//!
//! A route is added here as it is added to the Session API, with what it
//! takes and answers. A route the Serving side refuses a Peer is no part of
//! it.

use serde_json::Value;
use shaman_pairing::{
    EnrollmentRequest, EnrollmentResponse, NetworkSharingSyncRequest, NetworkSharingSyncResponse,
    OfferAnswer, OfferWord, PAIRING_FLOOR_HEADER, PAIRING_NETWORK_SHARING_PATH,
    PAIRING_PROTOCOL_HEADER, PAIRING_UPDATES_PATH, PAIRING_WITHDRAWAL_PATH, PairingHealth,
    PairingUpdate,
};
use shaman_protocol::{
    ACT_HEADER, ATTACHMENT_CONTENT_TYPES, AUTHOR_HEADER, ActId, AdmitPromptRequest, AgentSelection,
    AttachmentDescriptor, Author, BROKERED_DELEGATIONS_PATH, BROKERED_EVENTS_PATH,
    BROKERED_READING_PATH, BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT,
    BROKERED_SUBAGENTS_PATH, BrokeredEventsQuery, BrokeredSubagentReading,
    BrokeredSubagentSnapshotEvent, CheckoutRemovalPreview, CheckoutRemovalTarget,
    CloneWorkspaceRequest, ClonedWorkspace, CompactSessionRequest, ContextBreakdown,
    CreateSessionRequest, Decision, DirectoryListing, DisclosedConnectionDetail,
    DisclosedConnectionDetailRequest, FILE_CHANGE_DIFFS_PATH, FORGE_MEDIA_PATH, FORGE_STATUS_PATH,
    FileChangeDiffs, ForgeMediaQuery, ForgeStatus, Health, InsightsQuery, InsightsReport,
    InterruptOutcome, ListDirectoryRequest, ListSessionsQuery, MODEL_CATALOG_EVENT, ModelCatalog,
    MoveOutcome, MoveSessionRequest, NETWORK_TOPOLOGY_CHANGED_EVENT,
    NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH, NETWORK_TOPOLOGY_EVENTS_PATH,
    NETWORK_TOPOLOGY_HEARTBEAT_EVENT, NETWORK_TOPOLOGY_PATH, NETWORK_TOPOLOGY_SNAPSHOT_EVENT,
    NETWORK_TOPOLOGY_WITHDRAWN_EVENT, NetworkTopologyEvent, NetworkTopologyHeartbeat,
    NetworkTopologySnapshot, NetworkTopologyWithdrawn, PROMPT_ADMISSION_HEADER, PROTOCOL_FLOOR,
    PROTOCOL_VERSION, PrepareCheckoutRequest, PrepareCheckoutResult, Prompt, PromptAdmission,
    PublishedVisualSummary, QuestionnaireSubmission, REMOTE_PARENT_POSTURE_PATH,
    RemoveCheckoutRequest, RemoveCheckoutResult, ResolveWorkspaceRequest, ResolvedWorkspace,
    SESSION_CATALOG_SNAPSHOT_EVENT, SESSION_CATALOG_UPDATED_EVENT, SESSION_ERROR_CODE_HEADER,
    SESSION_READING_PATH, SESSION_SNAPSHOT_EVENT, SESSION_UPDATED_EVENT, SESSION_VISUAL_ASSET_PATH,
    SESSION_VISUAL_DOCUMENT_PATH, SESSION_VISUAL_EXPORT_PATH, SESSION_VISUAL_PATH,
    SESSION_VISUAL_STILL_PATH, SKILL_CATALOG_UPDATED_EVENT, SUBAGENT_TREE_SNAPSHOT_EVENT,
    SUBAGENT_TREE_UPDATED_EVENT, SendBrokeredDelegationRequest, SendBrokeredDelegationResponse,
    SequencedBrokeredEvent, SessionApprovalPosture, SessionCatalogQuery, SessionCatalogSnapshot,
    SessionCatalogUpdate, SessionError, SessionErrorCode, SessionListing, SessionReadingAnswer,
    SessionReadingQuery, SessionSnapshot, SessionSummary, SessionTitleProposal,
    SessionTitleProposalOffer, SessionTreeOutline, SessionUpdate, SetSessionIconRequest,
    SetSessionTitleRequest, SetWorkspaceDescriptionRequest, SetWorkspaceIconRequest,
    SettleSessionRequest, SkillCatalog, SkillCatalogRequest, SnapshotWithSummary,
    SpawnBrokeredSubagentRequest, SpawnBrokeredSubagentResponse, SubagentTreeSnapshot,
    SubagentTreeUpdate, UpdateAgentSelectionRequest, UpdateApprovalPostureRequest,
    UpdateRemoteParentPostureRequest, UsageMetricsQuery, UsageMetricsReport,
    VISUAL_ASSET_CONTENT_TYPES, VISUAL_DOCUMENT_CONTENT_TYPES, ViewSessionRequest,
    WORKSPACE_LISTING_EVENT, WorkspaceListing,
};
use shaman_protocol::{
    BranchPullRequestStatus, BranchPullRequestStatusRequest, CheckoutPullRequestRequest,
    FOR_AGENT_HEADER, GIT_BRANCH_PR_STATUS_PATH, GIT_CHECKOUT_PR_PATH, GIT_RESOLVE_PR_PATH,
    GIT_WORKING_TREE_STATUS_PATH, LinkPullRequestRequest, PULL_REQUEST_CI_LOGS_PATH,
    PULL_REQUEST_LINKED_SESSIONS_PATH, PULL_REQUEST_LIST_PATH, PULL_REQUEST_READ_PATH,
    PULL_REQUEST_STATUSES_PATH, PullRequestCheckout, PullRequestCiLogs, PullRequestCiLogsRequest,
    PullRequestLinkedSessionsAnswer, PullRequestLinkedSessionsRequest, PullRequestListRequest,
    PullRequestListing, PullRequestReading, PullRequestStatuses, PullRequestStatusesRequest,
    ReadPullRequestRequest, ResolvePullRequestRequest, ResolvedPullRequest,
    SessionPullRequestLinks, UnlinkPullRequestRequest, UnwatchPullRequestRequest,
    WatchPullRequestAnswer, WatchPullRequestRequest, WorkingTreeStatus, WorkingTreeStatusRequest,
};
use shaman_protocol::{
    SessionWatches, StopServerWatchRequest, WORKFLOW_READ_PATH, WatchWorkflowRunRequest,
    WorkflowReadRequest, WorkflowReading,
};

use crate::{HeaderEncoding, HeaderSent, WireSchema};

/// What `GET /v1/forge/media` answers an image as: the four formats Shaman
/// shows, by what the image's own bytes say.
const FORGE_MEDIA_CONTENT_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Where the schema of the Pairing wire is written down, beside this crate.
pub const SCHEMA_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pairing-wire.json");

/// The schema of the Pairing wire as this build speaks it.
pub fn pairing_wire() -> Value {
    let mut wire = WireSchema::new(PROTOCOL_VERSION, PROTOCOL_FLOOR);
    headers(&mut wire);
    wire.message::<SessionError>("refusal");
    listener(&mut wire);
    workspaces(&mut wire);
    network(&mut wire);
    issues(&mut wire);
    sessions(&mut wire);
    session(&mut wire);
    wire.document()
}

fn headers(wire: &mut WireSchema) {
    use HeaderEncoding::{Base64UrlJson, Text};
    use HeaderSent::{Answer, Both, Request};
    // A side stating no version is read as older than any floor.
    wire.header::<u32>(PAIRING_PROTOCOL_HEADER, Text, Both, true)
        .header::<u32>(PAIRING_FLOOR_HEADER, Text, Request, false)
        .header::<SessionErrorCode>(SESSION_ERROR_CODE_HEADER, Text, Answer, false)
        .header::<Author>(AUTHOR_HEADER, Base64UrlJson, Request, false)
        .header::<ActId>(ACT_HEADER, Text, Request, false)
        .header::<String>(FOR_AGENT_HEADER, Text, Request, false)
        .header::<PromptAdmission>(PROMPT_ADMISSION_HEADER, Text, Answer, false)
        // A Peer may ask for what the Session API answers gzipped, and is
        // answered so where it is JSON or an event stream; one that does not
        // ask, or a Serving Server that does not heed it, speaks plain.
        .header::<String>("accept-encoding", Text, Request, false)
        .header::<String>("content-encoding", Text, Answer, false);
}

/// The Serving listener's own routes: the ceremony that forms a Pairing, and
/// what a Peer says of it after.
fn listener(wire: &mut WireSchema) {
    wire.listener("GET /health").answer::<PairingHealth>();
    wire.listener("POST /v1/pairing/enroll")
        .body::<EnrollmentRequest>()
        .answer::<EnrollmentResponse>();
    wire.listener(&format!("POST {PAIRING_WITHDRAWAL_PATH}"));
    wire.listener(&format!("GET {PAIRING_UPDATES_PATH}"))
        .lines::<PairingUpdate>();
    wire.listener(&format!("POST {}", shaman_pairing::probes::PATH))
        .body::<shaman_pairing::probes::ProbeOffer>()
        .answer::<shaman_pairing::probes::ProbeAnswer>();
    wire.listener(&format!("POST {PAIRING_NETWORK_SHARING_PATH}"))
        .body::<NetworkSharingSyncRequest>()
        .answer::<NetworkSharingSyncResponse>();
    wire.listener("POST /v1/pairing/offer")
        .body::<OfferWord>()
        .answer::<OfferAnswer>();
    // Each route of the Session API below, asked under this prefix.
    wire.listener("ANY /v1/pairing/proxy/{*path}");
}

/// What a Server says of itself, its catalogs, its Workspaces and their
/// checkouts.
fn workspaces(wire: &mut WireSchema) {
    wire.api("GET /health").answer::<Health>();
    wire.api("GET /v1/session-events")
        .query::<SessionCatalogQuery>()
        .event::<SessionCatalogSnapshot>(SESSION_CATALOG_SNAPSHOT_EVENT)
        .event::<SessionCatalogUpdate>(SESSION_CATALOG_UPDATED_EVENT)
        .event::<ModelCatalog>(MODEL_CATALOG_EVENT)
        .event::<SkillCatalog>(SKILL_CATALOG_UPDATED_EVENT)
        .event::<WorkspaceListing>(WORKSPACE_LISTING_EVENT);
    wire.api("GET /v1/models").answer::<ModelCatalog>();
    wire.api("POST /v1/models/refresh").answer::<ModelCatalog>();
    wire.api("POST /v1/models/warm");
    wire.api("POST /v1/skills")
        .body::<SkillCatalogRequest>()
        .answer::<SkillCatalog>();
    wire.api("POST /v1/skills/refresh")
        .body::<SkillCatalogRequest>()
        .answer::<SkillCatalog>();
    wire.api("PUT /v1/landing-agent-selection")
        .body::<AgentSelection>()
        .answer::<AgentSelection>();
    wire.api("GET /v1/workspaces").answer::<WorkspaceListing>();
    wire.api("POST /v1/workspaces/resolve")
        .body::<ResolveWorkspaceRequest>()
        .answer::<ResolvedWorkspace>();
    wire.api("GET /v1/workspaces/directory")
        .query::<ListDirectoryRequest>()
        .answer::<DirectoryListing>();
    wire.api("POST /v1/workspaces/icon")
        .body::<SetWorkspaceIconRequest>();
    wire.api("POST /v1/workspaces/description")
        .body::<SetWorkspaceDescriptionRequest>();
    wire.api("POST /v1/workspaces/clone")
        .body::<CloneWorkspaceRequest>()
        .answer::<ClonedWorkspace>();
    wire.api("POST /v1/workspaces/sidekick")
        .answer::<ResolvedWorkspace>();
    wire.api("POST /v1/checkouts/prepare")
        .body::<PrepareCheckoutRequest>()
        .answer::<PrepareCheckoutResult>();
    wire.api("POST /v1/checkouts/removal-preview")
        .body::<CheckoutRemovalTarget>()
        .answer::<CheckoutRemovalPreview>();
    wire.api("POST /v1/checkouts/remove")
        .body::<RemoveCheckoutRequest>()
        .answer::<RemoveCheckoutResult>();
    wire.api("POST /v1/attachments")
        .bytes_body(&ATTACHMENT_CONTENT_TYPES)
        .answer::<AttachmentDescriptor>();
    wire.api("GET /v1/attachments/{attachment_id}")
        .bytes_answer(&ATTACHMENT_CONTENT_TYPES);
    wire.api("HEAD /v1/attachments/{attachment_id}");
    wire.api("POST /v1/usage-metrics")
        .body::<UsageMetricsQuery>()
        .answer::<UsageMetricsReport>();
    wire.api("POST /v1/usage-metrics/insights")
        .body::<InsightsQuery>()
        .answer::<InsightsReport>();
    // Its Forge Hosts, as they stand redacted, and the images they serve,
    // fetched with its own credentials (ADR-0109).
    wire.api(&format!("GET {FORGE_STATUS_PATH}"))
        .answer::<ForgeStatus>();
    wire.api(&format!("GET {FORGE_MEDIA_PATH}"))
        .query::<ForgeMediaQuery>()
        .bytes_answer(&FORGE_MEDIA_CONTENT_TYPES);
    // A Worktree's status and its branch's pull request, a pull request
    // resolved and checked out, and many pull requests' statuses and the
    // Sessions linking each (ADR-0109).
    wire.api(&format!("POST {GIT_WORKING_TREE_STATUS_PATH}"))
        .body::<WorkingTreeStatusRequest>()
        .answer::<WorkingTreeStatus>();
    wire.api(&format!("POST {GIT_BRANCH_PR_STATUS_PATH}"))
        .body::<BranchPullRequestStatusRequest>()
        .answer::<BranchPullRequestStatus>();
    wire.api(&format!("POST {GIT_RESOLVE_PR_PATH}"))
        .body::<ResolvePullRequestRequest>()
        .answer::<ResolvedPullRequest>();
    wire.api(&format!("POST {GIT_CHECKOUT_PR_PATH}"))
        .body::<CheckoutPullRequestRequest>()
        .answer::<PullRequestCheckout>();
    wire.api(&format!("POST {PULL_REQUEST_LINKED_SESSIONS_PATH}"))
        .body::<PullRequestLinkedSessionsRequest>()
        .answer::<PullRequestLinkedSessionsAnswer>();
    wire.api(&format!("POST {PULL_REQUEST_STATUSES_PATH}"))
        .body::<PullRequestStatusesRequest>()
        .answer::<PullRequestStatuses>();
    git_actions(wire);
    wire.api(&format!("POST {PULL_REQUEST_READ_PATH}"))
        .body::<ReadPullRequestRequest>()
        .answer::<PullRequestReading>();
    wire.api(&format!("POST {PULL_REQUEST_LIST_PATH}"))
        .body::<PullRequestListRequest>()
        .answer::<PullRequestListing>();
    wire.api(&format!("POST {WORKFLOW_READ_PATH}"))
        .body::<WorkflowReadRequest>()
        .answer::<WorkflowReading>();
    wire.api(&format!("POST {PULL_REQUEST_CI_LOGS_PATH}"))
        .body::<PullRequestCiLogsRequest>()
        .answer::<PullRequestCiLogs>();
}

/// Authorised filtered network topology reported by this Server to Peers
/// holding live `network:read` (ADR-0106, #1295, #1296, #1298).
fn network(wire: &mut WireSchema) {
    wire.api(&format!("GET {NETWORK_TOPOLOGY_PATH}"))
        .answer::<NetworkTopologySnapshot>();
    wire.api(&format!("GET {NETWORK_TOPOLOGY_EVENTS_PATH}"))
        .event::<NetworkTopologyEvent>(NETWORK_TOPOLOGY_SNAPSHOT_EVENT)
        .event::<NetworkTopologyEvent>(NETWORK_TOPOLOGY_CHANGED_EVENT)
        .event::<NetworkTopologyHeartbeat>(NETWORK_TOPOLOGY_HEARTBEAT_EVENT)
        .event::<NetworkTopologyWithdrawn>(NETWORK_TOPOLOGY_WITHDRAWN_EVENT);
    wire.api(&format!("POST {NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}"))
        .body::<DisclosedConnectionDetailRequest>()
        .answer::<DisclosedConnectionDetail>();
}

/// Copy written for a Worktree's changes, and a commit, push and pull request
/// stacked into one action, followed as it runs (ADR-0109).
fn git_actions(wire: &mut WireSchema) {
    use shaman_protocol::{
        GIT_ACTION_EVENT, GIT_GENERATE_COMMIT_MESSAGE_PATH, GIT_GENERATE_PR_DRAFT_PATH,
        GIT_STACKED_ACTION_CANCEL_PATH, GIT_STACKED_ACTION_EVENTS_PATH, GIT_STACKED_ACTIONS_PATH,
        GenerateCommitMessageRequest, GeneratePullRequestDraftRequest, GeneratedCommitMessage,
        GeneratedPullRequestDraft, GitActionEvent, GitActionEventsQuery, StackedGitActionRequest,
        StackedGitActionStarted,
    };
    wire.api(&format!("POST {GIT_GENERATE_COMMIT_MESSAGE_PATH}"))
        .body::<GenerateCommitMessageRequest>()
        .answer::<GeneratedCommitMessage>();
    wire.api(&format!("POST {GIT_GENERATE_PR_DRAFT_PATH}"))
        .body::<GeneratePullRequestDraftRequest>()
        .answer::<GeneratedPullRequestDraft>();
    wire.api(&format!("POST {GIT_STACKED_ACTIONS_PATH}"))
        .body::<StackedGitActionRequest>()
        .answer::<StackedGitActionStarted>();
    wire.api(&format!("GET {GIT_STACKED_ACTION_EVENTS_PATH}"))
        .query::<GitActionEventsQuery>()
        .event::<GitActionEvent>(GIT_ACTION_EVENT);
    wire.api(&format!("POST {GIT_STACKED_ACTION_CANCEL_PATH}"));
}

/// The Issue Trackers a Server reaches through its own Forge Hosts, its
/// Sessions' Issue Links, and the Saved Views it keeps (ADR-0110).
fn issues(wire: &mut WireSchema) {
    use shaman_protocol::{
        CommentOnIssueRequest, CreateIssueRequest, ISSUE_CANDIDATES_PATH, ISSUE_COMMENTS_LIST_PATH,
        ISSUE_COMMENTS_PATH, ISSUE_CREATE_PATH, ISSUE_DETAIL_PATH, ISSUE_LINKED_SESSIONS_PATH,
        ISSUE_LIST_PATH, ISSUE_REACTIONS_PATH, ISSUE_RESOLVE_URL_PATH, ISSUE_SAVED_VIEW_PATH,
        ISSUE_SAVED_VIEWS_PATH, ISSUE_SCOPES_PATH, ISSUE_STATE_PATH, ISSUE_STATUSES_PATH,
        ISSUE_TEMPLATES_PATH, ISSUE_UPDATE_PATH, IssueCandidates, IssueCandidatesRequest,
        IssueComment, IssueCommentPage, IssueCommentsRequest, IssueDetail, IssueDetailRequest,
        IssueLinkedSessions, IssueLinkedSessionsRequest, IssueListRequest, IssueListing,
        IssueReactionRequest, IssueReactions, IssueSavedView, IssueSavedViewInput, IssueSavedViews,
        IssueScopes, IssueStatuses, IssueStatusesRequest, IssueTemplates, IssueTemplatesRequest,
        IssueUrlRequest, LinkSessionIssueRequest, ResolvedIssueUrl, SESSION_ISSUES_PATH,
        SessionIssueLinks, SetIssueStateRequest, UnlinkSessionIssueRequest, UpdateIssueRequest,
    };
    wire.api(&format!(
        "POST {}",
        shaman_protocol::COMPOSER_REFERENCES_PATH
    ))
    .body::<shaman_protocol::ReferenceSearchRequest>()
    .answer::<shaman_protocol::ReferenceSearchResults>();
    wire.api(&format!("GET {ISSUE_SCOPES_PATH}"))
        .answer::<IssueScopes>();
    wire.api(&format!("POST {ISSUE_LIST_PATH}"))
        .body::<IssueListRequest>()
        .answer::<IssueListing>();
    wire.api(&format!("POST {ISSUE_RESOLVE_URL_PATH}"))
        .body::<IssueUrlRequest>()
        .answer::<ResolvedIssueUrl>();
    wire.api(&format!("POST {ISSUE_DETAIL_PATH}"))
        .body::<IssueDetailRequest>()
        .answer::<IssueDetail>();
    wire.api(&format!("POST {ISSUE_STATUSES_PATH}"))
        .body::<IssueStatusesRequest>()
        .answer::<IssueStatuses>();
    wire.api(&format!("POST {ISSUE_COMMENTS_LIST_PATH}"))
        .body::<IssueCommentsRequest>()
        .answer::<IssueCommentPage>();
    wire.api(&format!("POST {ISSUE_CANDIDATES_PATH}"))
        .body::<IssueCandidatesRequest>()
        .answer::<IssueCandidates>();
    wire.api(&format!("POST {ISSUE_TEMPLATES_PATH}"))
        .body::<IssueTemplatesRequest>()
        .answer::<IssueTemplates>();
    wire.api(&format!("POST {ISSUE_CREATE_PATH}"))
        .body::<CreateIssueRequest>()
        .answer::<IssueDetail>();
    wire.api(&format!("POST {ISSUE_UPDATE_PATH}"))
        .body::<UpdateIssueRequest>()
        .answer::<IssueDetail>();
    wire.api(&format!("POST {ISSUE_STATE_PATH}"))
        .body::<SetIssueStateRequest>()
        .answer::<IssueDetail>();
    wire.api(&format!("POST {ISSUE_COMMENTS_PATH}"))
        .body::<CommentOnIssueRequest>()
        .answer::<IssueComment>();
    wire.api(&format!("POST {ISSUE_REACTIONS_PATH}"))
        .body::<IssueReactionRequest>()
        .answer::<IssueReactions>();
    wire.api(&format!("POST {ISSUE_LINKED_SESSIONS_PATH}"))
        .body::<IssueLinkedSessionsRequest>()
        .answer::<IssueLinkedSessions>();
    wire.api(&format!("POST {SESSION_ISSUES_PATH}"))
        .body::<LinkSessionIssueRequest>()
        .answer::<SessionIssueLinks>();
    wire.api(&format!("DELETE {SESSION_ISSUES_PATH}"))
        .body::<UnlinkSessionIssueRequest>()
        .answer::<SessionIssueLinks>();
    wire.api(&format!("GET {ISSUE_SAVED_VIEWS_PATH}"))
        .answer::<IssueSavedViews>();
    wire.api(&format!("POST {ISSUE_SAVED_VIEWS_PATH}"))
        .body::<IssueSavedViewInput>()
        .answer::<IssueSavedView>();
    wire.api(&format!("PUT {ISSUE_SAVED_VIEW_PATH}"))
        .body::<IssueSavedViewInput>()
        .answer::<IssueSavedView>();
    wire.api(&format!("DELETE {ISSUE_SAVED_VIEW_PATH}"));
}

/// The Sessions a Server holds, listed and begun.
fn sessions(wire: &mut WireSchema) {
    wire.api("GET /v1/sessions")
        .query::<ListSessionsQuery>()
        .answer::<SessionListing>();
    wire.api("POST /v1/sessions")
        .body::<CreateSessionRequest>()
        .answer::<SessionSnapshot>();
    wire.api(&format!("POST {BROKERED_SUBAGENTS_PATH}"))
        .body::<SpawnBrokeredSubagentRequest>()
        .answer::<SpawnBrokeredSubagentResponse>();
}

/// One Session: read, followed, prompted, answered and stopped.
fn session(wire: &mut WireSchema) {
    let at = |route: &str| {
        let (method, path) = route.split_once(' ').expect("a route names its method");
        format!("{method} /v1/sessions/{{session_id}}{path}")
    };
    wire.api(&at("GET ")).answer::<SessionSnapshot>();
    wire.api(&at("DELETE "));
    wire.api(&at("GET /with-summary"))
        .answer::<SnapshotWithSummary>();
    wire.api(&at("GET /outline")).answer::<SessionTreeOutline>();
    wire.api(&format!("GET {SESSION_READING_PATH}"))
        .query::<SessionReadingQuery>()
        .answer::<SessionReadingAnswer>();
    wire.api(&at("GET /events"))
        .event::<SessionSnapshot>(SESSION_SNAPSHOT_EVENT)
        .event::<SessionUpdate>(SESSION_UPDATED_EVENT);
    wire.api(&at("GET /subagent-tree"))
        .event::<SubagentTreeSnapshot>(SUBAGENT_TREE_SNAPSHOT_EVENT)
        .event::<SubagentTreeUpdate>(SUBAGENT_TREE_UPDATED_EVENT);
    wire.api(&at("POST /agent-selection"))
        .body::<UpdateAgentSelectionRequest>()
        .answer::<AgentSelection>();
    wire.api(&at("POST /approval-posture"))
        .body::<UpdateApprovalPostureRequest>()
        .answer::<SessionApprovalPosture>();
    wire.api(&at("POST /settlement"))
        .body::<SettleSessionRequest>()
        .answer::<SessionSummary>();
    wire.api(&at("POST /icon"))
        .body::<SetSessionIconRequest>()
        .answer::<SessionSummary>();
    wire.api(&at("POST /title"))
        .body::<SetSessionTitleRequest>()
        .answer::<SessionSummary>();
    wire.api(&at("POST /move"))
        .body::<MoveSessionRequest>()
        .answer::<MoveOutcome>();
    wire.api(&at("POST /pull-requests"))
        .body::<LinkPullRequestRequest>()
        .answer::<SessionPullRequestLinks>();
    wire.api(&at("DELETE /pull-requests"))
        .body::<UnlinkPullRequestRequest>()
        .answer::<SessionPullRequestLinks>();
    wire.api(&at("GET /watches")).answer::<SessionWatches>();
    wire.api(&at("PUT /watches"))
        .body::<WatchWorkflowRunRequest>()
        .answer::<SessionWatches>();
    wire.api(&at("DELETE /watches"))
        .body::<StopServerWatchRequest>()
        .answer::<SessionWatches>();
    wire.api(&at("PUT /pull-requests/watch"))
        .body::<WatchPullRequestRequest>()
        .answer::<WatchPullRequestAnswer>();
    wire.api(&at("DELETE /pull-requests/watch"))
        .body::<UnwatchPullRequestRequest>()
        .answer::<SessionPullRequestLinks>();
    wire.api(&at("GET /title/proposal"))
        .answer::<SessionTitleProposalOffer>();
    wire.api(&at("POST /title/proposal"))
        .answer::<SessionTitleProposal>();
    wire.api(&at("POST /viewed"))
        .body::<ViewSessionRequest>()
        .answer::<SessionSummary>();
    wire.api(&at("POST /prompts"))
        .body::<AdmitPromptRequest>()
        .answer::<Prompt>();
    wire.api(&at("POST /prompts/{prompt_id}/promote"))
        .answer::<Prompt>();
    wire.api(&at("POST /prompts/{prompt_id}/cancel"))
        .answer::<Prompt>();
    wire.api(&at("POST /questionnaires/{id}"))
        .body::<QuestionnaireSubmission>();
    wire.api(&at("POST /approvals/{id}/decision"))
        .body::<Decision>();
    // Stopping work answers nothing; withdrawing a Prompt names it.
    wire.api(&at("POST /interrupt"))
        .answer_or_nothing::<InterruptOutcome>();
    wire.api(&at("POST /compact"))
        .body::<CompactSessionRequest>();
    wire.api(&at("GET /context")).answer::<ContextBreakdown>();
    wire.api(&format!("GET {FILE_CHANGE_DIFFS_PATH}"))
        .answer::<FileChangeDiffs>();
    // Immutable visuals published inside this Session, fetched on demand by
    // authorised (session_id, visual_id) identity (#1223, #1225, #1238).
    wire.api(&format!("GET {SESSION_VISUAL_PATH}"))
        .answer::<PublishedVisualSummary>();
    wire.api(&format!("GET {SESSION_VISUAL_STILL_PATH}"))
        .bytes_answer(&ATTACHMENT_CONTENT_TYPES);
    wire.api(&format!("GET {SESSION_VISUAL_DOCUMENT_PATH}"))
        .bytes_answer(&VISUAL_DOCUMENT_CONTENT_TYPES);
    wire.api(&format!("GET {SESSION_VISUAL_ASSET_PATH}"))
        .bytes_answer(&VISUAL_ASSET_CONTENT_TYPES);
    wire.api(&format!("GET {SESSION_VISUAL_EXPORT_PATH}"))
        .bytes_answer(&VISUAL_DOCUMENT_CONTENT_TYPES);
    // What only the Peer owning a remote brokered Subagent asks of it.
    wire.api(&format!("GET {BROKERED_READING_PATH}"))
        .answer::<BrokeredSubagentReading>();
    wire.api(&format!("POST {BROKERED_DELEGATIONS_PATH}"))
        .body::<SendBrokeredDelegationRequest>()
        .answer::<SendBrokeredDelegationResponse>();
    wire.api(&format!("PUT {REMOTE_PARENT_POSTURE_PATH}"))
        .body::<UpdateRemoteParentPostureRequest>();
    wire.api(&format!("GET {BROKERED_EVENTS_PATH}"))
        .query::<BrokeredEventsQuery>()
        .event::<BrokeredSubagentSnapshotEvent>(BROKERED_SUBAGENT_SNAPSHOT_EVENT)
        .event::<SequencedBrokeredEvent>(BROKERED_SUBAGENT_EVENT);
}
