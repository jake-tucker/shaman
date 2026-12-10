//! GitHub Issues, reached through the Server's Forge Hosts (ADR-0110).
//!
//! A stand-in until the backend lands: every read and write is refused as
//! unsupported.

use async_trait::async_trait;

use super::{IssueError, IssueTrackerService, ListQuery, WorkspaceRepository};
use crate::{
    clock::ServerClock,
    forge::{Forge, Priority},
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, IssueCandidates, IssueComment, IssueCommentPage,
        IssueDetail, IssueErrorKind, IssueListing, IssueReactionRequest, IssueReactions, IssueRef,
        IssueScopeEntry, IssueScopeRef, IssueStatus, IssueTemplates, IssueTrackerKind,
        IssueUrlPattern, SetIssueStateRequest, UpdateIssueRequest,
    },
};

/// GitHub Issues on every Forge Host the Server reaches.
#[derive(Clone)]
pub struct GitHubIssues {
    #[allow(dead_code)]
    forge: Forge,
    #[allow(dead_code)]
    clock: ServerClock,
}

impl GitHubIssues {
    pub fn new(forge: Forge, clock: ServerClock) -> Self {
        Self { forge, clock }
    }
}

fn unsupported() -> IssueError {
    IssueError::new(IssueErrorKind::UnsupportedFeature, "not yet")
}

#[async_trait]
impl IssueTrackerService for GitHubIssues {
    fn kind(&self) -> IssueTrackerKind {
        IssueTrackerKind::GitHub
    }
    async fn url_patterns(&self) -> Vec<IssueUrlPattern> {
        Vec::new()
    }
    fn resolve_url(&self, _url: &str) -> Option<(IssueRef, String)> {
        None
    }
    async fn scopes(&self, _: &[WorkspaceRepository], _: Priority) -> Vec<IssueScopeEntry> {
        Vec::new()
    }
    async fn list(&self, _: ListQuery<'_>, _: Priority) -> IssueListing {
        IssueListing::default()
    }
    async fn detail(&self, _: &IssueRef, _: bool, _: Priority) -> Result<IssueDetail, IssueError> {
        Err(unsupported())
    }
    async fn statuses(&self, issues: &[IssueRef], _: Priority) -> Vec<IssueStatus> {
        issues
            .iter()
            .map(|issue| IssueStatus {
                issue: issue.clone(),
                title: None,
                state: None,
                error: Some(IssueErrorKind::UnsupportedFeature),
            })
            .collect()
    }
    async fn comments(
        &self,
        _: &IssueRef,
        _: Option<&str>,
        _: Priority,
    ) -> Result<IssueCommentPage, IssueError> {
        Err(unsupported())
    }
    async fn candidates(
        &self,
        _: &IssueScopeRef,
        _: Option<&str>,
        _: Priority,
    ) -> Result<IssueCandidates, IssueError> {
        Err(unsupported())
    }
    async fn templates(
        &self,
        _: &IssueScopeRef,
        _: Priority,
    ) -> Result<IssueTemplates, IssueError> {
        Err(unsupported())
    }
    async fn create(&self, _: &CreateIssueRequest, _: Priority) -> Result<IssueDetail, IssueError> {
        Err(unsupported())
    }
    async fn update(&self, _: &UpdateIssueRequest, _: Priority) -> Result<IssueDetail, IssueError> {
        Err(unsupported())
    }
    async fn set_state(
        &self,
        _: &SetIssueStateRequest,
        _: Priority,
    ) -> Result<IssueDetail, IssueError> {
        Err(unsupported())
    }
    async fn comment(
        &self,
        _: &CommentOnIssueRequest,
        _: Priority,
    ) -> Result<IssueComment, IssueError> {
        Err(unsupported())
    }
    async fn react(
        &self,
        _: &IssueReactionRequest,
        _: Priority,
    ) -> Result<IssueReactions, IssueError> {
        Err(unsupported())
    }
}
