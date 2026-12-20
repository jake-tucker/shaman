//! Staged HTTP/3 pairing client speaking Shaman's pairing protocol, request
//! bodies, gzip decoding, health checks, two-phase enrolment (`Prepare` +
//! `Commit` over distinct fresh connections with at-most-once Commit delivery),
//! and `PairingUpdateStream` over `noq` + `h3` (#1185).

use std::{
    fmt,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri, header, uri::PathAndQuery};
use http_body::Frame;
use http_body_util::{BodyExt as _, Full, Limited};
use shaman_identity::{Fingerprint, IdentitySigner, SignContext, SigningClock};
use shaman_pairing::{
    AttemptFailure, Behind, DeliveryDecision, DeliveryPolicy, EnrollmentPhase, EnrollmentRequest,
    EnrollmentResponse, PAIRING_ANSWER_BUDGET, PAIRING_UPDATES_PATH, PAIRING_WITHDRAWAL_PATH,
    PairingFailure, PairingHealth, PairingProtocol, PairingUpdateStream, RequestBody,
    SERVING_IDENTITY_NAME, STREAMS_AT_ONCE,
    compression::{GZIP, Gunzipped, decoded},
    enrollment_outcome_unknown,
    invite_v2::InviteToken,
    pq::enrolment::ENROLL_PATH,
    remove_hop_by_hop_headers,
};
use shaman_protocol::{SessionError, SessionErrorCode};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::{
    admission::{QuicClientConnectError, QuicConnectOptions, connect_quic_with_context},
    facts::{CompletedQuicServerFacts, QuicConnectionAuthError},
    http3::{
        H3BodyError, H3Client, H3ClientError, H3ConfigError, H3ErrorCode, H3Limits, H3ResponseBody,
        H3SendError, H3StreamEvent, H3StreamId,
    },
    pairing::resolve_transport_config,
    tls::{QuicCipherSuitePolicy, QuicPinnedClient},
};

/// Configuration for [`H3PairingClient`] connections.
#[derive(Clone)]
pub struct H3PairingClientConfig {
    /// Pairing protocol version and floor stated on every request and checked
    /// against every server answer (ADR-0078).
    pub protocol: PairingProtocol,
    /// Allowed 256-bit TLS 1.3 cipher suite policy.
    pub cipher_policy: QuicCipherSuitePolicy,
    /// Bounded HTTP/3 and QUIC flow-control / stream limits.
    pub limits: H3Limits,
    /// Shared UDP and packet endpoint. Owns the fixed MTU and path budget.
    pub packet_routes: Option<crate::packet::PacketRoutes>,
    /// Optional explicit transport for a direct-only endpoint.
    pub transport_config: Option<Arc<noq::TransportConfig>>,
    /// Optional bounded stream lifecycle observer.
    pub stream_observer: Option<mpsc::Sender<H3StreamEvent>>,
    /// Optional injectable signing clock for deterministic deadline tests.
    pub clock: Option<Arc<dyn SigningClock>>,
    /// Whether to request `Accept-Encoding: gzip` on pairing requests by default.
    pub request_gzip: bool,
    /// Maximum decoded body bytes read for small JSON pairing answers (`/health`, `/enroll`).
    pub max_answer_bytes: usize,
}

impl Default for H3PairingClientConfig {
    fn default() -> Self {
        Self {
            protocol: PairingProtocol::CURRENT,
            cipher_policy: QuicCipherSuitePolicy::Standard,
            limits: H3Limits::default(),
            packet_routes: None,
            transport_config: None,
            stream_observer: None,
            clock: None,
            request_gzip: true,
            max_answer_bytes: PAIRING_ANSWER_BUDGET,
        }
    }
}

impl H3PairingClientConfig {
    pub fn with_protocol(mut self, protocol: PairingProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    pub fn with_cipher_policy(mut self, policy: QuicCipherSuitePolicy) -> Self {
        self.cipher_policy = policy;
        self
    }

    pub fn with_limits(mut self, limits: H3Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_packet_routes(mut self, routes: crate::packet::PacketRoutes) -> Self {
        self.packet_routes = Some(routes);
        self
    }

    pub fn with_transport_config(mut self, transport: Arc<noq::TransportConfig>) -> Self {
        self.transport_config = Some(transport);
        self
    }

    pub fn with_stream_observer(mut self, observer: mpsc::Sender<H3StreamEvent>) -> Self {
        self.stream_observer = Some(observer);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn SigningClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn with_request_gzip(mut self, enabled: bool) -> Self {
        self.request_gzip = enabled;
        self
    }

    pub fn with_max_answer_bytes(mut self, max_bytes: usize) -> Self {
        self.max_answer_bytes = max_bytes;
        self
    }
}

/// Bundled dial parameters for connecting to a pinned Serving Server over
/// HTTP/3, shared across raw connect, authenticated connect, Prepare, Commit,
/// and two-phase enrolment.
#[derive(Clone)]
pub struct H3PairingDialTarget<'a> {
    pub endpoint: &'a noq::Endpoint,
    pub server_pin: Fingerprint,
    pub client_signer: &'a IdentitySigner,
    pub addr: SocketAddr,
    pub sign_context: SignContext,
    pub config: H3PairingClientConfig,
}

impl<'a> H3PairingDialTarget<'a> {
    /// Creates a dial target with default [`SignContext::local`] and
    /// [`H3PairingClientConfig::default`].
    pub fn new(
        endpoint: &'a noq::Endpoint,
        server_pin: Fingerprint,
        client_signer: &'a IdentitySigner,
        addr: SocketAddr,
    ) -> Self {
        Self {
            endpoint,
            server_pin,
            client_signer,
            addr,
            sign_context: SignContext::local(),
            config: H3PairingClientConfig::default(),
        }
    }

    pub fn with_sign_context(mut self, sign_context: SignContext) -> Self {
        self.sign_context = sign_context;
        self
    }

    pub fn with_config(mut self, config: H3PairingClientConfig) -> Self {
        self.config = config;
        self
    }
}

/// Failure establishing an authenticated HTTP/3 pairing connection.
#[derive(Debug)]
pub enum H3PairingConnectError {
    /// Configuration validation failed before dialling.
    Config(H3ConfigError),
    /// Per-attempt connection or server identity failure (local to this attempt).
    AttemptFailed {
        kind: AttemptFailure,
        detail: String,
    },
    /// Handshake exceeded the enclosing deadline.
    TimedOut,
    /// Handshake was cooperatively cancelled.
    Cancelled,
    /// HTTP/3 protocol setup or `/health` exchange failed at the transport layer.
    Http3(H3ClientError),
    /// The authenticated pinned server reported protocol incompatibility.
    Incompatible(Behind),
    /// The authenticated pinned server returned `401 Unauthorized` on `/health`.
    /// Only this current authenticated revocation marks removal.
    Revoked,
    /// The server returned an unreadable or invalid `/health` response.
    InvalidHealthResponse(String),
}

impl fmt::Display for H3PairingConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(err) => write!(f, "invalid HTTP/3 pairing client config: {err}"),
            Self::AttemptFailed { kind, detail } => {
                write!(f, "HTTP/3 pairing attempt failed ({kind}): {detail}")
            }
            Self::TimedOut => f.write_str("HTTP/3 pairing connect timed out"),
            Self::Cancelled => f.write_str("HTTP/3 pairing connect cancelled"),
            Self::Http3(err) => write!(f, "HTTP/3 pairing client error: {err}"),
            Self::Incompatible(behind) => write!(f, "pairing protocol incompatible: {behind:?}"),
            Self::Revoked => f.write_str("peer was revoked by the authenticated pinned server"),
            Self::InvalidHealthResponse(msg) => {
                write!(f, "invalid pairing health response: {msg}")
            }
        }
    }
}

