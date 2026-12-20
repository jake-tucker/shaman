//! Explicit issue and pull request references (ADR-0127). A target is
//! independent of the workspace in which its marker happens to be read.

use crate::{ForgeKind, IssueRef, IssueTrackerKind, PullRequestRef, TextSpan, WorkspaceId};
use serde::{Deserialize, Serialize};

pub const COMPOSER_REFERENCES_PATH: &str = "/v1/composer/references";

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
    pub entries: Vec<ComposerReference>,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReferenceBinding {
    pub span: TextSpan,
    pub target: ComposerReference,
}

/// The full destination, including any deep link. Presentation metadata is
/// optional and may be withheld from a peer without forge access.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ComposerReference {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub pull_request: bool,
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
        Some(Self {
            host: named.host,
            repository: named.repository,
            number: named.number,
            pull_request,
            url: url.into(),
            title: None,
            state: None,
        })
    }

    pub fn matches_destination(&self) -> bool {
        Self::of_page(&self.url).is_some_and(|page| {
            page.pull_request == self.pull_request
                && page.number == self.number
                && page.host == self.host
                && page.repository.eq_ignore_ascii_case(&self.repository)
        })
    }

    pub fn page(&self) -> String {
        let path = if self.pull_request { "pull" } else { "issues" };
        format!(
            "https://{}/{}/{path}/{}",
            self.host, self.repository, self.number
        )
    }

    pub fn label(&self) -> String {
        format!("{}#{}", self.repository, self.number)
    }

    pub fn matches_marker(&self, marker: &str) -> bool {
        marker == self.label() || marker == format!("#{}", self.number)
    }

    pub fn issue_ref(&self) -> Option<IssueRef> {
        (!self.pull_request).then(|| IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: self.host.clone(),
            site: String::new(),
            scope: self.repository.clone(),
            key: self.number.to_string(),
            connection_id: None,
        })
    }

    pub fn pull_request_ref(&self) -> Option<PullRequestRef> {
        self.pull_request.then(|| PullRequestRef {
            forge: ForgeKind::GitHub,
            host: self.host.clone(),
            repository: self.repository.clone(),
            number: self.number,
        })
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
