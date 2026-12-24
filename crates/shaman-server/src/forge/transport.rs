//! Every request a Server makes of a Forge Host's REST and GraphQL APIs,
//! over one HTTP client trusting what the operating system trusts and going
//! through the system's proxies (`outbound_tls`), [`API_SLOTS`] at once
//! across every host, each admitted against its host's quota and pause
//! first, and each answer read for what it says of them (ADR-0109).

use std::{collections::HashMap, sync::Mutex, time::Duration};

use bytes::Bytes;
use futures_util::StreamExt as _;
use reqwest::{Method, Url, header::HeaderMap};
use serde_json::Value;

use super::{
    ForgeCredential, ForgeError, ForgeHost, Priority, TokenScope,
    held::{after, lock},
    rate_limit::{Quota, Refusal, classify, httpdate_millis, retry_at_from},
};
use crate::protocol::{ForgeErrorKind, ForgeKind, SessionTimestamp};

/// The most requests a Server has under way across every Forge Host at
/// once, far below GitHub's hundred.
pub const API_SLOTS: usize = 8;
/// The most of an answer read, but for a batch's.
pub const ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// The most of a batched GraphQL answer read.
pub const BATCH_ANSWER_BYTES: usize = 16 * 1024 * 1024;
/// How many conditional answers are kept to revalidate.
const ETAGS_KEPT: usize = 512;
/// The most bytes of conditional answers kept to revalidate, across them
/// all: an answer is kept whole or not at all.
pub const ETAG_BYTES: usize = 32 * 1024 * 1024;

/// Which of a host's APIs a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Api {
    Rest,
    Graphql,
}

/// A request of a Forge Host's API.
#[derive(Clone, Debug)]
pub struct ApiRequest {
    pub(crate) host: ForgeHost,
    pub(crate) method: Method,
    /// The REST path and query, from `/`, or nothing for GraphQL.
    pub(crate) path: String,
    pub(crate) body: Option<Value>,
    pub(crate) priority: Priority,
    pub(crate) pinned: Option<ForgeCredential>,
    pub(crate) conditional: bool,
    pub(crate) long: bool,
    pub(crate) max_bytes: usize,
    /// The media type it is answered in, GitHub's JSON unless a diff is
    /// asked for.
    accept: &'static str,
    api: Api,
}

/// What GitHub's APIs answer in unless asked otherwise.
const JSON_MEDIA_TYPE: &str = "application/vnd.github+json";

impl ApiRequest {
    fn rest(host: ForgeHost, method: Method, path: &str) -> Self {
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        Self {
            host,
            method,
            path,
            body: None,
            priority: Priority::Interactive,
            pinned: None,
            conditional: false,
            long: false,
            max_bytes: ANSWER_BYTES,
            accept: JSON_MEDIA_TYPE,
            api: Api::Rest,
        }
    }

    /// `GET` of the REST path `path` on `host`.
    pub fn get(host: ForgeHost, path: &str) -> Self {
        Self::rest(host, Method::GET, path)
    }

    /// `method` of the REST path `path` on `host`, with `body` as JSON.
    pub fn send(host: ForgeHost, method: Method, path: &str, body: Option<Value>) -> Self {
        Self {
            body,
            ..Self::rest(host, method, path)
        }
    }

