//! GitHub issue and pull request suggestions and the same targets read by number.
use super::{
    ApiRequest, Forge, ForgeCredential, ForgeError, ForgeHost, ReadCache, TokenScope, cache::ttl,
    hygiene, is_repository_word,
};
use crate::protocol::{ComposerReference, ForgeErrorKind, MOST_REFERENCE_SUGGESTIONS};
use serde_json::{Value, json};

pub(super) type Cache = ReadCache<(TokenScope, String, u64), Option<ComposerReference>>;

const SEARCH: &str = r#"query ComposerSearch($query:String!, $first:Int!) {
 search(type:ISSUE, query:$query, first:$first) {
  nodes {
   __typename
   ... on Issue { number title state repository { nameWithOwner } }
   ... on PullRequest { number title prState: state repository { nameWithOwner } }
  }
 }
}"#;
const EXACT: &str = r#"query ComposerReference($owner:String!, $name:String!, $number:Int!) {
 repository(owner:$owner, name:$name) {
  issueOrPullRequest(number:$number) {
   __typename
   ... on Issue { number title state }
   ... on PullRequest { number title prState: state }
  }
 }
}"#;

fn qualified(primary: &str, qualifier: &str) -> Option<String> {
    if qualifier.is_empty() {
        return Some(primary.to_owned());
    }
    let (owner, name) = qualifier
        .split_once('/')
        .unwrap_or((primary.split_once('/')?.0, qualifier));
    (is_repository_word(owner) && is_repository_word(name))
        .then(|| format!("{owner}/{name}").to_ascii_lowercase())
}

pub(crate) async fn suggestions(
    forge: &Forge,
    host: &ForgeHost,
    primary: &str,
    token: &str,
) -> Result<Vec<ComposerReference>, ForgeError> {
    let Some((qualifier, words)) = token.split_once('#') else {
        return Ok(vec![]);
    };
    let Some(repository) = qualified(primary, qualifier) else {
        return Ok(vec![]);
    };
    let words = words.trim();
    let query = if words.is_empty() {
        format!("repo:{repository} is:open sort:updated-desc")
    } else {
        let terms = words
            .split_whitespace()
            .map(|term| format!("\"{}\"", term.replace(['"', '\\'], "")))
            .collect::<Vec<_>>()
            .join(" ");
        format!("repo:{repository} in:title {terms}")
    };
    let number = words
        .parse::<u64>()
        .ok()
        .filter(|_| words.bytes().all(|b| b.is_ascii_digit()));
    let credential = forge.credential(host, None).await?;
    let lookup = async {
        match number {
            Some(n) => cached(forge, &credential, &repository, n, None).await,
            None => Ok(None),
        }
    };
    let search = forge.graphql(
        ApiRequest::graphql(
            host.clone(),
            SEARCH,
            json!({"query":query, "first":MOST_REFERENCE_SUGGESTIONS}),
        )
        .pinned(credential.clone()),
    );
    let (exact, data) = tokio::join!(lookup, search);
    let exact = match exact {
        Err(error) if matches!(error.kind, ForgeErrorKind::NotFound) => None,
        other => other?,
    };
    if data.is_err() && exact.is_some() {
        return Ok(exact.into_iter().collect());
    }
    let data = data?;
    let nodes = data["search"]["nodes"].as_array().ok_or_else(|| {
        ForgeError::new(
            ForgeErrorKind::UpstreamUnavailable,
            "GitHub returned no search results page.",
        )
    })?;
    let mut entries: Vec<_> = exact.into_iter().collect();
    for node in nodes {
        if node["repository"]["nameWithOwner"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&repository))
            && let Some(item) = reference(host, &repository, node)
            && !entries.iter().any(|entry| entry.item == item.item)
        {
            entries.push(item);
        }
    }
    entries.sort_by_key(|entry| {
        (
            entry.github_number() != number,
            entry.state.as_deref() != Some("open"),
        )
    });
    entries.truncate(MOST_REFERENCE_SUGGESTIONS);
    // Sending a suggestion should not depend on another trip to GitHub.
    // Only reuse metadata we actually read with the same credential.
    for item in &entries {
        let _ = cached(
            forge,
            &credential,
            &repository,
            item.github_number().expect("a GitHub result"),
            Some(item.clone()),
        )
        .await;
    }
    Ok(entries)
}

pub(crate) async fn lookup(
    forge: &Forge,
    host: &ForgeHost,
    repository: &str,
    number: u64,
) -> Result<Option<ComposerReference>, ForgeError> {
    let credential = forge.credential(host, None).await?;
    cached(forge, &credential, repository, number, None).await
}

async fn cached(
    forge: &Forge,
    credential: &ForgeCredential,
    repository: &str,
    number: u64,
    known: Option<ComposerReference>,
) -> Result<Option<ComposerReference>, ForgeError> {
    let key = (credential.scope().clone(), repository.to_owned(), number);
    let cache = &forge.inner.references;
    let forge = forge.clone();
    let credential = credential.clone();
    let repository = repository.to_owned();
    cache
        .get(
            key,
            |item| {
                if item.is_some() {
                    ttl::LISTS
                } else {
                    std::time::Duration::ZERO
                }
            },
            || async move {
                if known.is_some() {
                    return Ok(known);
                }
                exact(&forge, &credential, &repository, number).await
            },
        )
        .await
        .map(|answer| answer.into_value())
}

async fn exact(
    forge: &Forge,
    credential: &ForgeCredential,
    repository: &str,
    number: u64,
) -> Result<Option<ComposerReference>, ForgeError> {
    let Some((owner, name)) = repository.split_once('/') else {
        return Ok(None);
    };
    if !(1..=i32::MAX as u64).contains(&number) {
        return Ok(None);
    }
    let data = forge
        .graphql(
            ApiRequest::graphql(
                credential.host().clone(),
                EXACT,
                json!({"owner":owner,"name":name,"number":number}),
            )
            .pinned(credential.clone()),
        )
        .await?;
    Ok(reference(
        credential.host(),
        repository,
        &data["repository"]["issueOrPullRequest"],
    )
    .filter(|entry| entry.github_number() == Some(number)))
}

fn reference(host: &ForgeHost, repository: &str, node: &Value) -> Option<ComposerReference> {
    let pull_request = match node["__typename"].as_str()? {
        "Issue" => false,
        "PullRequest" => true,
        _ => return None,
    };
    let named = crate::protocol::PullRequestRef {
        forge: crate::protocol::ForgeKind::GitHub,
        host: host.as_str().to_owned(),
        repository: repository.to_owned(),
        number: node["number"].as_u64()?,
    }
    .normalized()?;
    let mut entry = ComposerReference::github(named, pull_request);
    entry.title = Some(hygiene::clean_line(node["title"].as_str()?, 512));
    entry.state = Some(
        node.get("prState")
            .unwrap_or(&node["state"])
            .as_str()?
            .to_ascii_lowercase(),
    );
    Some(entry)
}
