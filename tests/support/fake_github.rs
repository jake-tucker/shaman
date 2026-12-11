//! A fake GitHub, in process on loopback, for the suites that drive Shaman's
//! Forge transport: REST and GraphQL as `github.com` and `*.ghe.com` serve
//! them (`/…` and `/graphql` on the API host) or as GitHub Enterprise Server
//! does (`/api/v3/…` and `/api/graphql`), each answer programmed by the test,
//! with GitHub's rate-limit headers, `ETag`s, rate-limit and permission
//! refusals, aliased GraphQL batches, and the media, redirect, Git LFS and
//! SAML fixtures the Forge media proxy meets — and a log of every request, to
//! read back which carried which `Authorization`, how often a path was asked,
//! and how big each GraphQL batch was.
//!
//! It stands alone, needing nothing else of `support`, so a test binary of
//! its own (`outbound_tls_system`) can serve its [`FakeGithub::router`] over
//! TLS.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
};
use serde_json::{Value, json};

/// The most of a request body the fake reads.
const BODY_LIMIT: usize = 16 * 1024 * 1024;

/// A one-pixel PNG, as GitHub serves an issue's image.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// Which GitHub the fake is, by where it serves its API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// `github.com`: REST at the API host's root, GraphQL at `/graphql`.
    DotCom,
    /// GitHub Enterprise Cloud with data residency, `*.ghe.com`: served as
    /// `github.com` is, from `api.<host>`.
    GheCom,
    /// GitHub Enterprise Server: REST under `/api/v3`, GraphQL at
    /// `/api/graphql`, on the host itself.
    Enterprise,
}

impl Flavor {
    /// Where REST paths start.
    pub fn rest_prefix(self) -> &'static str {
        match self {
            Self::DotCom | Self::GheCom => "",
            Self::Enterprise => "/api/v3",
        }
    }

    /// Where GraphQL is asked.
    pub fn graphql_path(self) -> &'static str {
        match self {
            Self::DotCom | Self::GheCom => "/graphql",
            Self::Enterprise => "/api/graphql",
        }
    }
}

/// A GitHub rate limit, as `x-ratelimit-*` headers report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
    /// When it resets, in seconds since the Unix epoch.
    pub reset: u64,
}

impl RateLimit {
    /// A full limit of `limit`, resetting in an hour.
    pub fn full(limit: u64) -> Self {
        Self {
            limit,
            remaining: limit,
            reset: now() + 3600,
        }
    }
}

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// An answer the fake gives.
#[derive(Clone, Debug)]
pub struct FakeResponse {
    pub status: StatusCode,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The representation's `ETag`, which a request naming it in
    /// `If-None-Match` is answered `304 Not Modified` for.
    pub etag: Option<String>,
    /// How long after it is asked it is given, the request recorded at once.
    pub delay: std::time::Duration,
}