    /// The GraphQL `query` on `host`, with `variables`.
    pub fn graphql(host: ForgeHost, query: &str, variables: Value) -> Self {
        Self {
            host,
            method: Method::POST,
            path: String::new(),
            body: Some(serde_json::json!({ "query": query, "variables": variables })),
            priority: Priority::Interactive,
            pinned: None,
            conditional: false,
            long: false,
            max_bytes: ANSWER_BYTES,
            accept: JSON_MEDIA_TYPE,
            api: Api::Graphql,
        }
    }

    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }

    /// Made with `credential`, which a multi-step operation verified and
    /// holds to across its steps.
    pub fn pinned(mut self, credential: ForgeCredential) -> Self {
        self.pinned = Some(credential);
        self
    }

    /// Revalidated with `If-None-Match` against the last answer kept for
    /// it, a `304` answered from that, spending none of the quota.
    pub fn conditional(mut self) -> Self {
        self.conditional = true;
        self
    }

    /// Given the longer timeout a diff or a log takes.
    pub fn long(mut self) -> Self {
        self.long = true;
        self
    }

    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Answered as a diff rather than JSON, which is never revalidated.
    pub fn as_diff(mut self) -> Self {
        self.accept = "application/vnd.github.diff";
        self.conditional = false;
        self
    }

    /// The URL it asks, on the host itself.
    fn logical(&self) -> String {
        let endpoints = self.host.endpoints();
        match self.api {
            Api::Rest => format!("{}{}", endpoints.rest, self.path),
            Api::Graphql => endpoints.graphql,
        }
    }

    /// The rate-limit resource the request spends.
    fn resource(&self) -> &'static str {
        match self.api {
            Api::Graphql => "graphql",
            Api::Rest if self.path.starts_with("/search/") => "search",
            Api::Rest => "core",
        }
    }
}

/// What a Forge Host answered.
#[derive(Clone, Debug)]
pub struct ApiAnswer {
    pub status: u16,
    pub body: Bytes,
    /// Whether the host answered `304` and this is the answer kept from
    /// before.
    pub not_modified: bool,
    /// The next page's URL, from the answer's `Link` header.
    pub next_page: Option<String>,
    /// When what the body says was last read whole: now, or, for an answer
    /// revalidated `304`, when it was first read. A poller holds a kept
    /// answer no longer than its freshness ceiling past this, however often
    /// the host says it is unchanged — [`FRESHNESS_CEILING`] for checks.
    pub read_at: SessionTimestamp,
    /// The credential the request was made with, to pin for the steps that
    /// follow.
    pub credential: ForgeCredential,
    /// Where the host sent its asker on to, where it did.
    pub(crate) redirect: Option<SignedUrl>,
}

/// A URL a host signed for whoever it gave it to: good by itself for what it
/// names, as a credential is, so nothing prints it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SignedUrl(pub(crate) String);

impl std::fmt::Debug for SignedUrl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SignedUrl(<withheld>)")
    }
}

/// The longest a pull request's checks revalidated `304` are believed
/// before they are read whole again, since a check run's own state can move
/// without the representations polled for it changing.
pub const FRESHNESS_CEILING: Duration = Duration::from_secs(5 * 60);

impl ApiAnswer {
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, ForgeError> {
        serde_json::from_slice(&self.body).map_err(|error| {
            ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                format!("the host's answer could not be read: {error}"),
            )
        })
    }
}

/// An answer kept to revalidate with `If-None-Match`.
struct Kept {
    etag: String,
    body: Bytes,
    next_page: Option<String>,
    read_at: SessionTimestamp,
    used: SessionTimestamp,
}

/// An answer kept to revalidate, as a request revalidating it took it.
struct Revalidating {
    etag: String,
    body: Bytes,
    next_page: Option<String>,
    read_at: SessionTimestamp,
}

/// Which answer is kept: the token it was read with, and the method and
/// URL it answered.
type EtagKey = (TokenScope, String);

/// The answers kept to revalidate, per `(token, URL)`, each for an hour
/// since it was last used, the least recently used dropped past
/// [`ETAGS_KEPT`] of them or [`ETAG_BYTES`] of their bodies.
pub(crate) struct Etags {
    kept: Mutex<KeptAnswers>,
    ttl: Duration,
    budget: usize,
}

#[derive(Default)]
struct KeptAnswers {
    answers: HashMap<EtagKey, Kept>,
    /// The bytes of every body kept.
    bytes: usize,
}

impl KeptAnswers {
    fn remove(&mut self, key: &EtagKey) {
        if let Some(removed) = self.answers.remove(key) {
            self.bytes -= removed.body.len();
        }
    }
}

