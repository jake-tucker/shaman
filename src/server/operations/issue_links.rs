//! The acts on a Session's Issue Links (ADR-0110): linking an issue to a
//! top-level Session, taking a link away, and reading the issues a Session
//! is begun from, which its first Turn is told of.

use std::time::Duration;

use super::SessionOperations;
use crate::{
    forge::Priority,
    issues::preamble::{PreambleIssue, preamble},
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
    /// in time is told of as its asker described it.
    pub(super) async fn read_linked_issues(
        &self,
        requested: &mut [IssueLinkRequest],
    ) -> Option<IssueContext> {
        let issues = self.issues.as_ref()?;
        let reads = requested.iter().map(|request| {
            let issue = request.issue.normalized();
            async move {
                tokio::time::timeout(
                    ISSUE_READ_BUDGET,
                    issues.detail(&issue, false, Priority::Interactive),
                )
                .await
                .ok()
                .and_then(Result::ok)
            }
        });
        let details = futures_util::future::join_all(reads).await;
        let mut told = Vec::with_capacity(requested.len());
        for (request, detail) in requested.iter_mut().zip(details) {
            if let Some(detail) = &detail {
                let summary = &detail.summary;
                request
                    .display_key
                    .get_or_insert_with(|| summary.display_key.clone());
                request.title.get_or_insert_with(|| summary.title.clone());
                request.url.get_or_insert_with(|| summary.url.clone());
            }
            let issue = request.issue.normalized();
            if told
                .iter()
                .any(|known: &PreambleIssue| known.link.issue.same_issue(&issue))
            {
                continue;
            }
            told.push(PreambleIssue {
                link: SessionIssueLink {
                    display_key: request
                        .display_key
                        .clone()
                        .unwrap_or_else(|| crate::issues::default_display_key(&issue)),
                    title: request.title.clone().unwrap_or_default(),
                    url: request.url.clone().unwrap_or_default(),
                    issue,
                    source: IssueLinkSource::Created,
                    linked_at: SessionTimestamp(0),
                },
                detail,
            });
        }
        let broker = self.settings.borrow().settings.broker.enabled;
        preamble(&told, broker).map(|text| IssueContext { text })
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
        self.hydrate(session_id)
            .await
            .map_err(|error| IssueLinkError::Unrecorded(anyhow::anyhow!("{error}")))?;
        let issue = request.link.issue.normalized();
        let (display_key, title, url) = match &self.issues {
            Some(issues) => {
                issues
                    .link_snapshot(&request.link, Priority::Interactive)
                    .await
            }
            None => (
                request
                    .link
                    .display_key
                    .clone()
                    .unwrap_or_else(|| crate::issues::default_display_key(&issue)),
                request.link.title.clone().unwrap_or_default(),
                request.link.url.clone().unwrap_or_default(),
            ),
        };
        let source = match request.source {
            IssueLinkSource::Unknown => IssueLinkSource::Manual,
            source => source,
        };
        self.sessions.link_issue(
            session_id,
            SessionIssueLink {
                issue,
                display_key,
                title,
                url,
                source,
                linked_at: SessionTimestamp::now(),
            },
        )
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