impl FakeResponse {
    /// `status`, with no body.
    pub fn status(status: u16) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap(),
            headers: Vec::new(),
            body: Vec::new(),
            etag: None,
            delay: std::time::Duration::ZERO,
        }
    }

    /// `200 OK` with `body` as JSON.
    pub fn json(body: Value) -> Self {
        Self::status(200).with_json(body)
    }

    /// `200 OK` with `body`, of `content_type`.
    pub fn bytes(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        let mut response = Self::status(200).with_header("content-type", content_type);
        response.body = body.into();
        response
    }

    /// GraphQL's answer of `data`.
    pub fn graphql_data(data: Value) -> Self {
        Self::json(json!({ "data": data }))
    }

    /// The answer with `body` as JSON in place of its own.
    pub fn with_json(mut self, body: Value) -> Self {
        self.body = serde_json::to_vec(&body).unwrap();
        self.with_header("content-type", "application/json; charset=utf-8")
    }

    /// The answer, with `status` in place of its own.
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = StatusCode::from_u16(status).expect("an HTTP status");
        self
    }

    /// The answer with the header `name` set to `value` too.
    pub fn with_header(mut self, name: &str, value: impl ToString) -> Self {
        self.headers
            .retain(|(kept, _)| !kept.eq_ignore_ascii_case(name));
        self.headers
            .push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// The answer, tagged `etag`.
    pub fn with_etag(mut self, etag: &str) -> Self {
        self.etag = Some(etag.to_owned());
        self
    }

    /// The answer, given only `delay` after it is asked.
    pub fn after(mut self, delay: std::time::Duration) -> Self {
        self.delay = delay;
        self
    }

    /// `302 Found` to `location`.
    pub fn redirect(location: &str) -> Self {
        Self::status(302).with_header("location", location)
    }

    /// `404 Not Found`, as GitHub words it, which it also answers for a
    /// private repository the token cannot see.
    pub fn not_found() -> Self {
        Self::status(404).with_json(json!({
            "message": "Not Found",
            "documentation_url": "https://docs.github.com/rest",
            "status": "404",
        }))
    }

    /// `401 Unauthorized`: a token GitHub no longer takes.
    pub fn bad_credentials() -> Self {
        Self::status(401).with_json(json!({
            "message": "Bad credentials",
            "documentation_url": "https://docs.github.com/rest",
            "status": "401",
        }))
    }

    /// `403 Forbidden` for want of permission: no rate limit, so nothing to
    /// wait out.
    pub fn forbidden() -> Self {
        Self::status(403).with_json(json!({
            "message": "Resource not accessible by personal access token",
            "documentation_url": "https://docs.github.com/rest",
            "status": "403",
        }))
    }

    /// `429 Too Many Requests`, to be retried after `retry_after` seconds.
    pub fn too_many_requests(retry_after: u64) -> Self {
        Self::status(429)
            .with_header("retry-after", retry_after)
            .with_json(json!({
                "message": "You have exceeded a secondary rate limit. Please wait a few minutes \
                            before you try again.",
                "documentation_url": "https://docs.github.com/rest/overview/rate-limits-for-the-rest-api",
                "status": "429",
            }))
    }

    /// `403 Forbidden` for a secondary (abuse) rate limit, to be retried
    /// after `retry_after` seconds.
    pub fn secondary_rate_limit(retry_after: u64) -> Self {
        Self::status(403)
            .with_header("retry-after", retry_after)
            .with_json(json!({
                "message": "You have exceeded a secondary rate limit. Please wait a few minutes \
                            before you try again.",
                "documentation_url": "https://docs.github.com/rest/overview/rate-limits-for-the-rest-api#about-secondary-rate-limits",
                "status": "403",
            }))
    }

    /// `403 Forbidden` for the primary rate limit of `resource` spent,
    /// until it resets at `reset`.
    pub fn primary_rate_limit(resource: &str, limit: u64, reset: u64) -> Self {
        Self::status(403)
            .with_header("x-ratelimit-resource", resource)
            .with_header("x-ratelimit-limit", limit)
            .with_header("x-ratelimit-remaining", 0)
            .with_header("x-ratelimit-used", limit)
            .with_header("x-ratelimit-reset", reset)
            .with_json(json!({
                "message": "API rate limit exceeded for user ID 1.",
                "documentation_url": "https://docs.github.com/rest/overview/rate-limits-for-the-rest-api",
                "status": "403",
            }))
    }

    /// GraphQL's `200 OK` refusal for its rate limit spent.
    pub fn graphql_rate_limited() -> Self {
        Self::json(json!({
            "data": null,
            "errors": [{
                "type": "RATE_LIMITED",
                "code": "graphql_rate_limit",
                "message": "API rate limit already exceeded for user ID 1.",
            }],
        }))
    }

    /// GraphQL's `200 OK` refusal of a query naming `field`, which `type_name`
    /// does not have on this host: how GitHub Enterprise Server, or a
    /// `github.com` without the preview, refuses `planningStatuses`. This is
    /// the "FIELD_NOT_FOUND" refusal issue #1090 names, in the shape GitHub
    /// really answers it: `extensions.code` is `undefinedField`, and there is
    /// no `FIELD_NOT_FOUND` literal on the wire.
    pub fn graphql_field_not_found(type_name: &str, field: &str) -> Self {
        Self::json(json!({
            "errors": [{
                "path": ["query"],
                "extensions": {
                    "code": "undefinedField",
                    "typeName": type_name,
                    "fieldName": field,
                },
                "locations": [{ "line": 1, "column": 1 }],
                "message": format!("Field '{field}' doesn't exist on type '{type_name}'"),
            }],
        }))
    }

    /// A PNG image, as a media host serves one.
    pub fn png() -> Self {
        Self::bytes("image/png", PNG)
    }

    /// A Git LFS pointer, as `raw.githubusercontent.com` serves one in an
    /// LFS-tracked file's place, for `object`.
    pub fn lfs_pointer(object: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, object);
        let oid = digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Self::bytes(
            "text/plain; charset=utf-8",
            format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
                object.len()
            ),
        )
    }

    /// The HTML page GitHub serves in an image's place where the
    /// organisation owning it wants SAML single sign-on first.
    pub fn saml_sso_page() -> Self {
        Self::bytes(
            "text/html; charset=utf-8",
            "<!DOCTYPE html><html><head><title>Single sign-on to Example Org</title></head>\
             <body><p>Single sign-on to Example Org</p></body></html>",
        )
    }

    /// What `POST /markdown` renders of an issue body holding an image, its
    /// `src` the signed URL `signed_url` a token's request is given.
    pub fn markdown_with_image(signed_url: &str) -> Self {
        Self::bytes(
            "text/html;charset=utf-8",
            format!(
                "<p><a target=\"_blank\" rel=\"noopener noreferrer\" href=\"{signed_url}\">\
                 <img src=\"{signed_url}\" alt=\"image\" style=\"max-width: 100%;\"></a></p>\n"
            ),
        )
    }
}