impl Etags {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self::within(ttl, ETAG_BYTES)
    }

    /// Answers kept to revalidate, at most `budget` bytes of them.
    fn within(ttl: Duration, budget: usize) -> Self {
        Self {
            kept: Mutex::default(),
            ttl,
            budget,
        }
    }

    /// The answer kept for `key`, where one is: taken whole as a request
    /// revalidating it is sent, so a `304` is answered by it however the
    /// kept answers change meanwhile.
    fn revalidating(&self, key: &EtagKey, now: SessionTimestamp) -> Option<Revalidating> {
        let mut kept = lock(&self.kept);
        let expired = kept
            .answers
            .get(key)
            .is_some_and(|entry| after(entry.used, self.ttl) <= now);
        if expired {
            kept.remove(key);
        }
        kept.answers.get(key).map(|entry| Revalidating {
            etag: entry.etag.clone(),
            body: entry.body.clone(),
            next_page: entry.next_page.clone(),
            read_at: entry.read_at,
        })
    }

    /// The ETag kept for `key`, where one is.
    #[cfg(test)]
    fn etag(&self, key: &EtagKey, now: SessionTimestamp) -> Option<String> {
        self.revalidating(key, now).map(|kept| kept.etag)
    }

    /// Marks the answer kept for `key` used now, so it is kept another hour.
    fn used(&self, key: &EtagKey, now: SessionTimestamp) {
        if let Some(entry) = lock(&self.kept).answers.get_mut(key) {
            entry.used = now;
        }
    }

    /// Keeps `answer` for `key`, dropping the least recently used to make
    /// room; one larger than the whole budget is not kept, and what was kept
    /// for `key` before is dropped with it, as it no longer answers.
    fn keep(&self, key: EtagKey, answer: Kept) {
        let mut kept = lock(&self.kept);
        kept.remove(&key);
        if answer.body.len() > self.budget {
            return;
        }
        kept.bytes += answer.body.len();
        kept.answers.insert(key, answer);
        while kept.answers.len() > ETAGS_KEPT || kept.bytes > self.budget {
            let Some(oldest) = kept
                .answers
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            kept.remove(&oldest);
        }
    }

    /// Forgets the answer kept of `request`, asked of with `credential`, so
    /// the next is read whole.
    fn forget(&self, credential: &ForgeCredential, request: &ApiRequest) {
        let key = (
            credential.scope().clone(),
            format!("{} {}", request.method, request.logical()),
        );
        lock(&self.kept).remove(&key);
    }

    pub(crate) fn forget_scope(&self, scope: &TokenScope) {
        let mut kept = lock(&self.kept);
        let forgotten = kept
            .answers
            .keys()
            .filter(|(held, _)| held == scope)
            .cloned()
            .collect::<Vec<_>>();
        for key in forgotten {
            kept.remove(&key);
        }
    }
}

/// The next page's URL a `Link` header names.
fn next_page(headers: &HeaderMap) -> Option<String> {
    let link = headers.get("link")?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|param| param.trim() == "rel=\"next\"")
            .then(|| {
                url.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_owned()
            })
    })
}

/// Why a body was not read whole.
#[derive(Debug)]
pub(crate) enum Unread {
    /// It was longer than the most read of it.
    TooLarge,
    /// The host could not be read.
    Failed(ForgeError),
}

