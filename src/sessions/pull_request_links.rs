//! The pull requests each Session links (Pull Request Links): linked by
//! something done — a person, the Session's own Agent, the Session creating
//! one, or the Session being begun to work on one checked out — and never by
//! a branch merely seen. A link belongs to its Session wherever it Moves,
//! carries what was last read of its pull request, and is stored behind the
//! Session's own save whenever it changes.

use crate::protocol::{
    PullRequestRef, PullRequestSnapshot, SessionCatalogChange, SessionChange, SessionId,
    SessionPullRequestLink,
};

use super::SessionStore;

/// Why a Session could not link, or unlink, a pull request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PullRequestLinkError {
    SessionNotFound,
    /// A Subagent's Session links nothing: its top-level Session does.
    SubagentSession,
    /// The pull request is named by no host and `owner/name` a link may
    /// hold.
    InvalidPullRequest,
    Storage,
}

/// `links` with `link` among them, in place of one naming the same pull
/// request, its pull request normalized and its snapshot kept where it
/// brings none.
fn with_link(
    mut links: Vec<SessionPullRequestLink>,
    mut link: SessionPullRequestLink,
) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
    link.pull_request = link
        .pull_request
        .normalized()
        .ok_or(PullRequestLinkError::InvalidPullRequest)?;
    match links
        .iter_mut()
        .find(|held| held.pull_request.same_as(&link.pull_request))
    {
        Some(held) => {
            if link.snapshot.is_none() {
                link.snapshot = held.snapshot.take();
            }
            if link.url.is_none() {
                link.url = held.url.take();
            }
            // A link stands from when it was first made, whatever made it
            // again.
            link.linked_at = held.linked_at;
            link.source = held.source;
            *held = link;
        }
        None => links.push(link),
    }
    Ok(links)
}

/// The links a Session begins with, as its creation asked for them: each
/// normalized, once, and stamped as linked at `now`. One no link may hold is
/// passed over.
pub(crate) fn beginning_links(
    asked: &[SessionPullRequestLink],
    now: crate::protocol::SessionTimestamp,
) -> Vec<SessionPullRequestLink> {
    let mut links = Vec::new();
    for link in asked {
        let mut link = link.clone();
        link.linked_at = now;
        if let Ok(with) = with_link(std::mem::take(&mut links), link.clone()) {
            links = with;
        } else {
            tracing::warn!(
                "a Session was begun with a pull request no link may hold; it is not linked"
            );
        }
    }
    links
}

impl SessionStore {
    /// Links `link`'s pull request to `session_id`, or refreshes the link it
    /// has to it, answering every link the Session has after.
    pub(crate) fn link_pull_request(
        &self,
        session_id: SessionId,
        mut link: SessionPullRequestLink,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let now = state.next_timestamp();
        let held = match state.sessions.get(&session_id) {
            None => return Err(PullRequestLinkError::SessionNotFound),
            Some(record) if record.snapshot.session.is_subagent() => {
                return Err(PullRequestLinkError::SubagentSession);
            }
            Some(record) => record.snapshot.linked_pull_requests.clone(),
        };
        link.linked_at = now;
        let links = with_link(held.clone(), link)?;
        if links == held {
            return Ok(links);
        }
        state.change_links(&self.storage, session_id, links)
    }

    /// Unlinks `pull_request` from `session_id`, answering every link the
    /// Session has after. Unlinking one it does not link changes nothing.
    pub(crate) fn unlink_pull_request(
        &self,
        session_id: SessionId,
        pull_request: &PullRequestRef,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let held = match state.sessions.get(&session_id) {
            None => return Err(PullRequestLinkError::SessionNotFound),
            Some(record) if record.snapshot.session.is_subagent() => {
                return Err(PullRequestLinkError::SubagentSession);
            }
            Some(record) => record.snapshot.linked_pull_requests.clone(),
        };
        let links = held
            .iter()
            .filter(|link| !link.pull_request.same_as(pull_request))
            .cloned()
            .collect::<Vec<_>>();
        if links.len() == held.len() {
            return Ok(held);
        }
        state.change_links(&self.storage, session_id, links)
    }