/// A top-level field of a GraphQL query, by its alias, where it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphqlField {
    pub alias: Option<String>,
    pub name: String,
    /// What its parentheses hold, as written.
    pub arguments: String,
}

impl GraphqlField {
    /// The key its answer is under in `data`.
    pub fn key(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }
}

/// A GraphQL request the fake was sent.
#[derive(Clone, Debug)]
pub struct GraphqlRequest {
    pub query: String,
    pub variables: Value,
    /// The query's top-level fields: one for each node of an aliased batch.
    pub fields: Vec<GraphqlField>,
}

/// A request the fake was sent.
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: Method,
    /// The whole path, any REST or GraphQL prefix included.
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub graphql: Option<GraphqlRequest>,
    /// The status it was answered with.
    pub status: StatusCode,
}

impl RecordedRequest {
    /// The value of the header `name`, where it was sent.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The `Authorization` it carried, where it carried one.
    pub fn authorization(&self) -> Option<&str> {
        self.header("authorization")
    }
}

/// How a top-level GraphQL field is answered.
type FieldAnswer = Arc<dyn Fn(&GraphqlField, &Value) -> Value + Send + Sync>;

/// How a whole GraphQL request is answered, where it is answered at all.
type RequestAnswer = Arc<dyn Fn(&GraphqlRequest) -> Option<FakeResponse> + Send + Sync>;

#[derive(Default)]
struct Programmed {
    /// Answers by method and whole path, each given in turn, the last given
    /// again and again.
    routes: HashMap<(Method, String), VecDeque<FakeResponse>>,
    /// GraphQL answers, each given in turn, the last again and again.
    graphql: VecDeque<FakeResponse>,
    /// GraphQL top-level fields answered one by one, by name.
    fields: HashMap<String, FieldAnswer>,
    /// Whole GraphQL requests answered by what they ask, the latest
    /// programmed asked first.
    answers: Vec<RequestAnswer>,
    rate_limits: BTreeMap<String, RateLimit>,
    reject_planning_statuses: bool,
    /// What its clock says as it dates an answer, where a test has it say
    /// anything of its own.
    clock: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    requests: Vec<RecordedRequest>,
}

