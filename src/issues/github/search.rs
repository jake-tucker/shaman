//! Listing GitHub issues by `search(type: ISSUE)`.
//!
//! One Workspace's scopes are searched one by one, so each answers for
//! itself; many Workspaces' are searched together, up to
//! [`CHUNK_REPOSITORIES`] repositories of one host in each search, so a
//! cross-Workspace inbox costs a request per chunk rather than per
//! repository, and a chunk GitHub refuses fails alone. Each part of a
//! listing goes on from a cursor of its own, under an opaque key a Client
//! hands back as it was given.
//!
//! Nothing a person types is ever read as GitHub's search syntax: each word
//! is searched for as a quoted phrase, and each label as a quoted value, so
//! `repo:other/x` or `is:closed` typed as text finds those words rather than
//! widening the search.

use std::collections::BTreeMap;

use futures_util::future::join_all;
use serde_json::json;

use super::{GitHubIssues, capabilities, forge_error, parse, relationships};
use crate::{
    forge::{Cached, ForgeHost, Priority, cache::ttl},
    issues::{IssueError, IssueTrackers, ListGrouping, ListQuery},
    protocol::{
        IssueFilter, IssueListSort, IssueListState, IssueListing, IssueScopeRef, IssueSummary,
        IssueTrackerKind, IssueTrackerStanding,
    },
};

/// The most repositories one search reads.
pub const CHUNK_REPOSITORIES: usize = 50;

const SEARCH_QUERY: &str = "query IssueSearch($query: String!, $first: Int!, $after: String) { \
     viewer { login } \
     search(type: ISSUE, query: $query, first: $first, after: $after) { \
     pageInfo { hasNextPage endCursor } \
     nodes { __typename ... on Issue { SUMMARY } } } }";

/// `value` as a quoted search term: GitHub's search has no escape for a
/// double quote, so one is let go.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('"', ""))
}

/// A login as a qualifier's value: `@me` as GitHub reads it, a login as it
/// is, and anything else quoted so it qualifies nothing else.
fn person(value: &str) -> String {
    let value = value.trim();
    let login = value.strip_suffix("[bot]").unwrap_or(value);
    if value == "@me"
        || (!login.is_empty()
            && login
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    {
        value.to_owned()
    } else {
        quoted(value)
    }
}

/// The search finding the issues in `repositories` that `filter` keeps,
/// in the order it asks for.
pub fn search_query(repositories: &[&str], filter: &IssueFilter) -> String {
    let mut terms = vec!["is:issue".to_owned()];
    // Any other state — every one, or one this build does not know — is
    // listed whichever side it stands on.
    if filter.state == IssueListState::Open {
        terms.push("is:open".to_owned());
    } else if filter.state == IssueListState::Closed {
        terms.push("is:closed".to_owned());
    }
    terms.extend(
        repositories
            .iter()
            .filter(|repository| {
                repository.split_once('/').is_some_and(|(owner, name)| {
                    crate::forge::is_repository_word(owner)
                        && crate::forge::is_repository_word(name)
                })
            })
            .map(|repository| format!("repo:{repository}")),
    );
    terms.extend(
        filter
            .labels
            .iter()
            .filter(|label| !label.trim().is_empty())
            .map(|label| format!("label:{}", quoted(label.trim()))),
    );
    if let Some(assignee) = filter
        .assignee
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        terms.push(format!("assignee:{}", person(assignee)));
    }
    if let Some(author) = filter
        .author
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        terms.push(format!("author:{}", person(author)));
    }
    if let Some(mentioned) = filter
        .mentions
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        terms.push(format!("mentions:{}", person(mentioned)));
    }
    terms.push(
        match filter.sort {
            IssueListSort::Created => "sort:created-desc",
            IssueListSort::Updated | IssueListSort::Unknown => "sort:updated-desc",
        }
        .to_owned(),
    );
    terms.extend(
        filter
            .text
            .split_whitespace()
            .map(|word| word.replace('"', ""))
            .filter(|word| !word.is_empty())
            .map(|word| quoted(&word)),
    );
    terms.join(" ")
}

/// One part of a listing: the repositories of one host searched together,
/// under the key its cursor goes by.
struct Part {
    key: String,
    host: ForgeHost,
    scopes: Vec<IssueScopeRef>,
}