impl std::error::Error for H3PairingConnectError {}

/// Failure sending a request over an [`H3PairingConnection`], carrying whether
/// the request may have reached the Serving Server.
#[derive(Debug)]
pub struct H3Unanswered {
    /// `true` if request headers may have been transmitted to the server.
    pub delivered: bool,
    /// Underlying HTTP/3 client error.
    pub error: H3ClientError,
}

impl H3Unanswered {
    /// Evaluates retry vs outcome-uncertain policy for this unanswered request.
    pub fn decision(&self, policy: DeliveryPolicy) -> DeliveryDecision {
        policy.on_unanswered(self.delivered)
    }
}

impl fmt::Display for H3Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HTTP/3 pairing request unanswered (delivered={}): {}",
            self.delivered, self.error
        )
    }
}

impl std::error::Error for H3Unanswered {}

/// Error from high-level pairing RPC helpers on [`H3PairingConnection`].
#[derive(Debug)]
pub enum H3PairingClientError {
    /// Transport/HTTP/3 request went unanswered.
    Unanswered(H3Unanswered),
    /// Response body read or budget failed.
    Body(String),
    /// Authenticated health returned an unexpected HTTP status.
    HealthStatus(StatusCode),
    /// Server returned an unexpected HTTP status or unreadable payload.
    Protocol(String),
}

impl fmt::Display for H3PairingClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unanswered(err) => write!(f, "{err}"),
            Self::Body(msg) => write!(f, "failed reading pairing response body: {msg}"),
            Self::HealthStatus(status) => write!(f, "unexpected /health status {status}"),
            Self::Protocol(msg) => write!(f, "invalid pairing response: {msg}"),
        }
    }
}

impl std::error::Error for H3PairingClientError {}

/// Outcome of an authenticated `GET /health` check on an [`H3PairingConnection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H3HealthCheckOutcome {
    /// Compatible authenticated server answered with its health and live grant.
    Compatible(Box<PairingHealth>),
    /// Authenticated pinned server answered `401 Unauthorized` (peer removed).
    Revoked,
    /// Protocol version incompatibility naming which side to update.
    Incompatible(Behind),
}

/// Outcome of opening `GET /v1/pairing/updates` over an [`H3PairingConnection`].
pub enum H3UpdatesOpenOutcome {
    /// Live NDJSON update stream (transparently gunzipped if the server
    /// answered `Content-Encoding: gzip`) ready to read through
    /// [`PairingUpdateStream`].
    Stream(Box<PairingUpdateStream<Gunzipped<H3PairingAnswerBody>>>),
    /// Authenticated pinned server answered `401 Unauthorized` (peer removed).
    Revoked,
    /// Protocol version incompatibility naming which side to update.
    Incompatible(Behind),
}

/// Outcome of `EnrollmentPhase::Prepare` on its own fresh QUIC connection.
pub enum H3PrepareOutcome {
    /// Prepare succeeded without spending the token.
    Prepared {
        response: EnrollmentResponse,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
    /// Server rejected Prepare (or failed the client's protocol floor check)
    /// with a structured [`PairingFailure`], without spending the token.
    Rejected {
        status: StatusCode,
        failure: PairingFailure,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
}

impl fmt::Debug for H3PrepareOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Prepared {
                response,
                connection_id,
                server_facts,
            } => f
                .debug_struct("Prepared")
                .field("response", response)
                .field("connection_id", connection_id)
                .field("server_facts", server_facts)
                .finish(),
            Self::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            } => f
                .debug_struct("Rejected")
                .field("status", status)
                .field("code", &failure.code)
                .field("message", &failure.message)
                .field("connection_id", connection_id)
                .field("server_facts", server_facts)
                .finish(),
        }
    }
}