struct Shared {
    flavor: Flavor,
    programmed: Mutex<Programmed>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Programmed> {
        self.programmed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A fake GitHub, serving on loopback until dropped.
pub struct FakeGithub {
    shared: Arc<Shared>,
    origin: String,
    /// The loopback socket it serves itself on, where it does.
    address: Option<SocketAddr>,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for FakeGithub {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

impl FakeGithub {
    /// A fake of `flavor`, serving plain HTTP on a loopback port of its own.
    pub async fn start(flavor: Flavor) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let mut fake = Self::unserved(flavor, &format!("http://{address}"));
        fake.address = Some(address);
        let router = fake.router();
        fake.server = Some(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));
        fake
    }

    /// A fake of `flavor` its test serves itself — over TLS, say — at
    /// `origin`, by its [`Self::router`].
    pub fn unserved(flavor: Flavor, origin: &str) -> Self {
        let mut programmed = Programmed::default();
        for resource in ["core", "graphql", "search"] {
            programmed
                .rate_limits
                .insert(resource.to_owned(), RateLimit::full(5000));
        }
        Self {
            shared: Arc::new(Shared {
                flavor,
                programmed: Mutex::new(programmed),
            }),
            origin: origin.trim_end_matches('/').to_owned(),
            address: None,
            server: None,
        }
    }

    /// What serves the fake.
    pub fn router(&self) -> Router {
        Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&self.shared))
    }

    pub fn flavor(&self) -> Flavor {
        self.shared.flavor
    }

    /// Where it is served: `scheme://host:port`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The loopback socket it serves itself on: none for a fake its test
    /// serves, whose origin may name a host by its DNS name.
    pub fn address(&self) -> Option<SocketAddr> {
        self.address
    }

    /// The REST API's base URL, as Shaman builds it for the fake's flavor.
    pub fn api_url(&self) -> String {
        format!("{}{}", self.origin, self.flavor().rest_prefix())
    }

    /// The URL of the REST path `path`.
    pub fn rest_url(&self, path: &str) -> String {
        format!("{}{path}", self.api_url())
    }

    /// The GraphQL endpoint's URL.
    pub fn graphql_url(&self) -> String {
        format!("{}{}", self.origin, self.flavor().graphql_path())
    }

    /// The URL of `path` on the host itself, outside the API: media, say.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    /// Answers the REST `method` of `path` with `response`, after whatever
    /// it is answered with already: each answer once, the last again and
    /// again.
    pub fn on(&self, method: Method, path: &str, response: FakeResponse) -> &Self {
        let whole = format!("{}{path}", self.flavor().rest_prefix());
        self.on_path(method, &whole, response)
    }

    /// Answers the REST `method` of `path` with `response` from now on, in
    /// place of whatever it was answered with.
    pub fn only_on(&self, method: Method, path: &str, response: FakeResponse) -> &Self {
        let whole = format!("{}{path}", self.flavor().rest_prefix());
        self.shared
            .lock()
            .routes
            .insert((method, whole), VecDeque::from([response]));
        self
    }

    /// Answers `method` of `path`, outside the API as within it, as
    /// [`Self::on`] does.
    pub fn on_path(&self, method: Method, path: &str, response: FakeResponse) -> &Self {
        self.shared
            .lock()
            .routes
            .entry((method, path.to_owned()))
            .or_default()
            .push_back(response);
        self
    }

    /// Answers GraphQL with `response`, after whatever it is answered with
    /// already, where no field answer of [`Self::on_graphql_field`] answers
    /// every field of the query.
    pub fn on_graphql(&self, response: FakeResponse) -> &Self {
        self.shared.lock().graphql.push_back(response);
        self
    }

    /// Answers each top-level GraphQL field named `name` — each node of an
    /// aliased batch — with what `answer` makes of it and the request's
    /// variables, under its alias.
    pub fn on_graphql_field(
        &self,
        name: &str,
        answer: impl Fn(&GraphqlField, &Value) -> Value + Send + Sync + 'static,
    ) -> &Self {
        self.shared
            .lock()
            .fields
            .insert(name.to_owned(), Arc::new(answer));
        self
    }

    /// Answers each GraphQL request `answer` answers — reading its whole
    /// query and variables, so a test tells documents apart by what they
    /// ask — ahead of every field answer and queued answer; one it answers
    /// none of falls through to them. The latest programmed is asked first.
    pub fn on_graphql_request(
        &self,
        answer: impl Fn(&GraphqlRequest) -> Option<FakeResponse> + Send + Sync + 'static,
    ) -> &Self {
        self.shared.lock().answers.insert(0, Arc::new(answer));
        self
    }