/// The parts `query` reads its scopes in.
fn parts(query: &ListQuery<'_>) -> Vec<Part> {
    let mut by_host: BTreeMap<String, Vec<IssueScopeRef>> = BTreeMap::new();
    for scope in query.scopes {
        by_host
            .entry(scope.host.clone())
            .or_default()
            .push(scope.clone());
    }
    let mut parts = Vec::new();
    for (host, scopes) in by_host {
        let Some(forge_host) = ForgeHost::parse(&host) else {
            continue;
        };
        match query.grouping {
            ListGrouping::PerScope => {
                for scope in scopes {
                    parts.push(Part {
                        key: format!("github:{host}:{}", scope.scope),
                        host: forge_host.clone(),
                        scopes: vec![scope],
                    });
                }
            }
            ListGrouping::Batched => {
                for chunk in scopes.chunks(CHUNK_REPOSITORIES) {
                    let joined = chunk
                        .iter()
                        .map(|scope| scope.scope.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    let digest = blake3::hash(joined.as_bytes()).to_hex();
                    parts.push(Part {
                        key: format!("github:{host}:{}", &digest[..16]),
                        host: forge_host.clone(),
                        scopes: chunk.to_vec(),
                    });
                }
            }
        }
    }
    parts
}

/// The host a part's `key` names, which may name a port as well.
fn host_of_part(key: &str) -> Option<&str> {
    Some(key.strip_prefix("github:")?.rsplit_once(':')?.0)
}

/// Those of `query`'s cursors that are of none of `parts`: a repository came or
/// went since they were given. A cursor goes on within the search it was given
/// of alone, so what is left of the host of one is read from its start, whoever
/// asked being told again of some they know rather than never of others.
fn led_nowhere<'a>(query: &'a ListQuery<'_>, parts: &[Part]) -> Vec<&'a str> {
    query
        .cursors
        .keys()
        .filter(|key| host_of_part(key).is_some())
        .filter(|key| !parts.iter().any(|part| part.key == **key))
        .map(String::as_str)
        .collect()
}

/// What a page of a search is kept by: the credential it was read with,
/// the search, where it went on from and how much it read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PageKey {
    fingerprint: String,
    query: String,
    after: Option<String>,
    first: u32,
}

/// A page of a search, and where the next goes on from.
#[derive(Clone, Debug)]
pub(super) struct SearchPage {
    entries: Vec<IssueSummary>,
    next: Option<String>,
    /// Whom it was read as.
    viewer: Option<String>,
}

impl GitHubIssues {
    /// A page of issues across `query.scopes`, each part read at once and
    /// failing alone.
    pub(super) async fn search(&self, query: ListQuery<'_>, priority: Priority) -> IssueListing {
        let mut parts = parts(&query);
        let led_nowhere = led_nowhere(&query, &parts);
        // One listed by itself that has gone leaves the rest as they were.
        let regrouped = query.grouping == ListGrouping::Batched;
        let begins_again = |host: &str| {
            regrouped
                && led_nowhere
                    .iter()
                    .any(|key| host_of_part(key) == Some(host))
        };
        if !query.cursors.is_empty() {
            parts.retain(|part| {
                query.cursors.contains_key(&part.key) || begins_again(part.host.as_str())
            });
        }
        let pages = join_all(parts.iter().map(|part| {
            let after = query.cursors.get(&part.key).cloned();
            self.search_part(part, query.filter, after, query.page_size, priority)
        }))
        .await;
        // Until every part of a host that begins again was read, asking with the
        // same cursor is what has it begin again.
        let unread = parts
            .iter()
            .zip(&pages)
            .filter(|(_, page)| page.is_err())
            .map(|(part, _)| part.host.as_str().to_owned())
            .collect::<Vec<_>>();
        let mut listing = IssueListing {
            settled_cursors: led_nowhere
                .iter()
                .filter(|key| {
                    !regrouped
                        || !unread
                            .iter()
                            .any(|host| host_of_part(key) == Some(host.as_str()))
                })
                .map(|key| (*key).to_owned())
                .collect(),
            ..IssueListing::default()
        };
        for (part, page) in parts.iter().zip(pages) {
            let host = part.host.as_str();
            let (page, problem) = match page {
                Ok((page, stale)) => (Some(page), stale),
                Err(error) => (None, Some(error)),
            };
            let viewer = page.as_ref().and_then(|page| page.viewer.clone());
            match listing
                .trackers
                .iter_mut()
                .find(|standing| standing.host == host)
            {
                Some(standing) => standing.viewer_login = standing.viewer_login.take().or(viewer),
                None => listing.trackers.push(IssueTrackerStanding {
                    tracker: IssueTrackerKind::GitHub,
                    host: host.to_owned(),
                    site: String::new(),
                    viewer_login: viewer,
                    capabilities: capabilities(),
                }),
            }
            if let Some(page) = page {
                if let Some(next) = page.next {
                    listing.next_cursors.insert(part.key.clone(), next);
                }
                listing.entries.extend(page.entries);
            }
            if let Some(problem) = problem {
                listing.errors.push(IssueTrackers::list_error(
                    IssueTrackerKind::GitHub,
                    host,
                    &part.scopes,
                    &problem,
                ));
            }
        }
        listing.entries.sort_by_key(|entry| {
            std::cmp::Reverse(if query.filter.sort == IssueListSort::Created {
                entry.created_at
            } else {
                entry.updated_at
            })
        });
        listing
    }

