//! The acts on a Session's Issue Links (ADR-0110): linking an issue to a
//! top-level Session, taking a link away, and reading the issues a Session
//! is begun from, which its first Turn is told of.

use std::time::Duration;

use super::SessionOperations;
use crate::{
    forge::Priority,
    issues::{
        check_named, issue_link,
        preamble::{PreambleIssue, preamble},
    },
    protocol::{
        IssueLinkRequest, IssueLinkSource, IssueRef, LinkSessionIssueRequest, SessionId,
        SessionIssueLink, SessionTimestamp,
    },
    provider::IssueContext,
    sessions::IssueLinkError,
};

/// The longest a Session's beginning waits on what the issues it is begun
/// from say: past it, the Session begins knowing what its asker said of them.
const ISSUE_READ_BUDGET: Duration = Duration::from_secs(8);

impl SessionOperations {
    /// Reads each of `requested` from its tracker, filling in what its asker
    /// left out of its key, title and URL, and answers what the Session's
    /// first Turn is told of them. An issue its tracker does not answer for
    /// in time is told of as its asker described it: a tracker's silence
    /// never keeps a Session from beginning.
    pub(super) async fn read_linked_issues(
        &self,
        requested: &mut [IssueLinkRequest],
    ) -> Result<Option<IssueContext>, IssueLinkError> {
        for request in &*requested {
            check_named(&request.issue).map_err(IssueLinkError::Issue)?;
        }
        let Some(issues) = self.issues.as_ref().filter(|_| !requested.is_empty()) else {
            return Ok(None);
        };
        let details = futures_util::future::join_all(requested.iter().map(|request| async move {
            let read = issues.detail(&request.issue, false, Priority::Interactive);
            match tokio::time::timeout(ISSUE_READ_BUDGET, read).await {
                Ok(read) => read
                    .inspect_err(|error| {
                        tracing::info!("a Session begins without its issue's details: {error}");
                    })
                    .ok(),
                Err(_) => None,
            }
        }))
        .await;
        let mut told: Vec<PreambleIssue> = Vec::with_capacity(requested.len());
        for (request, detail) in requested.iter_mut().zip(details) {
            let link = issue_link(
                request,
                detail.as_ref(),
                IssueLinkSource::Created,
                SessionTimestamp::now(),
            );
            request.display_key = Some(link.display_key.clone());
            request.title = Some(link.title.clone());
            request.url = Some(link.url.clone());
            if !told
                .iter()
                .any(|known| known.link.issue.same_issue(&link.issue))
            {
                told.push(PreambleIssue { link, detail });
            }
        }
        let broker = self.settings.borrow().settings.broker.enabled;
        Ok(preamble(&told, broker).map(|text| IssueContext { text }))
    }

    /// Links the issue `request` names to `session_id`, answering every link
    /// it holds after. What the request leaves out of the issue's key, title
    /// and URL is read from its tracker.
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
        let now = SessionTimestamp::now();
        let link = match &self.issues {
            Some(issues) => issues
                .read_link(&request.link, source, now, Priority::Interactive)
                .await
                .map_err(IssueLinkError::Issue)?,
            None => {
                check_named(&request.link.issue).map_err(IssueLinkError::Issue)?;
                issue_link(&request.link, None, source, now)
            }
        };
        self.hydrate(session_id)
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
        self.hydrate(session_id)
            .await
            .map_err(|error| IssueLinkError::Unrecorded(anyhow::anyhow!("{error}")))?;
        self.sessions.unlink_issue(session_id, issue)
    }
}