    /// Records `snapshot`, just read of `pull_request` at `url`, on every
    /// Session linking it whose link says otherwise of it: what moves no
    /// field but when it was read is neither written nor announced.
    pub(crate) fn record_pull_request_snapshot(
        &self,
        pull_request: &PullRequestRef,
        url: Option<&str>,
        snapshot: &PullRequestSnapshot,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let changed = state
            .sessions
            .iter()
            .filter_map(|(session_id, record)| {
                let links = &record.snapshot.linked_pull_requests;
                let at = links
                    .iter()
                    .position(|link| link.pull_request.same_as(pull_request))?;
                let held = &links[at];
                let moved = held
                    .snapshot
                    .as_ref()
                    .is_none_or(|held| held.differs_from(snapshot))
                    || url.is_some_and(|url| held.url.as_deref() != Some(url));
                moved.then(|| {
                    let mut links = links.clone();
                    links[at].snapshot = Some(snapshot.clone());
                    if let Some(url) = url {
                        links[at].url = Some(url.to_owned());
                    }
                    (*session_id, links)
                })
            })
            .collect::<Vec<_>>();
        for (session_id, links) in changed {
            if let Err(error) = state.change_links(&self.storage, session_id, links) {
                tracing::warn!(%session_id, ?error, "a pull request's snapshot was not recorded");
            }
        }
    }

    /// Every Session held here linking `pull_request`.
    pub(crate) fn sessions_linking(&self, pull_request: &PullRequestRef) -> Vec<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut sessions = state
            .sessions
            .iter()
            .filter(|(_, record)| {
                record
                    .summary
                    .linked_pull_requests
                    .iter()
                    .any(|link| link.pull_request.same_as(pull_request))
            })
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>();
        sessions.sort_by_key(ToString::to_string);
        sessions
    }

    /// The pull requests `session_id` links.
    pub(crate) fn linked_pull_requests(
        &self,
        session_id: SessionId,
    ) -> Option<Vec<SessionPullRequestLink>> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .map(|record| record.summary.linked_pull_requests.clone())
    }

    /// Has `session_id`'s next Turn — its first, where it has none yet —
    /// carry `report` at its head.
    pub(crate) fn hold_first_turn_report(
        &self,
        session_id: SessionId,
        report: crate::provider::Report,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let Some(record) = state.sessions.get_mut(&session_id)
            && record.snapshot.turns.is_empty()
        {
            record.held_reports.push_back(report);
        }
    }
}

impl super::SessionStoreState {
    /// Has `session_id` link `links`, in place of what it linked: committed
    /// as the Session's own change, stored behind its save, and announced
    /// to every reader listing it.
    fn change_links(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        links: Vec<SessionPullRequestLink>,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(PullRequestLinkError::SessionNotFound)?;
        record
            .commit_derived(
                storage,
                session_id,
                vec![SessionChange::LinkedPullRequestsChanged {
                    linked_pull_requests: links.clone(),
                }],
            )
            .map_err(|_| PullRequestLinkError::Storage)?;
        let save = record.take_save().ok().flatten();
        storage.save_pull_request_links(save, session_id, links.clone());
        self.publish_catalog_change(SessionCatalogChange::LinkedPullRequestsChanged {
            session_id,
            linked_pull_requests: links.clone(),
        });
        Ok(links)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ForgeKind, PullRequestLinkSource, SessionTimestamp};

    fn link(
        repository: &str,
        number: u64,
        source: PullRequestLinkSource,
    ) -> SessionPullRequestLink {
        SessionPullRequestLink {
            pull_request: PullRequestRef {
                forge: ForgeKind::GitHub,
                host: "GitHub.com".into(),
                repository: repository.into(),
                number,
            },
            url: None,
            source,
            linked_at: SessionTimestamp(5),
            snapshot: None,
        }
    }

    #[test]
    fn a_pull_request_is_linked_once_whatever_its_case() {
        let links = beginning_links(
            &[
                link("Octo/Repo", 7, PullRequestLinkSource::Checkout),
                link("octo/repo", 7, PullRequestLinkSource::Manual),
                link("octo/repo", 8, PullRequestLinkSource::Manual),
                link("not-a-repository", 9, PullRequestLinkSource::Manual),
            ],
            SessionTimestamp(10),
        );
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].pull_request.repository, "octo/repo");
        assert_eq!(links[0].pull_request.host, "github.com");
        // The first link stands, from when it was first made.
        assert_eq!(links[0].source, PullRequestLinkSource::Checkout);
        assert_eq!(links[0].linked_at, SessionTimestamp(10));
        assert_eq!(links[1].pull_request.number, 8);
    }
}
