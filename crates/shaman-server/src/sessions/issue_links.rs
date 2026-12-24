//! A Session's Issue Links (ADR-0110): the issues a top-level Session is
//! about, held in its snapshot and summary, changed by a commit like any
//! other, and saved with the Session itself. A link names no Workspace, so
//! it stands however the Session Moves.
//! Which Sessions hold any, and how a change of them lands, is
//! [`links`](super::links)'s.

use crate::protocol::{
    IssueLinkSource, IssueLinkedSession, IssueLinkedSessionsEntry, IssueRef, SessionChange,
    SessionId, SessionIssueLink,
};
use crate::provider::IssueContext;

use super::{HoldsNoLinks, SessionStore, links::MOST_LINKS};

/// Why a Session's Issue Links could not be changed.
#[derive(Debug)]
pub(crate) enum IssueLinkError {
    SessionNotFound,
    /// The Session is a Subagent's, which holds no links.
    Subagent,
    /// The Session is a Sidekick's own, which holds no links.
    Sidekick,
    /// It links [`MOST_LINKS`] already.
    TooMany,
    /// The issue could not be read to link it, or the request names none.
    Issue(crate::issues::IssueError),
    /// The change could not be recorded.
    Unrecorded(anyhow::Error),
}

impl From<HoldsNoLinks> for IssueLinkError {
    fn from(refusal: HoldsNoLinks) -> Self {
        match refusal {
            HoldsNoLinks::SessionNotFound => Self::SessionNotFound,
            HoldsNoLinks::Subagent => Self::Subagent,
            HoldsNoLinks::Sidekick => Self::Sidekick,
        }
    }
}

impl IssueLinkError {
    /// What a reader is told of it.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::SessionNotFound => "Session does not exist on this server instance".into(),
            Self::Subagent => "A subagent's session holds no issue links: link its parent".into(),
            Self::Sidekick => "A sidekick's own session holds no issue links".into(),
            Self::TooMany => format!("A session links at most {MOST_LINKS} issues: unlink one"),
            Self::Issue(error) => error.message.clone(),
            Self::Unrecorded(error) => format!("The issue link could not be recorded: {error:#}"),
        }
    }
}

impl SessionStore {
    /// Whether `session_id` may hold Issue Links: it is a top-level Session,
    /// and not a Sidekick's own.
    pub(crate) fn may_link_issues(&self, session_id: SessionId) -> Result<(), IssueLinkError> {
        self.may_hold_links(session_id).map_err(Into::into)
    }

    /// Every issue `session_id` links, whether or not its history is held.
    pub(crate) fn issue_links(&self, session_id: SessionId) -> Vec<SessionIssueLink> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .map(|record| record.snapshot.linked_issues.clone())
            .unwrap_or_default()
    }

    /// Links `link` to `session_id`, whose history must be held, answering
    /// every link it holds after. An explicit link promotes a reference in
    /// place, keeping its original link time.
    pub(crate) fn link_issue(
        &self,
        session_id: SessionId,
        mut link: SessionIssueLink,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        self.may_link_issues(session_id)?;
        link.issue = link.issue.normalized();
        self.change_links(session_id, move |links| {
            if let Some(held) = links
                .iter_mut()
                .find(|held| held.issue.same_issue(&link.issue))
            {
                if held.source == IssueLinkSource::Referenced
                    && link.source == IssueLinkSource::Manual
                {
                    held.source = IssueLinkSource::Manual;
                    return Ok(true);
                }
                return Ok(false);
            }
            if links.len() >= MOST_LINKS {
                return Err(IssueLinkError::TooMany);
            }
            links.push(link);
            Ok(true)
        })
    }

    /// Takes the link to `issue` from `session_id`, whose history must be
    /// held, answering every link it holds after. An issue it does not link
    /// changes nothing.
    pub(crate) fn unlink_issue(
        &self,
        session_id: SessionId,
        issue: &IssueRef,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        self.may_link_issues(session_id)?;
        let issue = issue.clone();
        self.change_links(session_id, move |links| {
            let before = links.len();
            links.retain(|held| !held.issue.same_issue(&issue));
            Ok(links.len() != before)
        })
    }

    /// Changes `session_id`'s links as `change` does, committing and
    /// announcing them where it says it moved them.
    fn change_links(
        &self,
        session_id: SessionId,
        change: impl FnOnce(&mut Vec<SessionIssueLink>) -> Result<bool, IssueLinkError>,
    ) -> Result<Vec<SessionIssueLink>, IssueLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get(&session_id) else {
            return Err(IssueLinkError::SessionNotFound);
        };
        let mut links = record.snapshot.linked_issues.clone();
        if !change(&mut links)? {
            return Ok(links);
        }
        state
            .commit_links(
                &self.storage,
                session_id,
                SessionChange::LinkedIssuesChanged {
                    linked_issues: links.clone(),
                },
            )
            .map_err(IssueLinkError::Unrecorded)?;
        Ok(links)
    }

    /// The top-level Sessions linking each of `issues`, in the order asked.
    pub(crate) fn sessions_linking(&self, issues: &[IssueRef]) -> Vec<IssueLinkedSessionsEntry> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        issues
            .iter()
            .map(|issue| {
                let mut sessions = state
                    .sessions
                    .iter()
                    .filter_map(|(session_id, record)| {
                        let link = record
                            .snapshot
                            .linked_issues
                            .iter()
                            .find(|link| link.issue.same_issue(issue))?;
                        Some(IssueLinkedSession {
                            session_id: *session_id,
                            title: record.snapshot.title.clone(),
                            source: link.source,
                            linked_at: link.linked_at,
                        })
                    })
                    .collect::<Vec<_>>();
                sessions.sort_by_key(|session| (session.linked_at, session.session_id.to_string()));
                IssueLinkedSessionsEntry {
                    issue: issue.normalized(),
                    sessions,
                }
            })
            .collect()
    }

    /// Owes `session_id`'s Agent `context` at the head of its first Turn.
    pub(crate) fn owe_issue_context(&self, session_id: SessionId, context: IssueContext) {
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&session_id)
        {
            record.owe_issue_context(context);
        }
    }
}