/// Reads at most `limit` bytes of `response`'s body, failing past it.
pub(crate) async fn read_capped(
    response: reqwest::Response,
    limit: usize,
) -> Result<Bytes, Unread> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Unread::TooLarge);
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| Unread::Failed(unavailable(&error)))?;
        if body.len() + chunk.len() > limit {
            return Err(Unread::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

/// `limit` bytes in whole mebibytes, as a person reads a size.
pub(crate) fn mebibytes(limit: usize) -> usize {
    limit / (1024 * 1024)
}

/// The refusal an answer of `status` from `subject` — a host, as a sentence
/// names it — stands for, where it is one every request of a host reads
/// alike: a credential refused, a want of permission, nothing there, or the
/// host's own failure.
pub(crate) fn refusal_of(status: u16, subject: &str) -> Option<ForgeError> {
    let (kind, said) = match status {
        401 => (
            ForgeErrorKind::Unauthenticated,
            format!("{subject} refused the credential"),
        ),
        403 => (
            ForgeErrorKind::Forbidden,
            format!("{subject} does not let the credential do that"),
        ),
        404 | 410 => (
            ForgeErrorKind::NotFound,
            format!("{subject} has no such thing, or does not show it"),
        ),
        500..=599 => (
            ForgeErrorKind::UpstreamUnavailable,
            format!("{subject} failed with status {status}"),
        ),
        _ => return None,
    };
    Some(ForgeError::new(kind, said))
}

/// The host could not be asked, or its answer could not be read: said
/// without the URL, which may carry a signature.
pub(crate) fn unavailable(error: &reqwest::Error) -> ForgeError {
    let why = if error.is_timeout() {
        "it took too long to answer"
    } else if error.is_connect() {
        "it could not be reached"
    } else if crate::outbound_tls::untrusted_certificate(error) {
        "its certificate is not one this machine trusts"
    } else {
        "the connection to it failed"
    };
    ForgeError::new(ForgeErrorKind::UpstreamUnavailable, why.to_owned())
}

impl super::Forge {
    /// Sends `request` to its host: with the credential that speaks for the
    /// user there, once a slot is free, its quota leaves room for its
    /// priority and no pause holds it back; reading what the answer says of
    /// the host's quota and pause; and answering a refusal as what it is.
    pub async fn call(&self, request: ApiRequest) -> Result<ApiAnswer, ForgeError> {
        let inner = &self.inner;
        let credential = self
            .credential(&request.host, request.pinned.as_ref())
            .await?;
        let scope = credential.scope().clone();
        let host = request.host.as_str();
        let resource = request.resource();

        let _slot = inner
            .slots
            .acquire()
            .await
            .map_err(|_| ForgeError::new(ForgeErrorKind::UpstreamUnavailable, "stopping"))?;
        let now = inner.clock.now();
        if let Err(reset_at) = inner
            .limits
            .quotas
            .admit(&scope, resource, request.priority, now)
        {
            return Err(ForgeError::new(
                ForgeErrorKind::RateLimited {
                    retry_at: Some(reset_at),
                    secondary: false,
                },
                format!("{host}'s rate limit is spent for now"),
            ));
        }
        let lease = inner
            .limits
            .pauses
            .check(ForgeKind::GitHub, &scope, request.priority)
            .map_err(|until| {
                ForgeError::new(
                    ForgeErrorKind::RateLimited {
                        retry_at: Some(until),
                        secondary: false,
                    },
                    format!("{host} asked to be left alone for a while"),
                )
            })?;

        let logical = request.logical();
        let etag_key = (scope.clone(), format!("{} {logical}", request.method));
        let revalidating = request
            .conditional
            .then(|| inner.etags.revalidating(&etag_key, now))
            .flatten();

        let url = self.physical(&logical)?;
        let client = self.client().await?;
        let mut sent = client
            .request(request.method.clone(), url)
            .bearer_auth(credential.token())
            .header("accept", request.accept)
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "shaman");
        if let Some(body) = &request.body {
            sent = sent.json(body);
        }
        if let Some(kept) = &revalidating {
            sent = sent.header("if-none-match", &kept.etag);
        }
        let timeout = if request.long {
            inner.access.timings.long_request_timeout
        } else {
            inner.access.timings.request_timeout
        };
        let answered = tokio::time::timeout(timeout, async {
            let response = sent.send().await.map_err(|error| unavailable(&error))?;
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body =
                read_capped(response, request.max_bytes)
                    .await
                    .map_err(|unread| match unread {
                        Unread::TooLarge => ForgeError::new(
                            ForgeErrorKind::UpstreamUnavailable,
                            format!(
                                "{host} answered with more than {} MiB",
                                mebibytes(request.max_bytes)
                            ),
                        ),
                        Unread::Failed(error) => error,
                    })?;
            Ok::<_, ForgeError>((status, headers, body))
        })
        .await
        .unwrap_or_else(|_| {
            Err(ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                format!("{host} took too long to answer"),
            ))
        });
        let (status, headers, body) = answered?;

        self.note_clock(&request.host, &headers);
        if let Some((resource, quota)) = Quota::from_headers(&headers) {
            inner.limits.quotas.observe(&scope, &resource, quota);
        }
        if let Refusal::RateLimited { secondary } =
            classify(status, &headers, &body, request.api == Api::Graphql)
        {
            let said = retry_at_from(&headers, inner.clock.now());
            let retry_at =
                inner
                    .limits
                    .pauses
                    .record_rate_limit(ForgeKind::GitHub, &scope, lease, said);
            return Err(ForgeError::new(
                ForgeErrorKind::RateLimited {
                    retry_at: Some(retry_at),
                    secondary,
                },
                format!("{host}'s rate limit is spent for now"),
            ));
        }
        inner
            .limits
            .pauses
            .record_success(ForgeKind::GitHub, &scope, lease);

        let next = next_page(&headers);
        // One moment for the one answer, so what is kept of it to revalidate
        // says it was read when the answer itself did.
        let read_at = inner.clock.now();
        match status {
            304 if let Some(kept) = revalidating => {
                inner.etags.used(&etag_key, read_at);
                Ok(ApiAnswer {
                    status: 200,
                    body: kept.body,
                    not_modified: true,
                    next_page: kept.next_page,
                    read_at: kept.read_at,
                    credential,
                    redirect: None,
                })
            }
            200..=299 => {
                if request.conditional
                    && let Some(etag) = headers.get("etag").and_then(|etag| etag.to_str().ok())
                {
                    inner.etags.keep(
                        etag_key,
                        Kept {
                            etag: etag.to_owned(),
                            body: body.clone(),
                            next_page: next.clone(),
                            read_at,
                            used: read_at,
                        },
                    );
                }
                Ok(ApiAnswer {
                    status,
                    body,
                    not_modified: false,
                    next_page: next,
                    read_at,
                    credential,
                    redirect: None,
                })
            }
            status => {
                if let Some(refusal) = refusal_of(status, host) {
                    if refusal.kind == ForgeErrorKind::Unauthenticated {
                        self.refused(&credential);
                    }
                    return Err(refusal);
                }
                Ok(ApiAnswer {
                    status,
                    body,
                    not_modified: false,
                    next_page: next,
                    read_at,
                    credential,
                    redirect: (300..400)
                        .contains(&status)
                        .then(|| headers.get("location")?.to_str().ok())
                        .flatten()
                        .map(|location| SignedUrl(location.to_owned())),
                })
            }
        }
    }

    /// Sends `request`, revalidating what was last answered to it, but reads
    /// it whole again where that was first read `ceiling` ago or longer: for
    /// what may move with its host still saying that nothing did.
    pub(crate) async fn revalidated(
        &self,
        request: ApiRequest,
        ceiling: Duration,
    ) -> Result<ApiAnswer, ForgeError> {
        let request = request.conditional();
        let answer = self.call(request.clone()).await?;
        if !answer.not_modified || after(answer.read_at, ceiling) > self.inner.clock.now() {
            return Ok(answer);
        }
        self.inner.etags.forget(&answer.credential, &request);
        self.call(request).await
    }

    /// Notes how far `host`'s clock stands from this Server's, as an answer
    /// it just gave is dated. It is dated to the second, as it was sent, so
    /// the host's clock is never taken for later than it is.
    fn note_clock(&self, host: &ForgeHost, headers: &HeaderMap) {
        let dated = headers
            .get("date")
            .and_then(|date| date.to_str().ok())
            .and_then(|date| httpdate_millis(date).ok())
            .and_then(|date| i64::try_from(date).ok());
        let now = i64::try_from(self.inner.clock.now().0).unwrap_or(i64::MAX);
        if let Some(dated) = dated {
            lock(&self.inner.ahead).insert(host.clone(), dated.saturating_sub(now));
        }
    }

    /// What `host`'s clock read as this Server's read `at`, as near as it
    /// ever said, and `at` itself where it never did.
    pub(crate) fn on_the_hosts_clock(
        &self,
        host: &ForgeHost,
        at: SessionTimestamp,
    ) -> SessionTimestamp {
        let ahead = lock(&self.inner.ahead)
            .get(host)
            .copied()
            .unwrap_or_default();
        SessionTimestamp(at.0.saturating_add_signed(ahead))
    }

    /// The GraphQL `query` on `host`, answering its `data`, or why not:
    /// errors with no data, a field the host does not have, as what each is.
    pub async fn graphql(&self, request: ApiRequest) -> Result<Value, ForgeError> {
        graphql_data(self.call(request).await?.json()?)
    }

    /// The GraphQL `query` on `host` as the host answered it, its errors
    /// beside whatever data it gave: for a reader that tells one refusal from
    /// another by what each says of itself.
    pub(crate) async fn graphql_answer(
        &self,
        request: ApiRequest,
    ) -> Result<GraphqlAnswer, ForgeError> {
        let value: Value = self.call(request).await?.json()?;
        Ok(GraphqlAnswer::read(&value))
    }

    /// Whether a test stands an origin in for the host of `logical`.
    pub(crate) fn stands_in_for(&self, logical: &Url) -> bool {
        self.physical(logical.as_str())
            .is_ok_and(|physical| physical != *logical)
    }

    /// `logical`, a URL on a host, as it is reached: at the origin a test
    /// stands in for that host, where it stands one in.
    pub(crate) fn physical(&self, logical: &str) -> Result<Url, ForgeError> {
        let mut url = Url::parse(logical).map_err(|_| {
            ForgeError::new(ForgeErrorKind::NotConfigured, "the URL could not be read")
        })?;
        let authority = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            _ => return Ok(url),
        };
        if let Some(origin) = self.inner.access.origins.get(&authority) {
            let origin = Url::parse(origin).map_err(|_| {
                ForgeError::new(ForgeErrorKind::NotConfigured, "an origin could not be read")
            })?;
            let _ = url.set_scheme(origin.scheme());
            let _ = url.set_host(origin.host_str());
            let _ = url.set_port(origin.port());
        }
        Ok(url)
    }
}

