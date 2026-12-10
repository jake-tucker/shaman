//! What the Issues browser asks of the Servers it reads, and what they
//! answer. Every ask is numbered, and its answer carries the number back, so
//! an answer settles the ask it is to and nothing else.

use shaman_protocol::{
    CommentOnIssueRequest, CreateIssueRequest, IssueCandidates, IssueCandidatesRequest,
    IssueComment, IssueCommentPage, IssueCommentsRequest, IssueDetail, IssueDetailRequest,
    IssueErrorKind, IssueLinkedSessions, IssueLinkedSessionsRequest, IssueListRequest,
    IssueListing, IssueReactionRequest, IssueReactions, IssueSavedView, IssueSavedViewInput,
    IssueSavedViews, IssueScopes, IssueTemplates, IssueTemplatesRequest, LinkSessionIssueRequest,
    Outlook, ResolvedIssueUrl, SessionId, SessionIssueLinks, SessionSummary, SessionTimestamp,
    SetIssueStateRequest, UnlinkSessionIssueRequest, UpdateIssueRequest, Workspace,
};

use crate::forge_guidance::{
    ErrorGuidance, Guidance, GuidanceAction, GuidanceContext, GuidancePresentation,
};
use crate::status::StatusRole;

/// One ask of the Server `origin` names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuesAsk {
    /// Which ask this is, the later the higher, which its answer carries
    /// back.
    pub id: u64,
    pub origin: Outlook,
    pub request: IssuesRequest,
}

/// What an ask asks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssuesRequest {
    /// `GET /v1/issues/scopes`.
    Scopes,
    /// `GET /v1/workspaces`, which names the Workspaces the scopes are of.
    Workspaces,
    /// `POST /v1/pairing/remotes/{name}/health` of this machine's Server:
    /// which protocol the Remote asked speaks, by which what it would not
    /// understand is known before it is asked.
    Speaks,
    /// `GET /v1/sessions`, whose top-level Sessions an issue may be linked
    /// to.
    Sessions,
    /// `POST /v1/issues/list`.
    List(IssueListRequest),
    /// `POST /v1/issues/resolve-url`.
    ResolveUrl(String),
    /// `POST /v1/issues/detail`.
    Detail(IssueDetailRequest),
    /// `POST /v1/issues/comments/list`.
    OlderComments(IssueCommentsRequest),
    /// `POST /v1/issues/linked-sessions`.
    LinkedSessions(IssueLinkedSessionsRequest),
    /// `POST /v1/issues/candidates`.
    Candidates(IssueCandidatesRequest),
    /// `POST /v1/issues/templates`.
    Templates(IssueTemplatesRequest),
    /// `POST /v1/issues/create`.
    Create(Box<CreateIssueRequest>),
    /// `POST /v1/issues/update`.
    Update(Box<UpdateIssueRequest>),
    /// `POST /v1/issues/state`.
    SetState(SetIssueStateRequest),
    /// `POST /v1/issues/comments`.
    Comment(CommentOnIssueRequest),
    /// `POST /v1/issues/reactions`.
    React(IssueReactionRequest),
    /// `POST /v1/sessions/{session_id}/issues`.
    Link {
        session_id: SessionId,
        request: Box<LinkSessionIssueRequest>,
    },
    /// `DELETE /v1/sessions/{session_id}/issues`.
    Unlink {
        session_id: SessionId,
        request: UnlinkSessionIssueRequest,
    },
    /// `GET /v1/issues/saved-views`.
    SavedViews,
    /// `POST /v1/issues/saved-views`.
    AddView(IssueSavedViewInput),
    /// `PUT /v1/issues/saved-views/{view_id}`.
    ReplaceView {
        view_id: String,
        input: IssueSavedViewInput,
    },
    /// `DELETE /v1/issues/saved-views/{view_id}`.
    RemoveView { view_id: String },
}

