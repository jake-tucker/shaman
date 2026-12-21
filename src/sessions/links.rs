//! What a Session's links are held by, whatever they name — an issue
//! (ADR-0110) or a pull request: which Sessions hold any, and how a change of
//! them lands.
//!
//! Only a top-level Session holds links: a Subagent's Session, here or a
//! Peer's, is part of the work its parent's links already name, and a
//! Sidekick's own Session works across Shaman rather than on any one thing.

use crate::protocol::{
    Activity, ActivityId, ComposerReference, IssueLinkSource, Prompt, PullRequestLinkSource,
    SessionCatalogChange, SessionChange, SessionId, SessionIssueLink, SessionPullRequestLink,
    SessionUpdate, TurnId,
};

use super::{SessionStore, SessionStoreState};

/// The most pull requests, and the most issues, one Session links: each is
/// kept, told every reader, and read again by whatever follows it.
pub(crate) const MOST_LINKS: usize = 100;

/// Why a Session holds no links.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HoldsNoLinks {
    SessionNotFound,
    /// It is a Subagent's.
    Subagent,
    /// It is a Sidekick's own.
    Sidekick,
}

impl SessionStore {
    /// Whether `session_id` may hold links.
    pub(crate) fn may_hold_links(&self, session_id: SessionId) -> Result<(), HoldsNoLinks> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .may_hold_links(session_id)
    }
}

impl SessionStoreState {
    /// Only delivery of the user's own prompts can cause a link (ADR-0127).
    /// Commit any warning with those messages, once even if several lookups
    /// failed. A continuation may take several steers in one delivery.
    pub(super) fn commit_delivery(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        turn_id: TurnId,
        prompts: &[Prompt],
        mut changes: Vec<SessionChange>,
    ) -> anyhow::Result<()> {
        let mut targets = prompts
            .iter()
            .filter(|prompt| prompt.author.is_none())
            .flat_map(|prompt| prompt.references.iter().map(|binding| &binding.target))
            .peekable();
        if targets.peek().is_some() && self.may_hold_links(session_id).is_ok() {
            self.link_references(session_id, turn_id, targets, &mut changes);
        }
        let update = self.commit(storage, session_id, changes)?;
        self.announce_links(update);
        Ok(())
    }

    /// Metadata comes from the serving server's lookup at admission. The
    /// links already held and the space left for new ones are decided here,
    /// under the lock, since either may have changed while a prompt waited.
    fn link_references<'a>(
        &mut self,
        session_id: SessionId,
        turn_id: TurnId,
        targets: impl Iterator<Item = &'a ComposerReference>,
        changes: &mut Vec<SessionChange>,
    ) {
        let linked_at = self.next_timestamp();
        let snapshot = &self.sessions[&session_id].snapshot;
        let mut linked_issues = snapshot.linked_issues.clone();
        let mut linked_pull_requests = snapshot.linked_pull_requests.clone();
        let mut unread = false;
        let mut full = false;
        for target in targets {
            if let Some(issue) = target.issue_ref() {
                if linked_issues
                    .iter()
                    .any(|link| link.issue.same_issue(issue))
                {
                    continue;
                }
                let Some(title) = &target.title else {
                    unread = true;
                    continue;
                };
                if linked_issues.len() >= MOST_LINKS {
                    full = true;
                    continue;
                }
                linked_issues.push(SessionIssueLink {
                    issue: issue.normalized(),
                    display_key: target.display_key.clone(),
                    title: title.clone(),
                    url: target.page(),
                    source: IssueLinkSource::Referenced,
                    linked_at,
                });
            } else if let Some(pull_request) =
                target.pull_request_ref().and_then(|pr| pr.normalized())
            {
                if linked_pull_requests
                    .iter()
                    .any(|link| link.pull_request.same_as(&pull_request))
                {
                    continue;
                }
                if target.title.is_none() {
                    unread = true;
                    continue;
                }
                if linked_pull_requests.len() >= MOST_LINKS {
                    full = true;
                    continue;
                }
                linked_pull_requests.push(SessionPullRequestLink {
                    url: Some(pull_request.page()),
                    pull_request,
                    source: PullRequestLinkSource::Referenced,
                    linked_at,
                    snapshot: None,
                    watch: None,
                });
            }
        }
        if linked_issues.len() != snapshot.linked_issues.len() {
            changes.push(SessionChange::LinkedIssuesChanged { linked_issues });
        }
        if linked_pull_requests.len() != snapshot.linked_pull_requests.len() {
            changes.push(SessionChange::LinkedPullRequestsChanged {
                linked_pull_requests,
            });
        }
        let reason = match (unread, full) {
            (true, true) => format!(
                "Some details were unavailable and the session reached its limit of {MOST_LINKS} links per kind."
            ),
            (true, false) => "Their details were unavailable.".to_owned(),
            (false, true) => {
                format!("The session reached its limit of {MOST_LINKS} links per kind.")
            }
            (false, false) => return,
        };
        changes.push(SessionChange::ActivityAdded {
            activity: Activity::Status {
                id: ActivityId::new(),
                turn_id,
                text: format!(
                    "Shaman could not link some references. {reason} Their URLs remain in the prompt."
                ),
            },
        });
    }

    pub(super) fn may_hold_links(&self, session_id: SessionId) -> Result<(), HoldsNoLinks> {
        let session = &self
            .sessions
            .get(&session_id)
            .ok_or(HoldsNoLinks::SessionNotFound)?
            .snapshot
            .session;
        if session.is_subagent() {
            return Err(HoldsNoLinks::Subagent);
        }
        if self
            .sidekick_workspace
            .as_ref()
            .is_some_and(|sidekick| sidekick.is_sidekicks(session))
        {
            return Err(HoldsNoLinks::Sidekick);
        }
        Ok(())
    }

    /// Commits `change`, which carries every link of one kind `session_id`
    /// holds from now on, as the Session's own, and tells every reader listing
    /// it. Its next save replaces them in the same transaction that writes
    /// the Session.
    pub(super) fn commit_links(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        change: SessionChange,
    ) -> anyhow::Result<()> {
        let update = self
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| anyhow::anyhow!("Session does not exist on this server instance"))?
            .commit_derived(storage, session_id, vec![change])?;
        self.announce_links(update);
        Ok(())
    }

    fn announce_links(&mut self, update: SessionUpdate) {
        let session_id = update.session_id;
        for change in update.changes {
            self.publish_catalog_change(match change {
                SessionChange::LinkedIssuesChanged { linked_issues } => {
                    SessionCatalogChange::LinkedIssuesChanged {
                        session_id,
                        linked_issues,
                    }
                }
                SessionChange::LinkedPullRequestsChanged {
                    linked_pull_requests,
                } => SessionCatalogChange::LinkedPullRequestsChanged {
                    session_id,
                    linked_pull_requests,
                },
                _ => continue,
            });
        }
    }
}