/// A GraphQL answer: its data, null where the host gave none, and its errors.
pub(crate) struct GraphqlAnswer {
    pub(crate) data: Value,
    pub(crate) errors: Vec<GraphqlError>,
}

/// One error of a GraphQL answer, as it says of itself.
pub(crate) struct GraphqlError {
    /// `extensions.code`, such as `undefinedField`, where the query itself
    /// was refused.
    pub(crate) code: Option<String>,
}

impl GraphqlAnswer {
    fn read(value: &Value) -> Self {
        let errors = value["errors"].as_array().into_iter().flatten();
        Self {
            data: value.get("data").cloned().unwrap_or(Value::Null),
            errors: errors
                .map(|error| GraphqlError {
                    code: error["extensions"]["code"].as_str().map(str::to_owned),
                })
                .collect(),
        }
    }
}

impl GraphqlError {
    /// Whether the host refused the query for naming something its schema
    /// does not have.
    pub(crate) fn names_the_unknown(&self) -> bool {
        self.code.as_deref().is_some_and(is_schema_refusal)
    }
}

/// Whether an error's `code` says the query named what the host's schema does
/// not have.
fn is_schema_refusal(code: &str) -> bool {
    matches!(
        code,
        "undefinedField" | "argumentNotAccepted" | "undefinedType"
    )
}