/// Outcome of `EnrollmentPhase::Commit` on its own distinct fresh QUIC connection.
pub enum H3CommitOutcome {
    /// Commit succeeded atomically and spent the token.
    Committed {
        response: EnrollmentResponse,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
    /// Server rejected Commit with a structured [`PairingFailure`] (e.g. `InviteSpent`).
    Rejected {
        status: StatusCode,
        failure: PairingFailure,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
    /// Commit may have reached the server and its reply was lost. Callers MUST
    /// NOT retry Commit, MUST discard provisional changes, and MUST keep any
    /// existing pairing intact.
    OutcomeUnknown {
        failure: PairingFailure,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
}

impl fmt::Debug for H3CommitOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Committed {
                response,
                connection_id,
                server_facts,
            } => f
                .debug_struct("Committed")
                .field("response", response)
                .field("connection_id", connection_id)
                .field("server_facts", server_facts)
                .finish(),
            Self::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            } => f
                .debug_struct("Rejected")
                .field("status", status)
                .field("code", &failure.code)
                .field("message", &failure.message)
                .field("connection_id", connection_id)
                .field("server_facts", server_facts)
                .finish(),
            Self::OutcomeUnknown {
                failure,
                connection_id,
                server_facts,
            } => f
                .debug_struct("OutcomeUnknown")
                .field("code", &failure.code)
                .field("message", &failure.message)
                .field("connection_id", connection_id)
                .field("server_facts", server_facts)
                .finish(),
        }
    }
}

/// Result of a full two-phase (`Prepare` + `Commit`) enrolment across two
/// distinct fresh QUIC connections.
#[derive(Debug)]
pub struct H3TwoPhaseEnrollment {
    pub prepare_connection_id: usize,
    pub commit_connection_id: usize,
    pub prepare: EnrollmentResponse,
    pub commit: H3CommitOutcome,
    pub server_facts: CompletedQuicServerFacts,
}

/// Failure during HTTP/3 two-phase enrolment before Commit reached the wire.
#[derive(Debug)]
pub enum H3EnrollmentError {
    /// Invalid request (e.g. wrong phase passed to helper).
    InvalidRequest(String),
    /// Connection attempt failed before sending the enrolment request.
    Connect(H3PairingConnectError),
    /// Request failed without possible server processing (`delivered == false`)
    /// or Prepare lost its reply (Prepare is repeatable and does not spend).
    Undelivered(H3Unanswered),
    /// Response body or JSON decoding failed.
    InvalidResponse(String),
}

impl fmt::Display for H3EnrollmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid enrolment request: {msg}"),
            Self::Connect(err) => write!(f, "enrolment connect failed: {err}"),
            Self::Undelivered(err) => write!(f, "enrolment request undelivered: {err}"),
            Self::InvalidResponse(msg) => write!(f, "invalid enrolment response: {msg}"),
        }
    }
}

impl std::error::Error for H3EnrollmentError {}

/// Streaming HTTP/3 pairing answer body holding a concurrent-stream semaphore
/// place and the underlying HTTP/3 client/driver handles until the body
/// finishes or is dropped/cancelled, matching HTTP/2's behaviour of letting
/// open response streams drain cleanly when a carrier retires or is dropped.
pub struct H3PairingAnswerBody {
    body: H3ResponseBody,
    _place: Option<OwnedSemaphorePermit>,
    _h3: H3Client,
    _driver: Arc<DriverLifecycleGuard>,
}

impl H3PairingAnswerBody {
    /// Returns the QUIC stream identifier carrying this response.
    pub fn stream_id(&self) -> H3StreamId {
        self.body.stream_id()
    }

    /// Immediately cancels receiving with `H3_REQUEST_CANCELLED` (`0x10c`) and
    /// resets any unfinished upload.
    pub fn cancel(&mut self) {
        self.body.cancel();
    }

    /// Immediately stops receiving with an explicit HTTP/3 error code.
    pub fn stop_sending(&mut self, code: H3ErrorCode) {
        self.body.stop_sending(code);
    }
}

impl fmt::Debug for H3PairingAnswerBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H3PairingAnswerBody")
            .field("stream_id", &self.body.stream_id())
            .finish()
    }
}

impl http_body::Body for H3PairingAnswerBody {
    type Data = Bytes;
    type Error = H3BodyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

struct DriverLifecycleGuard {
    quic: noq::Connection,
    driver_abort: tokio::task::AbortHandle,
}

impl Drop for DriverLifecycleGuard {
    fn drop(&mut self) {
        self.quic.close(
            noq::VarInt::from_u64(H3ErrorCode::H3_NO_ERROR.value()).unwrap_or(noq::VarInt::MAX),
            b"pairing connection dropped",
        );
        self.driver_abort.abort();
    }
}

/// Cloneable handle to one freshly authenticated HTTP/3 pairing connection.
#[derive(Clone)]
pub struct H3PairingConnection {
    pub(crate) enrolled_client: Option<Fingerprint>,
    paths: Option<crate::packet::ClientPaths>,
    h3: H3Client,
    server_facts: CompletedQuicServerFacts,
    places: Arc<Semaphore>,
    protocol: PairingProtocol,
    request_gzip: bool,
    max_answer_bytes: usize,
    driver: Arc<DriverLifecycleGuard>,
}

impl fmt::Debug for H3PairingConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H3PairingConnection")
            .field("stable_id", &self.stable_id())
            .field("server_facts", &self.server_facts)
            .field("protocol", &self.protocol)
            .finish()
    }
}

impl H3PairingConnection {
    pub fn paths(&self) -> Option<&crate::packet::ClientPaths> {
        self.paths.as_ref()
    }

    pub(crate) fn from_established(
        enrolled_client: Option<Fingerprint>,
        paths: Option<crate::packet::ClientPaths>,
        h3: H3Client,
        server_facts: CompletedQuicServerFacts,
        connection: noq::Connection,
        driver_abort: tokio::task::AbortHandle,
        config: &H3PairingClientConfig,
    ) -> Self {
        Self {
            enrolled_client,
            paths,
            h3,
            server_facts,
            places: Arc::new(Semaphore::new(STREAMS_AT_ONCE as usize)),
            protocol: config.protocol,
            request_gzip: config.request_gzip,
            max_answer_bytes: config.max_answer_bytes,
            driver: Arc::new(DriverLifecycleGuard {
                quic: connection,
                driver_abort,
            }),
        }
    }

