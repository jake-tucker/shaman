//! Explicit issue and pull request references (ADR-0127). A target is
//! independent of the workspace in which its marker happens to be read.

use crate::{ForgeKind, IssueRef, IssueTrackerKind, PullRequestRef, TextSpan, WorkspaceId};
use serde::{Deserialize, Serialize};

pub const COMPOSER_REFERENCES_PATH: &str = "/v1/composer/references";

/// The most issues and pull requests one search suggests, which is as many as
/// a Server asks its forge for at once.
pub const MOST_REFERENCE_SUGGESTIONS: usize = 30;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceSearchRequest {
    pub workspace_id: WorkspaceId,
    /// The whole token including its optional repository qualifier.
    pub token: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceSearchResults {
    /// Primary repository, even when the search named another.
    pub host: String,
    pub repository: String,
    /// Hosts on which this server recognises a pasted GitHub page.
    pub hosts: Vec<String>,
    pub entries: Vec<ComposerReference>,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceBinding {
    pub span: TextSpan,
    pub target: ComposerReference,
}

/// Keep the tracker’s opaque key separate from a forge’s pull request number.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferenceItem {
    Issue {
        issue: Box<IssueRef>,
    },
    PullRequest {
        pull_request: Box<PullRequestRef>,
    },
    #[serde(other)]
    Unknown,
}

/// The full destination, including any deep link. Presentation metadata is
/// optional and may be withheld from a peer without forge access.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ComposerReference {
    pub item: ReferenceItem,
    pub display_key: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl ComposerReference {
    /// A possible page. Only the serving server can decide if the host is
    /// enabled, and which of its credentials may be used there.
    pub fn of_page(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https")
            || url.contains(['\\', '<', '>', '"'])
            || url.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let mut parts = rest.split(['?', '#']).next()?.split('/');
        let host = parts.next()?.to_owned();
        let repository = format!("{}/{}", parts.next()?, parts.next()?);
        let pull_request = match parts.next()? {
            "issues" => false,
            "pull" => true,
            _ => return None,
        };
        let digits = parts.next()?;
        if !digits.bytes().all(|c| c.is_ascii_digit())
            || parts
                .any(|part| matches!(part, "." | "..") || part.to_ascii_lowercase().contains("%2e"))
        {
            return None;
        }
        let named = PullRequestRef {
            forge: ForgeKind::GitHub,
            host,
            repository,
            number: digits.parse().ok()?,
        }
        .normalized()?;
        let mut target = Self::github(named, pull_request);
        target.url = url.into();
        Some(target)
    }

    pub fn github(named: PullRequestRef, pull_request: bool) -> Self {
        let display_key = format!("#{}", named.number);
        let item = if pull_request {
            ReferenceItem::PullRequest {
                pull_request: Box::new(named),
            }
        } else {
            ReferenceItem::Issue {
                issue: Box::new(IssueRef {
                    tracker: IssueTrackerKind::GitHub,
                    host: named.host,
                    site: String::new(),
                    scope: named.repository,
                    key: named.number.to_string(),
                    connection_id: None,
                }),
            }
        };
        let mut target = Self {
            item,
            display_key,
            url: String::new(),
            title: None,
            state: None,
        };
        target.url = target.page();
        target
    }

    pub fn matches_destination(&self) -> bool {
        Self::of_page(&self.url)
            .is_some_and(|page| page.item == self.item && page.display_key == self.display_key)
    }

    pub fn page(&self) -> String {
        match &self.item {
            ReferenceItem::Issue { issue } if issue.tracker == IssueTrackerKind::GitHub => format!(
                "https://{}/{}/issues/{}",
                issue.host, issue.scope, issue.key
            ),
            ReferenceItem::PullRequest { pull_request } => pull_request.page(),
            _ => self.url.clone(),
        }
    }

    pub fn location(&self) -> (&str, &str) {
        match &self.item {
            ReferenceItem::Issue { issue } => (&issue.host, &issue.scope),
            ReferenceItem::PullRequest { pull_request } => {
                (&pull_request.host, &pull_request.repository)
            }
            ReferenceItem::Unknown => ("", ""),
        }
    }

    pub fn github_number(&self) -> Option<u64> {
        match &self.item {
            ReferenceItem::Issue { issue } if issue.tracker == IssueTrackerKind::GitHub => {
                issue.key.parse().ok()
            }
            ReferenceItem::PullRequest { pull_request } => Some(pull_request.number),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self.item {
            ReferenceItem::Issue { .. } => "Issue",
            ReferenceItem::PullRequest { .. } => "Pull request",
            ReferenceItem::Unknown => "Reference",
        }
    }

    pub fn label(&self) -> String {
        format!("{}{}", self.location().1, self.display_key)
    }

    pub fn matches_marker(&self, marker: &str) -> bool {
        marker == self.display_key || marker == self.label()
    }

    pub fn issue_ref(&self) -> Option<&IssueRef> {
        match &self.item {
            ReferenceItem::Issue { issue } => Some(issue),
            _ => None,
        }
    }

    pub fn pull_request_ref(&self) -> Option<&PullRequestRef> {
        match &self.item {
            ReferenceItem::PullRequest { pull_request } => Some(pull_request),
            _ => None,
        }
    }
}

/// A refresh or redaction of presentation metadata does not change the
/// identity of a prompt being retried.
pub fn same_references(a: &[ReferenceBinding], b: &[ReferenceBinding]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.span == y.span && x.target.url == y.target.url)
}