    /// Dates each answer from here on by `clock`, which answers with the time
    /// as a `Date` header says it.
    pub fn dates_answers_by(&self, clock: impl Fn() -> String + Send + Sync + 'static) -> &Self {
        self.shared.lock().clock = Some(Arc::new(clock));
        self
    }

    /// Refuses any query naming planning statuses — `planningStatuses`, or
    /// the `PlanningStatus` type of an issue's own — whatever else would
    /// answer it, as a host without them does, with
    /// [`FakeResponse::graphql_field_not_found`], until
    /// [`Self::accept_planning_statuses`].
    pub fn reject_planning_statuses(&self) -> &Self {
        self.shared.lock().reject_planning_statuses = true;
        self
    }

    /// Answers queries naming `planningStatuses` as any other, as a host
    /// with them does: what a fake does until
    /// [`Self::reject_planning_statuses`].
    pub fn accept_planning_statuses(&self) -> &Self {
        self.shared.lock().reject_planning_statuses = false;
        self
    }

    /// Sets the rate limit of `resource` — `core`, `graphql`, `search` —
    /// which every answer reports, and every answer but a `304` spends one
    /// of.
    pub fn set_rate_limit(&self, resource: &str, limit: RateLimit) -> &Self {
        self.shared
            .lock()
            .rate_limits
            .insert(resource.to_owned(), limit);
        self
    }

    /// The rate limit of `resource` as it stands.
    pub fn rate_limit(&self, resource: &str) -> RateLimit {
        self.shared.lock().rate_limits[resource]
    }

    /// Every request it was sent, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.lock().requests.clone()
    }

    /// Every request for `path`, whole: any REST or GraphQL prefix
    /// included, as for media outside the API.
    pub fn requests_to_path(&self, path: &str) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.path == path)
            .collect()
    }

    /// How many requests for `method` of the REST path `path` — as
    /// [`Self::on`] takes it, under the flavor's REST prefix — it was sent.
    pub fn rest_calls_to(&self, method: Method, path: &str) -> usize {
        let whole = format!("{}{path}", self.flavor().rest_prefix());
        self.requests()
            .iter()
            .filter(|request| request.method == method && request.path == whole)
            .count()
    }

    /// Every GraphQL request it was sent, in order.
    pub fn graphql_requests(&self) -> Vec<GraphqlRequest> {
        self.requests()
            .into_iter()
            .filter_map(|request| request.graphql)
            .collect()
    }

    /// How many top-level fields — nodes — each GraphQL request asked for.
    pub fn graphql_batch_sizes(&self) -> Vec<usize> {
        self.graphql_requests()
            .iter()
            .map(|request| request.fields.len())
            .collect()
    }

    /// The `Authorization` each request carried, in order.
    pub fn authorizations(&self) -> Vec<Option<String>> {
        self.requests()
            .iter()
            .map(|request| request.authorization().map(str::to_owned))
            .collect()
    }

    /// Fails the test where any request it was sent carried an
    /// `Authorization`: for a host credentials must never reach.
    pub fn assert_no_authorization(&self) {
        for request in self.requests() {
            assert_eq!(
                request.authorization(),
                None,
                "{} {} carried credentials",
                request.method,
                request.path
            );
        }
    }
}

/// Answers `request` as the fake is programmed to, and records it.
async fn answer(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (response, delay) = answered(&shared, request).await;
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    response
}

