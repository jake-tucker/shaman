//! The acts on a Session's Issue Links (ADR-0110): linking an issue to a
//! top-level Session, taking a link away, and reading the issues a Session
//! is begun from, which its first Turn is told of.

use std::{collections::HashSet, time::Duration};

use super::SessionOperations;
use crate::{
    forge::Priority,
    issues::{IssueError, IssueTrackers, link_to},
    protocol::{
        IssueDetail, IssueErrorKind, IssueLinkRequest, IssueLinkSource, IssueRef,
        LinkSessionIssueRequest, MAX_ISSUES_STARTED_FROM, SessionId, SessionIssueLink,
        SessionTimestamp,
    },
    provider::IssueContext,
    sessions::IssueLinkError,
};

/// The Issue Trackers a Session's issues are read through, and the longest
/// its beginning waits on what they say: past that, it begins knowing what its
/// asker said of them.
#[derive(Clone)]
pub(super) struct IssueReads {
    pub(super) trackers: IssueTrackers,
    pub(super) budget: Duration,
}

/// What a Server reaching no Issue Tracker says of any issue.
fn no_tracker() -> IssueLinkError {
    IssueLinkError::Issue(IssueError::new(
        IssueErrorKind::NotConfigured,
        "this server reaches no issue tracker",
    ))
}

impl SessionOperations {
    /// Reads each of `requested` from its tracker, filling in its key, title
    /// and URL as the tracker has them, and answers what the Session's first
    /// Turn is told of them, one asked for twice left out the second time. An
    /// issue its tracker does not answer for in time
    /// is told of as its asker described it: a tracker's silence never keeps
    /// a Session from beginning.
    pub(super) async fn read_linked_issues(
        &self,
        requested: &mut Vec<IssueLinkRequest>,
    ) -> Result<Option<IssueContext>, IssueLinkError> {
        if requested.is_empty() {
            return Ok(None);
        }
        let mut named = HashSet::new();
        requested.retain(|request| named.insert(request.issue.normalized()));
        if requested.len() > MAX_ISSUES_STARTED_FROM {
            return Err(IssueLinkError::Issue(IssueError::new(
                IssueErrorKind::InvalidInput,
                format!("a session is started from {MAX_ISSUES_STARTED_FROM} issues at most"),
            )));
        }
        let IssueReads { trackers, budget } = self.issues.as_ref().ok_or_else(no_tracker)?;
        let source = IssueLinkSource::Created;
        let now = SessionTimestamp::now();
        let unread = requested
            .iter()
            .map(|request| trackers.unread_link(request, source, now))
            .collect::<Result<Vec<_>, _>>()
            .map_err(IssueLinkError::Issue)?;
        let details = futures_util::future::join_all(requested.iter().map(|request| async move {
            let read = trackers.detail(&request.issue, false, Priority::Interactive);
            match tokio::time::timeout(*budget, read).await {
                Ok(read) => read
                    .inspect_err(|error| {
                        tracing::info!("a Session begins without its issue's details: {error}");
                    })
                    .ok(),
                Err(_) => {
                    tracing::info!("a Session begins without its issue's details: not in time");
                    None
                }
            }
        }))
        .await;
        let mut told: Vec<(SessionIssueLink, Option<IssueDetail>)> = Vec::new();
        for ((request, unread), detail) in requested.iter_mut().zip(unread).zip(details) {
            let link = detail
                .as_ref()
                .map_or(unread, |detail| link_to(detail, source, now));
            *request = IssueLinkRequest {
                issue: link.issue.clone(),
                display_key: Some(link.display_key.clone()),
                title: Some(link.title.clone()),
                url: Some(link.url.clone()),
            };
            if !told
                .iter()
                .any(|(known, _)| known.issue.same_issue(&link.issue))
            {
                told.push((link, detail));
            }
        }
        let broker = self.settings.borrow().settings.broker.enabled;
        Ok(IssueContext::of(told, broker))
    }

    /// Links the issue `request` names to `session_id`, answering every link
    /// it holds after. The issue is read from its tracker, which must answer
    /// for it.
    pub(crate) async fn link_session_issue(
        &self,
        session_id: SessionId,
        request: LinkSessionIssueRequest,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        self.sessions.may_link_issues(session_id)?;
        let source = match request.source {
            IssueLinkSource::Unknown => IssueLinkSource::Manual,
            source => source,
        };
        let link = self
            .issues
            .as_ref()
            .ok_or_else(no_tracker)?
            .trackers
            .read_link(
                &request.link,
                source,
                SessionTimestamp::now(),
                Priority::Interactive,
            )
            .await
            .map_err(IssueLinkError::Issue)?;
        self.hold_issue_link(session_id, link).await
    }

    /// Links `filed`, an issue this Server just filed from `session_id`, to
    /// it: what its tracker answered the filing with is what the link says.
    pub(crate) async fn link_filed_issue(
        &self,
        session_id: SessionId,
        filed: &IssueDetail,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        self.sessions.may_link_issues(session_id)?;
        let link = link_to(filed, IssueLinkSource::Created, SessionTimestamp::now());
        self.hold_issue_link(session_id, link).await
    }

    async fn hold_issue_link(
        &self,
        session_id: SessionId,
        link: SessionIssueLink,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|error| IssueLinkError::Unrecorded(anyhow::anyhow!("{error}")))?;
        self.sessions.link_issue(session_id, link)
    }

    /// Takes the link to `issue` from `session_id`, answering every link it
    /// holds after.
    pub(crate) async fn unlink_session_issue(
        &self,
        session_id: SessionId,
        issue: &IssueRef,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        self.sessions.may_link_issues(session_id)?;
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|error| IssueLinkError::Unrecorded(anyhow::anyhow!("{error}")))?;
        self.sessions.unlink_issue(session_id, issue)
    }
}