    /// Immutable verified server facts proven by this connection's fresh mTLS
    /// 1.3 handshake.
    pub fn server_facts(&self) -> &CompletedQuicServerFacts {
        &self.server_facts
    }

    /// Unique local QUIC connection identifier (`noq::Connection::stable_id()`).
    pub fn stable_id(&self) -> usize {
        self.h3.quic_connection().stable_id()
    }

    /// Underlying QUIC [`noq::Connection`].
    pub fn quic_connection(&self) -> &noq::Connection {
        self.h3.quic_connection()
    }

    /// Returns the number of currently unclaimed bidirectional peer-stop watchers.
    pub fn unclaimed_stop_watchers(&self) -> usize {
        self.h3.unclaimed_stop_watchers()
    }

    /// Returns the number of currently available request stream places (out of [`STREAMS_AT_ONCE`]).
    pub fn available_stream_places(&self) -> usize {
        self.places.available_permits()
    }

    /// Sends a pairing request carrying Shaman's standard whole [`RequestBody`]
    /// (`Full<Bytes>`), applying `https://shaman-serving.invalid` authority,
    /// `PairingProtocol` headers, and optional `Accept-Encoding: gzip`.
    pub async fn send_pairing_request(
        &self,
        request: Request<RequestBody>,
    ) -> Result<Response<H3PairingAnswerBody>, H3Unanswered> {
        self.send_streaming_request(request).await
    }

    /// Sends a pairing request carrying any streaming [`http_body::Body`].
    pub async fn send_streaming_request<B>(
        &self,
        mut request: Request<B>,
    ) -> Result<Response<H3PairingAnswerBody>, H3Unanswered>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Send + 'static,
    {
        let path_and_query = request
            .uri()
            .path_and_query()
            .cloned()
            .unwrap_or_else(|| PathAndQuery::from_static("/"));

        // Mirror HTTP/2 `Carrier::send`: `PAIRING_UPDATES_PATH` uses the
        // reserved 101st stream slot so it never competes with API calls.
        let place = if path_and_query.path() == PAIRING_UPDATES_PATH {
            None
        } else {
            let Ok(permit) = Arc::clone(&self.places).acquire_owned().await else {
                return Err(H3Unanswered {
                    delivered: false,
                    error: H3ClientError::DriverClosed,
                });
            };
            Some(permit)
        };

        *request.uri_mut() = Uri::builder()
            .scheme("https")
            .authority(SERVING_IDENTITY_NAME)
            .path_and_query(path_and_query)
            .build()
            .expect("pairing path forms a valid https URI");

        for (name, value) in self.protocol.stated() {
            if let Some(name) = name {
                request.headers_mut().entry(name).or_insert(value);
            }
        }
        if self.request_gzip && !request.headers().contains_key(header::ACCEPT_ENCODING) {
            request
                .headers_mut()
                .insert(header::ACCEPT_ENCODING, HeaderValue::from_static(GZIP));
        }

        match self.h3.send_request_tracked(request).await {
            Ok(response) => {
                let h3 = self.h3.clone();
                let driver = Arc::clone(&self.driver);
                Ok(response.map(|body| H3PairingAnswerBody {
                    body,
                    _place: place,
                    _h3: h3,
                    _driver: driver,
                }))
            }
            Err(H3SendError { error, delivered }) => Err(H3Unanswered { delivered, error }),
        }
    }

    /// Sends a pairing request and passes the response through Shaman's shared
    /// [`shaman_pairing::compression::decoded`] decoder and hop-by-hop header
    /// stripper, matching HTTP/2 `remote_answer` behaviour.
    pub async fn send_decoded(
        &self,
        request: Request<RequestBody>,
    ) -> Result<Response<Gunzipped<H3PairingAnswerBody>>, H3Unanswered> {
        let response = self.send_pairing_request(request).await?;
        let (mut parts, body) = decoded(response).into_parts();
        remove_hop_by_hop_headers(&mut parts.headers);
        Ok(Response::from_parts(parts, body))
    }

