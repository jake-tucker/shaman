//! What a reader that may not read GitHub here is told of what a Session links
//! and of a branch's pull request (ADR-0114): which issues and pull requests
//! a Session links, as it links them, and nothing GitHub said of any of them —
//! no title, state, check, nor whether a branch has a pull request.

use crate::{
    SessionCatalogChange, SessionChange, SessionIssueLink, SessionPullRequestLink, SessionSnapshot,
    SessionSummary, SessionUpdate, SessionWatches, WatchKind, WatchSummary,
};

impl SessionPullRequestLink {
    /// The link as such a reader is told of it: which pull request, its page,
    /// who linked it and when, and whether it is watched, and nothing read of
    /// it.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        self.snapshot = None;
        if let Some(watch) = &mut self.watch {
            watch.checks_pending = None;
            watch.last_checked_at = None;
        }
        self
    }
}

impl SessionIssueLink {
    /// The link as such a reader is told of it: which issue, by its key in
    /// place of the title its tracker gave it.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        self.title.clone_from(&self.display_key);
        self
    }
}

fn links_without_forge(
    issues: &mut Vec<SessionIssueLink>,
    pull_requests: &mut Vec<SessionPullRequestLink>,
) {
    *issues = std::mem::take(issues)
        .into_iter()
        .map(SessionIssueLink::without_forge)
        .collect();
    *pull_requests = std::mem::take(pull_requests)
        .into_iter()
        .map(SessionPullRequestLink::without_forge)
        .collect();
}

impl SessionSummary {
    /// The summary as such a reader is told of it.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        links_without_forge(&mut self.linked_issues, &mut self.linked_pull_requests);
        self
    }
}

/// A reader can still distinguish registrations by ID and start time and
/// stop one. A search may have learned even the run URL from GitHub.
impl SessionWatches {
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        self.detail = None;
        for watch in &mut self.watches {
            if watch.kind != WatchKind::PullRequest {
                watch.description = "Workflow run".into();
                watch.status = "Watching".into();
                watch.url = None;
            }
        }
        self
    }
}

fn watches_without_forge(watches: &mut [WatchSummary]) {
    for watch in watches {
        if matches!(watch.kind, WatchKind::WorkflowRun | WatchKind::Unknown) {
            watch.description = "Watching workflow run".into();
        }
    }
}

fn withhold_reference_details(references: &mut [crate::ReferenceBinding]) {
    for binding in references {
        binding.target.title = None;
        binding.target.state = None;
    }
}

impl crate::Prompt {
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        withhold_reference_details(&mut self.references);
        self
    }
}

impl SessionSnapshot {
    /// The Session as such a reader is told of it.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        links_without_forge(&mut self.linked_issues, &mut self.linked_pull_requests);
        for prompt in &mut self.prompts {
            withhold_reference_details(&mut prompt.references);
        }
        for message in &mut self.messages {
            withhold_reference_details(&mut message.references);
        }
        watches_without_forge(&mut self.watches);
        self
    }
}

impl SessionUpdate {
    /// The update as such a reader is told of it.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        self.changes = self
            .changes
            .into_iter()
            .map(SessionChange::without_forge)
            .collect();
        self
    }
}

impl SessionChange {
    /// The change as such a reader is told of it.
    #[must_use]
    pub fn without_forge(self) -> Self {
        match self {
            Self::PromptAdded { prompt } => Self::PromptAdded {
                prompt: prompt.without_forge(),
            },
            Self::MessageAdded { mut message } => {
                withhold_reference_details(&mut message.references);
                Self::MessageAdded { message }
            }
            Self::SessionWatchesChanged { mut watches } => {
                watches_without_forge(&mut watches);
                Self::SessionWatchesChanged { watches }
            }
            Self::LinkedIssuesChanged { linked_issues } => Self::LinkedIssuesChanged {
                linked_issues: linked_issues
                    .into_iter()
                    .map(SessionIssueLink::without_forge)
                    .collect(),
            },
            Self::LinkedPullRequestsChanged {
                linked_pull_requests,
            } => Self::LinkedPullRequestsChanged {
                linked_pull_requests: linked_pull_requests
                    .into_iter()
                    .map(SessionPullRequestLink::without_forge)
                    .collect(),
            },
            change => change,
        }
    }
}