/// What a Server answered, by what it was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssuesResponse {
    Scopes(IssueScopes),
    Workspaces(Vec<Workspace>),
    /// The protocol the Remote speaks, where it answered.
    Speaks(Option<u32>),
    /// The Sessions that could be read, top-level and Subagents' alike.
    Sessions(Vec<SessionSummary>),
    List(IssueListing),
    ResolvedUrl(ResolvedIssueUrl),
    /// What [`IssuesRequest::Detail`], `Create`, `Update` and `SetState`
    /// answer.
    Detail(Box<IssueDetail>),
    OlderComments(IssueCommentPage),
    LinkedSessions(IssueLinkedSessions),
    Candidates(IssueCandidates),
    Templates(IssueTemplates),
    Comment(Box<IssueComment>),
    Reactions(IssueReactions),
    /// What `Link` and `Unlink` answer.
    Links(SessionIssueLinks),
    SavedViews(IssueSavedViews),
    /// What `AddView` and `ReplaceView` answer.
    SavedView(Box<IssueSavedView>),
    ViewRemoved,
}

/// What the ask numbered `id` came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuesAnswer {
    pub id: u64,
    pub result: Result<IssuesResponse, IssueFailure>,
}

/// Why an ask failed: the tracker's own kind where it said one, and the
/// Server's words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssueFailure {
    pub kind: Option<IssueErrorKind>,
    pub message: String,
}

impl IssueFailure {
    pub fn new(kind: Option<IssueErrorKind>, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: super::plain::one_line(&message.into()),
        }
    }

    /// The failure as its reader is told it: the centralized guidance where
    /// the tracker said why, and otherwise — a Server not answering, above
    /// all — the Server's own words, naming the Remote where it is one.
    pub fn guidance(
        &self,
        origin: &Outlook,
        host: Option<&str>,
        now: SessionTimestamp,
        cached: bool,
    ) -> Guidance {
        if let Some(kind) = &self.kind {
            return kind.guidance(
                &context(origin, host, now)
                    .with_cached(cached)
                    .with_said(&self.message),
            );
        }
        Guidance {
            message: match origin.remote_name() {
                Some(remote) => format!("{remote} couldn't answer: {}", self.message),
                None => self.message.clone(),
            },
            role: StatusRole::Error,
            presentation: if cached {
                GuidancePresentation::Strip
            } else {
                GuidancePresentation::Blocking
            },
            action: None,
            alternative: None,
            resumes_at: None,
            cached_cue: cached.then_some(crate::forge_guidance::SHOWING_CACHED_DATA),
        }
    }

    /// When the tracker says it may be asked again, where it says.
    pub(super) fn resumes_at(&self) -> Option<SessionTimestamp> {
        match self.kind {
            Some(IssueErrorKind::RateLimited { retry_at, .. }) => retry_at,
            _ => None,
        }
    }
}

/// What an error from `host` on `origin`'s Server is worded against.
pub(super) fn context<'a>(
    origin: &'a Outlook,
    host: Option<&'a str>,
    now: SessionTimestamp,
) -> GuidanceContext<'a> {
    match origin {
        Outlook::Local => GuidanceContext::local(host, now),
        Outlook::Remote(name) => GuidanceContext::remote(name, host, now),
    }
}

/// `guidance` as one line of words: its sentence, the act fixing it behind
/// the `key` that carries it out and what else does, and that what is shown
/// is what was last read.
pub fn guidance_words(guidance: &Guidance, key: &str) -> String {
    let mut words = guidance.message.clone();
    if let Some(action) = guidance.action {
        words.push_str(" · ");
        if !key.is_empty() {
            words.push_str(key);
            words.push(' ');
        }
        words.push_str(GuidanceAction::label(action));
    }
    if let Some(alternative) = &guidance.alternative {
        words.push(' ');
        words.push_str(alternative);
    }
    if let Some(cue) = guidance.cached_cue {
        words.push_str(" · ");
        words.push_str(cue);
    }
    words
}