    /// Runs an authenticated `GET /health` compatibility check on this very
    /// connection, decoding gzip transparently and distinguishing compatible
    /// health, protocol incompatibility, and authenticated `401` revocation
    /// from the pinned server.
    pub async fn check_health(&self) -> Result<H3HealthCheckOutcome, H3PairingClientError> {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/health")
            .body(Full::new(Bytes::new()))
            .expect("static GET /health request is valid");
        let response = self
            .send_decoded(req)
            .await
            .map_err(H3PairingClientError::Unanswered)?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Ok(H3HealthCheckOutcome::Revoked);
        }
        if status != StatusCode::OK && status != StatusCode::CONFLICT {
            return Err(H3PairingClientError::HealthStatus(status));
        }
        let headers = response.headers().clone();
        let bytes = read_bounded_body(response.into_body(), self.max_answer_bytes).await?;
        if let Some(behind) = classify_behind_response(status, &headers, &bytes, self.protocol) {
            return Ok(H3HealthCheckOutcome::Incompatible(behind));
        }
        if status != StatusCode::OK {
            return Err(H3PairingClientError::HealthStatus(status));
        }
        let health: PairingHealth = serde_json::from_slice(&bytes)
            .map_err(|err| H3PairingClientError::Protocol(format!("decode /health JSON: {err}")))?;
        if !self.protocol.speaks_with(health.protocol_version) {
            return Ok(H3HealthCheckOutcome::Incompatible(Behind::Server));
        }
        Ok(H3HealthCheckOutcome::Compatible(Box::new(health)))
    }

    /// One bounded exchange on this same authenticated connection. No
    /// redial, forwarding, error payload or retry on possible delivery.
    #[cfg(feature = "test-support")]
    pub async fn coordinate_probes(
        &self,
        probes: &mut crate::packet::shared::probes::Probes,
    ) -> bool {
        self.exchange_probes(probes).await.is_ok()
    }

    pub(crate) async fn exchange_probes(
        &self,
        probes: &mut crate::packet::shared::probes::Probes,
    ) -> Result<(), crate::packet::traversal::Failure> {
        use crate::packet::{shared::probes::ProbeError, traversal::Failure};
        use shaman_pairing::probes::{MAX_BYTES, PATH, VERSION, supported};
        use shaman_pairing::traversal_event;
        use tokio::time::{Instant, timeout_at};

        let start = Instant::now();
        // A failed preflight has not disclosed or consumed any candidates.
        if self.protocol.version < VERSION
            || !self
                .enrolled_client
                .is_some_and(|pin| probes.matches(pin, self.server_facts.peer_fingerprint()))
        {
            traversal_event!("client probe preflight skipped: incompatible pairing or identity");
            return Err(Failure::Denied);
        }
        let deadline = Instant::now() + probes.window();
        let health = match timeout_at(deadline, self.check_health()).await {
            Ok(Ok(H3HealthCheckOutcome::Compatible(health)))
                if health.protocol_version >= VERSION =>
            {
                health
            }
            Ok(Ok(_)) => return Err(Failure::Denied),
            Ok(Err(H3PairingClientError::HealthStatus(status))) if denies_traversal(status) => {
                return Err(Failure::Denied);
            }
            _ => return Err(Failure::Exchange),
        };
        let ready = supported(health.protocol_version, &health.transport_support);
        traversal_event!(
            "client probe preflight server_ready={ready} elapsed_ms={} window_ms={}",
            start.elapsed().as_millis(),
            probes.window().as_millis()
        );
        if !ready {
            return Err(Failure::NotReady);
        }
        if Instant::now() >= deadline {
            return Err(Failure::Exchange);
        }
        let Some(offer) = probes.begin(Instant::now().into_std()) else {
            traversal_event!("client could not stage probe offer");
            return Err(Failure::Reflection);
        };
        traversal_event!(
            "client probe offer ipv4={:?} ipv6={:?}",
            offer.ipv4,
            offer.ipv6
        );
        let exchange = async {
            let request = Request::post(PATH)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&offer).map_err(|_| Failure::Exchange)?,
                )))
                .map_err(|_| Failure::Exchange)?;
            let response = self
                .send_pairing_request(request)
                .await
                .map_err(|_| Failure::Exchange)?;
            traversal_event!(
                "client probe response status={} elapsed_ms={}",
                response.status(),
                start.elapsed().as_millis()
            );
            let status = response.status();
            if status == StatusCode::NOT_FOUND {
                return Err(Failure::NotReady);
            }
            if denies_traversal(status) {
                return Err(Failure::Denied);
            }
            // A request-body timeout also returns 400. Never replay the
            // offer, even when this exchange is eligible for a fresh try.
            if status != StatusCode::OK && status != StatusCode::CONFLICT {
                return Err(Failure::Exchange);
            }
            let (parts, body) = response.into_parts();
            let bytes = read_bounded_body(body, MAX_BYTES)
                .await
                .map_err(|_| Failure::Exchange)?;
            if classify_behind_response(status, &parts.headers, &bytes, self.protocol).is_some() {
                return Err(Failure::Denied);
            }
            if status != StatusCode::OK {
                return Err(Failure::Exchange);
            }
            if shaman_pairing::stated_version(&parts.headers)
                .is_none_or(|version| version < VERSION)
            {
                return Err(Failure::Denied);
            }
            let answer = serde_json::from_slice(&bytes).map_err(|_| Failure::Exchange)?;
            probes
                .finish(answer, Instant::now().into_std())
                .map_err(|error| match error {
                    ProbeError::Denied => Failure::Denied,
                    ProbeError::Unavailable => Failure::Exchange,
                })
        };
        let result = timeout_at(deadline, exchange).await;
        if !matches!(result, Ok(Ok(()))) {
            traversal_event!("client probe exchange failed timeout={}", result.is_err());
            probes.cancel();
        }
        result.unwrap_or(Err(Failure::Exchange))
    }

    /// Opens the live `GET /v1/pairing/updates` NDJSON feed over this connection,
    /// returning a [`PairingUpdateStream`] transparently gunzipped through
    /// [`shaman_pairing::compression::decoded`].
    pub async fn open_updates(&self) -> Result<H3UpdatesOpenOutcome, H3PairingClientError> {
        let req = Request::builder()
            .method(Method::GET)
            .uri(PAIRING_UPDATES_PATH)
            .body(Full::new(Bytes::new()))
            .expect("static GET /v1/pairing/updates request is valid");
        let response = self
            .send_decoded(req)
            .await
            .map_err(H3PairingClientError::Unanswered)?;
        let status = response.status();
        let headers = response.headers().clone();

        if status == StatusCode::UNAUTHORIZED {
            return Ok(H3UpdatesOpenOutcome::Revoked);
        }
        if status != StatusCode::OK {
            let bytes = read_bounded_body(response.into_body(), self.max_answer_bytes).await?;
            if let Some(behind) = classify_behind_response(status, &headers, &bytes, self.protocol)
            {
                return Ok(H3UpdatesOpenOutcome::Incompatible(behind));
            }
            return Err(H3PairingClientError::Protocol(format!(
                "unexpected /v1/pairing/updates status {status}"
            )));
        }
        if !self.protocol.speaks_with_stated(&headers) {
            return Ok(H3UpdatesOpenOutcome::Incompatible(Behind::Server));
        }
        Ok(H3UpdatesOpenOutcome::Stream(Box::new(
            PairingUpdateStream::new(response.into_body()),
        )))
    }

    /// Sends `POST /v1/pairing/withdrawal` to withdraw this peer's own pairing.
    pub async fn withdraw(&self) -> Result<StatusCode, H3PairingClientError> {
        let req = Request::builder()
            .method(Method::POST)
            .uri(PAIRING_WITHDRAWAL_PATH)
            .body(Full::new(Bytes::new()))
            .expect("static withdrawal request is valid");
        let response = self
            .send_decoded(req)
            .await
            .map_err(H3PairingClientError::Unanswered)?;
        let status = response.status();
        let _ = read_bounded_body(response.into_body(), self.max_answer_bytes).await?;
        Ok(status)
    }

    /// Sends an HTTP/3 `GOAWAY` frame via the independent control driver.
    pub async fn shutdown(&self) -> Result<(), H3ClientError> {
        self.h3.shutdown().await
    }

    /// Immediately closes the underlying QUIC connection with `code` and stops
    /// the background HTTP/3 control driver.
    pub fn close(&self, code: H3ErrorCode, reason: &[u8]) {
        self.places.close();
        self.h3.close(code, reason);
        self.driver.driver_abort.abort();
    }
}