    /// A page of one part, from `after` where it goes on, and why it is what
    /// was last read rather than what stands now, where it is.
    async fn search_part(
        &self,
        part: &Part,
        filter: &IssueFilter,
        after: Option<String>,
        first: u32,
        priority: Priority,
    ) -> Result<(SearchPage, Option<IssueError>), IssueError> {
        let asking = self.asking(&part.host, priority).await?;
        let repositories = part
            .scopes
            .iter()
            .map(|scope| scope.scope.as_str())
            .collect::<Vec<_>>();
        let query = search_query(&repositories, filter);
        let key = PageKey {
            fingerprint: asking.credential.fingerprint().to_owned(),
            query: query.clone(),
            after: after.clone(),
            first,
        };
        let this = self.clone();
        let page = self
            .inner
            .pages
            .get_revalidating(
                key,
                |_| ttl::LISTS,
                move || async move {
                    let variables = json!({ "query": query, "first": first, "after": after });
                    let document = |dependencies: bool| {
                        let count = if dependencies {
                            "issueDependenciesSummary { blockedBy }"
                        } else {
                            ""
                        };
                        let fields = format!(
                            "{} parent {{ {} }} {count}",
                            parse::SUMMARY_FIELDS,
                            relationships::BRIEF
                        );
                        SEARCH_QUERY.replace("SUMMARY", &fields)
                    };
                    let enriched = this.relationship_query(&asking, document, &variables).await;
                    // Older Enterprise installations reject the entire document
                    // if even one field is absent from their schema.
                    let data = match enriched {
                        Err(error)
                            if error.kind
                                == crate::protocol::IssueErrorKind::UnsupportedFeature =>
                        {
                            this.graphql(
                                &asking,
                                &SEARCH_QUERY.replace("SUMMARY", parse::SUMMARY_FIELDS),
                                variables,
                            )
                            .await
                        }
                        other => other,
                    }
                    .map_err(forge_error)?;
                    let search = &data["search"];
                    let mut issues = parse::nodes(search);
                    issues.retain(|node| node["__typename"] == "Issue");
                    this.plan_listed(&asking, &mut issues).await;
                    let entries = issues
                        .iter()
                        .filter_map(|node| {
                            let mut summary = parse::summary(node, &asking.host)?;
                            summary.relationships =
                                Some(Box::new(relationships::overview(node, &asking.host)));
                            Some(summary)
                        })
                        .collect();
                    let info = &search["pageInfo"];
                    let next = (info["hasNextPage"].as_bool() == Some(true))
                        .then(|| info["endCursor"].as_str().map(str::to_owned))
                        .flatten();
                    let viewer = parse::optional_text(&data["viewer"]["login"]);
                    Ok(SearchPage {
                        entries,
                        next,
                        viewer,
                    })
                },
            )
            .await?;
        Ok(match page {
            Cached::Stale { value, because } => (value, Some(because.into())),
            page => (page.into_value(), None),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_words_never_qualify_the_search() {
        let filter = IssueFilter {
            text: "repo:other/x  is:closed \"quote\" label:bug".into(),
            labels: vec!["good first issue".into(), "a\"b".into()],
            assignee: Some("@me".into()),
            author: Some("someone else".into()),
            ..IssueFilter::default()
        };
        assert_eq!(
            search_query(&["acme/widgets", "bad repo/x"], &filter),
            "is:issue is:open repo:acme/widgets label:\"good first issue\" label:\"ab\" \
             assignee:@me author:\"someone else\" sort:updated-desc \"repo:other/x\" \
             \"is:closed\" \"quote\" \"label:bug\""
        );
    }

    #[test]
    fn a_search_finds_who_is_mentioned_and_reads_the_newest_first_where_asked() {
        let filter = IssueFilter {
            state: IssueListState::All,
            mentions: Some("@me".into()),
            sort: IssueListSort::Created,
            ..IssueFilter::default()
        };
        assert_eq!(
            search_query(&["acme/widgets"], &filter),
            "is:issue repo:acme/widgets mentions:@me sort:created-desc"
        );
    }
}