impl SessionCatalogChange {
    /// The change as such a reader is told of it. Which pull request a branch
    /// has is GitHub's to say alone, so that change is passed over, as one of
    /// a kind the reader does not know is, keeping the catalog's revisions in
    /// step.
    #[must_use]
    pub fn without_forge(self) -> Self {
        match self {
            Self::BranchPullRequestChanged { .. } => Self::Unknown,
            Self::LinkedIssuesChanged {
                session_id,
                linked_issues,
            } => Self::LinkedIssuesChanged {
                session_id,
                linked_issues: linked_issues
                    .into_iter()
                    .map(SessionIssueLink::without_forge)
                    .collect(),
            },
            Self::LinkedPullRequestsChanged {
                session_id,
                linked_pull_requests,
            } => Self::LinkedPullRequestsChanged {
                session_id,
                linked_pull_requests: linked_pull_requests
                    .into_iter()
                    .map(SessionPullRequestLink::without_forge)
                    .collect(),
            },
            change => change,
        }
    }
}

impl crate::SessionListing {
    /// The listing as such a reader is told of it.
    #[must_use]
    pub fn without_forge(self) -> Self {
        Self(
            self.0
                .into_iter()
                .map(|item| match item {
                    crate::SessionListItem::Readable(summary) => {
                        crate::SessionListItem::Readable(Box::new(summary.without_forge()))
                    }
                    unreadable => unreadable,
                })
                .collect(),
        )
    }
}

impl crate::SnapshotWithSummary {
    /// The Session and its summary as such a reader is told of them.
    #[must_use]
    pub fn without_forge(self) -> Self {
        Self {
            snapshot: self.snapshot.without_forge(),
            summary: self.summary.without_forge(),
        }
    }
}