enum EnrollmentExchangeOutcome {
    Accepted {
        response: EnrollmentResponse,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
    Rejected {
        status: StatusCode,
        failure: PairingFailure,
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
    UncertainReply {
        connection_id: usize,
        server_facts: CompletedQuicServerFacts,
    },
}

/// High-level staged HTTP/3 pairing client entrypoints over an isolated
/// [`noq::Endpoint`].
pub struct H3PairingClient;

impl H3PairingClient {
    /// Opens one fresh mutual TLS 1.3 QUIC + HTTP/3 connection pinned strictly
    /// to `target.server_pin` (32 bytes), without sending `/health`.
    pub async fn connect_raw(
        target: &H3PairingDialTarget<'_>,
        enrollment_token: Option<InviteToken>,
    ) -> Result<H3PairingConnection, H3PairingConnectError> {
        let transport_config = resolve_transport_config(
            &target.config.limits,
            target.config.packet_routes.as_ref(),
            target.config.transport_config.clone(),
        )
        .map_err(H3PairingConnectError::Config)?;

        let pinned = QuicPinnedClient::new(
            target.server_pin,
            target.client_signer,
            enrollment_token.as_ref(),
            target.config.cipher_policy,
        )
        .map_err(|err| H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::ConnectionFailed,
            detail: err.to_string(),
        })?;

        let mut opts = QuicConnectOptions::default()
            .with_sign_context(target.sign_context.clone())
            .with_transport_config(transport_config);
        if let Some(clock) = target.config.clock.clone() {
            opts = opts.with_clock(clock);
        }

        let established = connect_quic_with_context(
            target.endpoint,
            &pinned,
            target.addr,
            SERVING_IDENTITY_NAME,
            opts,
        )
        .await
        .map_err(map_quic_connect_error)?;

        let (h3, driver) = H3Client::connect_with_observer(
            established.connection.clone(),
            target.config.limits,
            target.config.stream_observer.clone(),
        )
        .await
        .map_err(H3PairingConnectError::Http3)?;

        let paths = target
            .config
            .packet_routes
            .as_ref()
            .filter(|r| {
                established.connection.is_multipath_enabled()
                    || r.owner(target.addr) != Some(crate::RouteOwner::Direct)
            })
            .map(|r| r.client(&established.connection, target.addr))
            .transpose()
            .map_err(|err| H3PairingConnectError::AttemptFailed {
                kind: AttemptFailure::ConnectionFailed,
                detail: err.to_string(),
            })?;
        let driver_task = tokio::spawn(async move {
            let _ = driver.run().await;
        });

        Ok(H3PairingConnection::from_established(
            enrollment_token
                .is_none()
                .then(|| target.client_signer.fingerprint()),
            paths,
            h3,
            established.authenticated,
            established.connection,
            driver_task.abort_handle(),
            &target.config,
        ))
    }

    /// Opens an ordinary paired HTTP/3 connection requiring BOTH fresh mutual
    /// TLS 1.3 authentication to `target.server_pin` AND a compatible
    /// authenticated `GET /health` response on that very connection.
    pub async fn connect_authenticated(
        target: &H3PairingDialTarget<'_>,
    ) -> Result<(H3PairingConnection, PairingHealth), H3PairingConnectError> {
        let conn = Self::connect_raw(target, None).await?;

        match conn.check_health().await {
            Ok(H3HealthCheckOutcome::Compatible(health)) => Ok((conn, *health)),
            Ok(H3HealthCheckOutcome::Revoked) => {
                conn.close(H3ErrorCode::H3_NO_ERROR, b"revoked");
                Err(H3PairingConnectError::Revoked)
            }
            Ok(H3HealthCheckOutcome::Incompatible(behind)) => {
                conn.close(H3ErrorCode::H3_NO_ERROR, b"incompatible");
                Err(H3PairingConnectError::Incompatible(behind))
            }
            Err(H3PairingClientError::Unanswered(unanswered)) => {
                conn.close(H3ErrorCode::H3_NO_ERROR, b"health unanswered");
                Err(H3PairingConnectError::Http3(unanswered.error))
            }
            Err(err @ H3PairingClientError::HealthStatus(_)) => {
                conn.close(H3ErrorCode::H3_NO_ERROR, b"invalid health");
                Err(H3PairingConnectError::InvalidHealthResponse(
                    err.to_string(),
                ))
            }
            Err(H3PairingClientError::Body(msg) | H3PairingClientError::Protocol(msg)) => {
                conn.close(H3ErrorCode::H3_NO_ERROR, b"invalid health");
                Err(H3PairingConnectError::InvalidHealthResponse(msg))
            }
        }
    }

    /// Executes `EnrollmentPhase::Prepare` on its own fresh QUIC connection
    /// carrying `token` solely in the client leaf CommonName, verifies the
    /// server meets `target.config.protocol.floor` before returning, and closes
    /// that connection so `Commit` always runs on a distinct connection.
    pub async fn prepare_enrolment(
        target: &H3PairingDialTarget<'_>,
        token: InviteToken,
        request: &EnrollmentRequest,
    ) -> Result<H3PrepareOutcome, H3EnrollmentError> {
        if !matches!(request.phase, EnrollmentPhase::Prepare) {
            return Err(H3EnrollmentError::InvalidRequest(
                "prepare_enrolment requires EnrollmentPhase::Prepare".into(),
            ));
        }
        match Self::exchange_enrollment(target, token, request, b"prepare complete").await? {
            EnrollmentExchangeOutcome::Accepted {
                response,
                connection_id,
                server_facts,
            } => Ok(H3PrepareOutcome::Prepared {
                response,
                connection_id,
                server_facts,
            }),
            EnrollmentExchangeOutcome::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            } => Ok(H3PrepareOutcome::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            }),
            EnrollmentExchangeOutcome::UncertainReply { .. } => Err(
                H3EnrollmentError::InvalidResponse("Prepare response body interrupted".into()),
            ),
        }
    }

    /// Executes `EnrollmentPhase::Commit` on its own distinct fresh QUIC
    /// connection under [`DeliveryPolicy::AtMostOnce`].
    ///
    /// If Commit may have reached the server and the reply is lost, returns
    /// `Ok(H3CommitOutcome::OutcomeUnknown { .. })` without retrying so no
    /// duplicate Commit is ever submitted.
    pub async fn commit_enrolment(
        target: &H3PairingDialTarget<'_>,
        token: InviteToken,
        request: &EnrollmentRequest,
    ) -> Result<H3CommitOutcome, H3EnrollmentError> {
        if !matches!(request.phase, EnrollmentPhase::Commit) {
            return Err(H3EnrollmentError::InvalidRequest(
                "commit_enrolment requires EnrollmentPhase::Commit".into(),
            ));
        }
        match Self::exchange_enrollment(target, token, request, b"commit complete").await? {
            EnrollmentExchangeOutcome::Accepted {
                response,
                connection_id,
                server_facts,
            } => Ok(H3CommitOutcome::Committed {
                response,
                connection_id,
                server_facts,
            }),
            EnrollmentExchangeOutcome::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            } => Ok(H3CommitOutcome::Rejected {
                status,
                failure,
                connection_id,
                server_facts,
            }),
            EnrollmentExchangeOutcome::UncertainReply {
                connection_id,
                server_facts,
            } => Ok(H3CommitOutcome::OutcomeUnknown {
                failure: enrollment_outcome_unknown(),
                connection_id,
                server_facts,
            }),
        }
    }

    /// Executes full two-phase (`Prepare` then `Commit`) enrolment across two
    /// strictly distinct fresh QUIC connections, refusing an out-of-floor
    /// server on `Prepare` before `Commit` ever spends the invite token.
    pub async fn enrol_two_phase(
        target: &H3PairingDialTarget<'_>,
        token: InviteToken,
        hostname: Option<String>,
    ) -> Result<Result<H3TwoPhaseEnrollment, (StatusCode, PairingFailure)>, H3EnrollmentError> {
        let prepare_req = EnrollmentRequest {
            hostname: hostname.clone(),
            protocol_version: target.config.protocol.version,
            offer: None,
            phase: EnrollmentPhase::Prepare,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };
        let (prepare_resp, prepare_connection_id) =
            match Self::prepare_enrolment(target, token.clone(), &prepare_req).await? {
                H3PrepareOutcome::Prepared {
                    response,
                    connection_id,
                    ..
                } => (response, connection_id),
                H3PrepareOutcome::Rejected {
                    status, failure, ..
                } => return Ok(Err((status, failure))),
            };

        let commit_req = EnrollmentRequest {
            hostname,
            protocol_version: target.config.protocol.version,
            offer: None,
            phase: EnrollmentPhase::Commit,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };
        let commit = Self::commit_enrolment(target, token, &commit_req).await?;

        let (commit_connection_id, server_facts) = match &commit {
            H3CommitOutcome::Committed {
                connection_id,
                server_facts,
                ..
            }
            | H3CommitOutcome::Rejected {
                connection_id,
                server_facts,
                ..
            }
            | H3CommitOutcome::OutcomeUnknown {
                connection_id,
                server_facts,
                ..
            } => (*connection_id, server_facts.clone()),
        };

        Ok(Ok(H3TwoPhaseEnrollment {
            prepare_connection_id,
            commit_connection_id,
            prepare: prepare_resp,
            commit,
            server_facts,
        }))
    }

    async fn exchange_enrollment(
        target: &H3PairingDialTarget<'_>,
        token: InviteToken,
        request: &EnrollmentRequest,
        close_reason: &[u8],
    ) -> Result<EnrollmentExchangeOutcome, H3EnrollmentError> {
        let protocol = target.config.protocol;
        let max_bytes = target.config.max_answer_bytes;
        let policy = DeliveryPolicy::for_enrollment(request.phase);

        let conn = Self::connect_raw(target, Some(token))
            .await
            .map_err(H3EnrollmentError::Connect)?;
        let connection_id = conn.stable_id();
        let server_facts = conn.server_facts().clone();
        let http_req = build_enrollment_http_request(request)?;
        let res = conn.send_decoded(http_req).await;

        let outcome = match res {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                match read_bounded_body(response.into_body(), max_bytes).await {
                    Ok(body) => {
                        if status == StatusCode::OK {
                            if !protocol.speaks_with_stated(&headers) {
                                Ok(EnrollmentExchangeOutcome::Rejected {
                                    status: StatusCode::CONFLICT,
                                    failure: Behind::Server.pairing_refused(),
                                    connection_id,
                                    server_facts,
                                })
                            } else {
                                let parsed: EnrollmentResponse = serde_json::from_slice(&body)
                                    .map_err(|err| {
                                        H3EnrollmentError::InvalidResponse(format!(
                                            "decode EnrollmentResponse: {err}"
                                        ))
                                    })?;
                                if !protocol.speaks_with(parsed.protocol_version) {
                                    Ok(EnrollmentExchangeOutcome::Rejected {
                                        status: StatusCode::CONFLICT,
                                        failure: Behind::Server.pairing_refused(),
                                        connection_id,
                                        server_facts,
                                    })
                                } else {
                                    Ok(EnrollmentExchangeOutcome::Accepted {
                                        response: parsed,
                                        connection_id,
                                        server_facts,
                                    })
                                }
                            }
                        } else {
                            let failure = parse_error_failure(status, &body);
                            Ok(EnrollmentExchangeOutcome::Rejected {
                                status,
                                failure,
                                connection_id,
                                server_facts,
                            })
                        }
                    }
                    Err(err) => {
                        if matches!(policy, DeliveryPolicy::AtMostOnce) {
                            Ok(EnrollmentExchangeOutcome::UncertainReply {
                                connection_id,
                                server_facts,
                            })
                        } else {
                            Err(H3EnrollmentError::InvalidResponse(err.to_string()))
                        }
                    }
                }
            }
            Err(unanswered) => match unanswered.decision(policy) {
                DeliveryDecision::OutcomeUncertain => {
                    Ok(EnrollmentExchangeOutcome::UncertainReply {
                        connection_id,
                        server_facts,
                    })
                }
                DeliveryDecision::FallbackAllowed => {
                    Err(H3EnrollmentError::Undelivered(unanswered))
                }
            },
        };

        conn.close(H3ErrorCode::H3_NO_ERROR, close_reason);
        outcome
    }
}