/// The `data` of a GraphQL answer, or why there is none.
pub(crate) fn graphql_data(value: Value) -> Result<Value, ForgeError> {
    let errors = value
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    if errors.is_empty() || !data.is_null() {
        return Ok(data);
    }
    Err(graphql_error(&errors))
}

/// What a GraphQL answer's `errors` say went wrong, in words anybody may be
/// told.
pub(crate) fn graphql_error(errors: &[Value]) -> ForgeError {
    let first = errors.first().cloned().unwrap_or(Value::Null);
    let message = super::hygiene::refusal(
        first
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the host refused the query"),
    );
    let kind = match (
        first.get("type").and_then(Value::as_str),
        first
            .get("extensions")
            .and_then(|extensions| extensions.get("code"))
            .and_then(Value::as_str),
    ) {
        (Some("NOT_FOUND"), _) => ForgeErrorKind::NotFound,
        (Some("FORBIDDEN"), _) => ForgeErrorKind::Forbidden,
        (_, Some(code)) if is_schema_refusal(code) => ForgeErrorKind::UnsupportedHostFeature,
        _ => ForgeErrorKind::UpstreamUnavailable,
    };
    ForgeError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn the_next_page_is_read_from_the_link_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "link",
            HeaderValue::from_static(
                "<https://api.github.com/x?page=2>; rel=\"next\", <https://api.github.com/x?page=9>; rel=\"last\"",
            ),
        );
        assert_eq!(
            next_page(&headers).as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(next_page(&HeaderMap::new()), None);
    }

    #[test]
    fn answers_kept_to_revalidate_stay_within_their_byte_budget() {
        let scope = TokenScope::of(&ForgeHost::github(), "ghp_token");
        let kept = |at: u64, bytes: usize| Kept {
            etag: format!("\"{at}\""),
            body: Bytes::from(vec![0; bytes]),
            next_page: None,
            read_at: SessionTimestamp(at),
            used: SessionTimestamp(at),
        };
        let key = |at: u64| (scope.clone(), format!("GET /{at}"));
        let etags = Etags::within(Duration::from_secs(3600), 100);
        etags.keep(key(1), kept(1, 40));
        etags.keep(key(2), kept(2, 40));
        // A third overflows the budget: the least recently used goes.
        etags.keep(key(3), kept(3, 40));
        let now = SessionTimestamp(10);
        assert_eq!(etags.etag(&key(1), now), None);
        assert!(etags.etag(&key(2), now).is_some());
        assert!(etags.etag(&key(3), now).is_some());
        // One larger than the whole budget is never kept, nor what it
        // replaces.
        etags.keep(key(2), kept(4, 101));
        assert_eq!(etags.etag(&key(2), now), None);
        assert!(etags.etag(&key(3), now).is_some());
        assert_eq!(lock(&etags.kept).bytes, 40);
        etags.forget_scope(&scope);
        assert_eq!(lock(&etags.kept).bytes, 0);
    }

    #[test]
    fn a_field_the_host_lacks_is_an_unsupported_feature() {
        let refused = serde_json::json!({
            "errors": [{
                "extensions": { "code": "undefinedField", "typeName": "Issue", "fieldName": "planningStatuses" },
                "message": "Field 'planningStatuses' doesn't exist on type 'Issue'",
            }],
        });
        assert_eq!(
            graphql_data(refused).unwrap_err().kind,
            ForgeErrorKind::UnsupportedHostFeature
        );
        let partly = serde_json::json!({
            "data": { "a": null },
            "errors": [{ "type": "NOT_FOUND", "path": ["a"], "message": "Could not resolve" }],
        });
        assert_eq!(
            graphql_data(partly).unwrap(),
            serde_json::json!({ "a": null })
        );
    }
}