impl crate::GitActionEvent {
    /// The event as a reader that may not read GitHub here is told of it: a
    /// pull request opened, or found open, by which it is and its page, and
    /// nothing GitHub said of it — its title, the branch it merges into, or
    /// whether it is a draft.
    #[must_use]
    pub fn without_forge(mut self) -> Self {
        if let crate::GitActionEventKind::ActionFinished { outcome }
        | crate::GitActionEventKind::ActionFailed { outcome } = &mut self.event
            && let Some(pr) = &mut outcome.pr
        {
            pr.title = format!("{}#{}", pr.pull_request.repository, pr.pull_request.number);
            pr.base_branch = String::new();
            pr.is_draft = false;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        BranchPullRequestStatus, IssueLinkSource, IssueRef, IssueTrackerKind, RepositoryId,
        SessionCatalogChange, SessionId, SessionIssueLink, SessionTimestamp,
    };

    #[test]
    fn a_peer_can_stop_a_workflow_watch_without_learning_what_github_said() {
        use crate::{ServerWatchSummary, SessionChange, SessionWatches, WatchKind, WatchSummary};
        let started_at = SessionTimestamp(2);
        let kind = WatchKind::WorkflowRun;
        let description = "Deploy private branch".to_owned();
        let list = SessionWatches {
            watches: vec![ServerWatchSummary {
                id: "run-2".into(),
                description: description.clone(),
                status: "Approval required for private environment".into(),
                url: Some("https://github.com/private/repo/actions/runs/4".into()),
                started_at,
                kind,
            }],
            detail: Some("private result".into()),
        }
        .without_forge();
        assert_eq!(list.watches[0].id, "run-2");
        assert_eq!(list.watches[0].started_at, started_at);
        let change = SessionChange::SessionWatchesChanged {
            watches: vec![WatchSummary {
                description,
                started_at,
                kind,
                subagent: false,
            }],
        }
        .without_forge();
        let told = serde_json::to_string(&(list, change)).unwrap();
        assert!(!told.contains("private"), "{told}");
    }

    /// Which pull request a branch has is passed over, keeping the catalog's
    /// revisions in step, and an issue is told by its key alone.
    #[test]
    fn a_reader_that_may_not_read_github_is_told_links_and_nothing_github_said() {
        let branch = SessionCatalogChange::BranchPullRequestChanged {
            status: BranchPullRequestStatus {
                repository_id: RepositoryId("r".into()),
                branch: "fix".into(),
                pull_request: None,
                checked_at: SessionTimestamp(1),
                problem: None,
            },
        };
        assert_eq!(branch.without_forge(), SessionCatalogChange::Unknown);
        let issue = SessionIssueLink {
            issue: IssueRef {
                tracker: IssueTrackerKind::GitHub,
                host: "github.com".into(),
                site: String::new(),
                scope: "acme/widget".into(),
                key: "8".into(),
                connection_id: None,
            },
            display_key: "acme/widget#8".into(),
            title: "Rotate the vault key".into(),
            url: "https://github.com/acme/widget/issues/8".into(),
            source: IssueLinkSource::Manual,
            linked_at: SessionTimestamp(1),
        };
        let told = SessionCatalogChange::LinkedIssuesChanged {
            session_id: SessionId::new(),
            linked_issues: vec![issue],
        }
        .without_forge();
        let SessionCatalogChange::LinkedIssuesChanged { linked_issues, .. } = told else {
            panic!("the change stands");
        };
        assert_eq!(linked_issues[0].title, "acme/widget#8");
    }

    /// A pull request a git action opened is told by which it is alone.
    #[test]
    fn a_pull_request_a_git_action_opened_is_told_by_which_it_is_alone() {
        use crate::{
            ForgeKind, GitActionEvent, GitActionEventKind, GitActionOutcome, GitPullRequestOutcome,
            PullRequestRef,
        };
        let opened = GitActionEvent {
            seq: 4,
            at: SessionTimestamp(1),
            event: GitActionEventKind::ActionFinished {
                outcome: Box::new(GitActionOutcome {
                    branch: None,
                    commit: None,
                    push: None,
                    pr: Some(GitPullRequestOutcome {
                        pull_request: PullRequestRef {
                            forge: ForgeKind::GitHub,
                            host: "github.com".into(),
                            repository: "acme/widget".into(),
                            number: 7,
                        },
                        url: "https://github.com/acme/widget/pull/7".into(),
                        title: "Rotate the vault key".into(),
                        base_branch: "release".into(),
                        is_draft: true,
                        already_open: true,
                        linked: true,
                        copy: None,
                    }),
                    failed_phase: None,
                    error: None,
                }),
            },
        };
        let told = serde_json::to_string(&opened.without_forge()).unwrap();
        assert!(told.contains("acme/widget#7"), "{told}");
        assert!(told.contains("/pull/7"), "{told}");
        for withheld in ["Rotate the vault key", "release", "\"is_draft\":true"] {
            assert!(!told.contains(withheld), "{withheld}: {told}");
        }
    }

    #[test]
    fn a_message_reference_keeps_its_destination_but_withholds_what_github_said() {
        use crate::{
            ComposerReference, Message, MessageId, MessageRole, MessageStatus, ReferenceBinding,
            SessionChange, TurnId,
        };
        let mut target =
            ComposerReference::of_page("https://github.com/acme/app/issues/7").unwrap();
        target.title = Some("Private title".into());
        target.state = Some("open".into());
        let change = SessionChange::MessageAdded {
            message: Message {
                id: MessageId::new(),
                turn_id: TurnId::new(),
                role: MessageRole::User,
                content: "#7".into(),
                status: MessageStatus::Completed,
                model: None,
                references: vec![ReferenceBinding {
                    span: (0..2).into(),
                    target,
                }],
                skill_invocations: vec![],
                attachments: vec![],
                pictures: vec![],
                truncated: false,
                author: None,
            },
        };
        let SessionChange::MessageAdded { message } = change.without_forge() else {
            panic!()
        };
        let reference = &message.references[0].target;
        assert_eq!(reference.url, "https://github.com/acme/app/issues/7");
        assert_eq!(reference.title, None);
        assert_eq!(reference.state, None);
    }
}