fn build_enrollment_http_request(
    request: &EnrollmentRequest,
) -> Result<Request<RequestBody>, H3EnrollmentError> {
    let payload = serde_json::to_vec(request)
        .map_err(|err| H3EnrollmentError::InvalidRequest(err.to_string()))?;
    Request::builder()
        .method(Method::POST)
        .uri(ENROLL_PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(payload)))
        .map_err(|err| H3EnrollmentError::InvalidRequest(err.to_string()))
}

async fn read_bounded_body<B>(body: B, limit: usize) -> Result<Bytes, H3PairingClientError>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    Limited::new(body, limit)
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .map_err(|err| H3PairingClientError::Body(err.to_string()))
}

fn denies_traversal(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::UPGRADE_REQUIRED
    )
}

fn classify_behind_response(
    status: StatusCode,
    headers: &http::HeaderMap,
    body: &[u8],
    protocol: PairingProtocol,
) -> Option<Behind> {
    if status == StatusCode::CONFLICT
        && let Ok(error) = serde_json::from_slice::<SessionError>(body)
    {
        match error.code {
            SessionErrorCode::PairingPeerBehind => return Some(Behind::Peer),
            SessionErrorCode::PairingServerBehind => return Some(Behind::Server),
            _ => {}
        }
    }
    if status == StatusCode::OK && !protocol.speaks_with_stated(headers) {
        return Some(Behind::Server);
    }
    None
}