/// The answer of `request`, recorded, and how long it is to take.
async fn answered(shared: &Shared, request: Request) -> (Response, std::time::Duration) {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, BODY_LIMIT)
        .await
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default();
    let path = parts.uri.path().to_owned();
    let graphql_path = shared.flavor.graphql_path();
    let is_graphql = parts.method == Method::POST && path == graphql_path;
    let graphql = is_graphql.then(|| parse_graphql(&body));

    let mut programmed = shared.lock();
    let (resource, mut response) = match &graphql {
        Some(Ok(request)) => ("graphql", answer_graphql(&mut programmed, request)),
        Some(Err(problem)) => (
            "graphql",
            FakeResponse::status(400).with_json(json!({ "message": problem })),
        ),
        None => {
            let resource = if path.starts_with(&format!("{}/search/", shared.flavor.rest_prefix()))
            {
                "search"
            } else {
                "core"
            };
            let key = (parts.method.clone(), path.clone());
            let response = programmed
                .routes
                .get_mut(&key)
                .and_then(next_answer)
                .unwrap_or_else(FakeResponse::not_found);
            (resource, response)
        }
    };

    let not_modified = response.etag.as_deref().is_some_and(|etag| {
        parts
            .headers
            .get("if-none-match")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|asked| asked.split(',').any(|tag| tag.trim() == etag))
    });
    if not_modified {
        let etag = response.etag.clone();
        response = FakeResponse::status(304);
        response.etag = etag;
    }

    // GitHub reports the limit an answer counts against; every answer but a
    // `304` spends one of it.
    let reports_its_own = response
        .headers
        .iter()
        .any(|(name, _)| name.starts_with("x-ratelimit-"));
    if !reports_its_own && let Some(limit) = programmed.rate_limits.get_mut(resource) {
        if !not_modified {
            limit.remaining = limit.remaining.saturating_sub(1);
        }
        let limit = *limit;
        response = response
            .with_header("x-ratelimit-resource", resource)
            .with_header("x-ratelimit-limit", limit.limit)
            .with_header("x-ratelimit-remaining", limit.remaining)
            .with_header("x-ratelimit-used", limit.limit - limit.remaining)
            .with_header("x-ratelimit-reset", limit.reset);
    }

    programmed.requests.push(RecordedRequest {
        method: parts.method,
        path,
        query: parts.uri.query().map(str::to_owned),
        headers: parts.headers,
        body,
        graphql: graphql.and_then(Result::ok),
        status: response.status,
    });
    let date = programmed.clock.as_ref().map(|clock| clock());
    drop(programmed);

    let mut built = Response::builder().status(response.status);
    if let Some(date) = date {
        built = built.header("date", date);
    }
    for (name, value) in &response.headers {
        built = built.header(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    if let Some(etag) = &response.etag {
        built = built.header("etag", etag);
    }
    let built = built.body(Body::from(response.body)).unwrap();
    (built, response.delay)
}

/// How the fake answers a GraphQL request.
fn answer_graphql(programmed: &mut Programmed, request: &GraphqlRequest) -> FakeResponse {
    if programmed.reject_planning_statuses
        && (request.query.contains("planningStatuses") || request.query.contains("PlanningStatus"))
    {
        return FakeResponse::graphql_field_not_found("Issue", "planningStatuses");
    }
    if let Some(response) = programmed.answers.iter().find_map(|answer| answer(request)) {
        return response;
    }
    let answered = request
        .fields
        .iter()
        .map(|field| {
            programmed
                .fields
                .get(&field.name)
                .map(|answer| (field.key().to_owned(), answer(field, &request.variables)))
        })
        .collect::<Option<serde_json::Map<_, _>>>();
    if let Some(data) = answered
        && !data.is_empty()
    {
        return FakeResponse::graphql_data(Value::Object(data));
    }
    next_answer(&mut programmed.graphql).unwrap_or_else(|| {
        FakeResponse::json(json!({
            "data": null,
            "errors": [{ "message": "the fake GitHub has no answer for this query" }],
        }))
    })
}

/// The next of the answers `queued`: each given once, in turn, the last
/// again and again.
fn next_answer(queued: &mut VecDeque<FakeResponse>) -> Option<FakeResponse> {
    if queued.len() > 1 {
        queued.pop_front()
    } else {
        queued.front().cloned()
    }
}

/// The GraphQL request `body` holds.
fn parse_graphql(body: &[u8]) -> Result<GraphqlRequest, String> {
    let body: Value =
        serde_json::from_slice(body).map_err(|error| format!("Problems parsing JSON: {error}"))?;
    let query = body["query"]
        .as_str()
        .ok_or("A query attribute must be specified and must be a string.")?
        .to_owned();
    Ok(GraphqlRequest {
        fields: top_level_fields(&query),
        variables: body.get("variables").cloned().unwrap_or(Value::Null),
        query,
    })
}

/// The top-level fields of the first operation of `query`, aliases and
/// arguments and all: enough of GraphQL to tell the nodes of a batch apart.
pub fn top_level_fields(query: &str) -> Vec<GraphqlField> {
    let characters = query.chars().collect::<Vec<_>>();
    let mut at = 0;
    // The operation's own header — `query Name($a: Int)` — ends at its
    // selection's opening brace.
    while at < characters.len() && characters[at] != '{' {
        if characters[at] == '"' {
            at = past_string(&characters, at);
        } else {
            at += 1;
        }
    }
    at += 1;
    let mut fields = Vec::new();
    loop {
        at = past_ignored(&characters, at);
        let Some(&character) = characters.get(at) else {
            break;
        };
        if character == '}' {
            break;
        }
        if character == '.' {
            // A fragment spread or inline fragment counts as no field.
            while characters.get(at) == Some(&'.') {
                at += 1;
            }
            at = past_ignored(&characters, at);
            let (_, after) = name_at(&characters, at);
            at = past_ignored(&characters, after);
            if characters.get(at).is_some_and(|c| c.is_alphabetic()) {
                let (_, after) = name_at(&characters, at);
                at = past_ignored(&characters, after);
            }
            if characters.get(at) == Some(&'{') {
                at = past_balanced(&characters, at, '{', '}');
            }
            continue;
        }
        let (first, after) = name_at(&characters, at);
        if first.is_empty() {
            at += 1;
            continue;
        }
        at = past_ignored(&characters, after);
        let (alias, name) = if characters.get(at) == Some(&':') {
            at = past_ignored(&characters, at + 1);
            let (name, after) = name_at(&characters, at);
            at = past_ignored(&characters, after);
            (Some(first), name)
        } else {
            (None, first)
        };
        let mut arguments = String::new();
        if characters.get(at) == Some(&'(') {
            let end = past_balanced(&characters, at, '(', ')');
            arguments = characters[at + 1..end - 1].iter().collect();
            at = past_ignored(&characters, end);
        }
        while characters.get(at) == Some(&'@') {
            let (_, after) = name_at(&characters, at + 1);
            at = past_ignored(&characters, after);
            if characters.get(at) == Some(&'(') {
                at = past_ignored(&characters, past_balanced(&characters, at, '(', ')'));
            }
        }
        if characters.get(at) == Some(&'{') {
            at = past_balanced(&characters, at, '{', '}');
        }
        fields.push(GraphqlField {
            alias,
            name,
            arguments: arguments.trim().to_owned(),
        });
    }
    fields
}

/// Past whitespace, commas and comments from `at`.
fn past_ignored(characters: &[char], mut at: usize) -> usize {
    while let Some(&character) = characters.get(at) {
        if character.is_whitespace() || character == ',' {
            at += 1;
        } else if character == '#' {
            while characters.get(at).is_some_and(|&c| c != '\n') {
                at += 1;
            }
        } else {
            break;
        }
    }
    at
}

/// The name at `at`, and where it ends.
fn name_at(characters: &[char], mut at: usize) -> (String, usize) {
    let start = at;
    while characters
        .get(at)
        .is_some_and(|&c| c.is_alphanumeric() || c == '_')
    {
        at += 1;
    }
    (characters[start..at].iter().collect(), at)
}

/// Past the string starting at `at`, block strings included.
fn past_string(characters: &[char], at: usize) -> usize {
    if characters[at..].starts_with(&['"', '"', '"']) {
        let mut at = at + 3;
        while at < characters.len() && !characters[at..].starts_with(&['"', '"', '"']) {
            at += 1;
        }
        return (at + 3).min(characters.len());
    }
    let mut at = at + 1;
    while let Some(&character) = characters.get(at) {
        at += 1;
        match character {
            '\\' => at += 1,
            '"' => break,
            _ => {}
        }
    }
    at.min(characters.len())
}

/// Past the `open`…`close` group starting at `at`, strings and nested
/// groups within it included.
fn past_balanced(characters: &[char], mut at: usize, open: char, close: char) -> usize {
    let mut depth = 0;
    while let Some(&character) = characters.get(at) {
        if character == '"' {
            at = past_string(characters, at);
            continue;
        }
        at += 1;
        if character == open {
            depth += 1;
        } else if character == close {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
    at
}