fn parse_error_failure(status: StatusCode, body: &[u8]) -> PairingFailure {
    if let Ok(err) = serde_json::from_slice::<SessionError>(body) {
        return PairingFailure::new(err.code, err.message);
    }
    PairingFailure::new(
        SessionErrorCode::PairingConnectionFailed,
        format!("serving server returned HTTP {status}"),
    )
}

fn map_quic_connect_error(err: QuicClientConnectError) -> H3PairingConnectError {
    match err {
        QuicClientConnectError::TimedOut => H3PairingConnectError::TimedOut,
        QuicClientConnectError::Cancelled => H3PairingConnectError::Cancelled,
        QuicClientConnectError::PeerAuth {
            failure,
            connection,
        } => H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::from(*failure),
            detail: connection.to_string(),
        },
        QuicClientConnectError::AuthInvariant(auth) => {
            let detail = auth.to_string();
            let kind = match auth {
                QuicConnectionAuthError::WrongServerPin { expected, actual } => {
                    AttemptFailure::WrongPin { expected, actual }
                }
                _ => AttemptFailure::FailedProof,
            };
            H3PairingConnectError::AttemptFailed { kind, detail }
        }
        QuicClientConnectError::Config(err) => H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::ConnectionFailed,
            detail: err.to_string(),
        },
        QuicClientConnectError::Connect(err) => H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::ConnectionFailed,
            detail: err.to_string(),
        },
        QuicClientConnectError::Connection(err) => H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::ConnectionFailed,
            detail: err.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderMap;
    use shaman_pairing::PAIRING_PROTOCOL_HEADER;

    #[test]
    fn unanswered_decision_honours_at_most_once_and_repeatable_policies() {
        let delivered = H3Unanswered {
            delivered: true,
            error: H3ClientError::DriverClosed,
        };
        assert_eq!(
            delivered.decision(DeliveryPolicy::for_enrollment(EnrollmentPhase::Commit)),
            DeliveryDecision::OutcomeUncertain
        );
        assert_eq!(
            delivered.decision(DeliveryPolicy::for_enrollment(EnrollmentPhase::Prepare)),
            DeliveryDecision::FallbackAllowed
        );

        let unsent = H3Unanswered {
            delivered: false,
            error: H3ClientError::DriverClosed,
        };
        assert_eq!(
            unsent.decision(DeliveryPolicy::for_enrollment(EnrollmentPhase::Commit)),
            DeliveryDecision::FallbackAllowed
        );
    }

    #[test]
    fn behind_classification_distinguishes_peer_and_server() {
        let proto = PairingProtocol {
            version: 130,
            floor: 120,
        };
        let peer_behind_body = serde_json::to_vec(&SessionError::new(
            SessionErrorCode::PairingPeerBehind,
            "peer behind",
        ))
        .unwrap();
        assert_eq!(
            classify_behind_response(
                StatusCode::CONFLICT,
                &HeaderMap::new(),
                &peer_behind_body,
                proto
            ),
            Some(Behind::Peer)
        );

        let server_behind_body = serde_json::to_vec(&SessionError::new(
            SessionErrorCode::PairingServerBehind,
            "server behind",
        ))
        .unwrap();
        assert_eq!(
            classify_behind_response(
                StatusCode::CONFLICT,
                &HeaderMap::new(),
                &server_behind_body,
                proto
            ),
            Some(Behind::Server)
        );

        let mut old_server_headers = HeaderMap::new();
        old_server_headers.insert(PAIRING_PROTOCOL_HEADER, HeaderValue::from_static("119"));
        assert_eq!(
            classify_behind_response(StatusCode::OK, &old_server_headers, b"{}", proto),
            Some(Behind::Server)
        );
    }
}
