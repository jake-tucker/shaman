//! The pinned-key client a redeeming Server asks a Serving Server through.
//!
//! Over each way it is asked by it keeps one connection — dialled to a
//! direct way, or joined at a Relay way's Relay (ADR-0045) — runs the
//! Pairing's pinned-key TLS over it, and has it carry everything asked by
//! that way together, as HTTP/2 the two Servers agree inside that TLS. A new
//! dial tries the direct ways first and the Relay ways after a short head
//! start.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
};

use anyhow::Result;
use bytes::Bytes;
use futures_util::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
use http::{Request, Uri, header, uri::PathAndQuery};
use http_body_util::Full;
use hyper::{body::Incoming, client::conn::http2};
use hyper_util::{
    client::{
        legacy::connect::{HttpConnector, proxy::Tunnel},
        proxy::matcher::{Intercept, Matcher},
    },
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use rustls::{client::ResolvesClientCert, pki_types::ServerName, sign::SingleCertAndKey};
use shaman_identity::{CanonicalIdentity, DecodeError, Fingerprint, SignContext};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};
use tokio_rustls::TlsConnector;

use super::{
    Behind, BoxError, ByteStream, CONNECTION_WINDOW, EnrollmentRequest, EnrollmentResponse,
    GivenRelays, GivenUpUnlessKept, IdentityMaterial, Keepalive, Liveness, MULTIPLEXED,
    PAIRING_UPDATES_PATH, PairingFailure, PairingHealth, PairingProtocol, Preface, RelayRefusal,
    SERVING_IDENTITY_NAME, STREAM_WINDOW, STREAMS_AT_ONCE, Wanted, WslTransport,
    internal_pairing_failure,
    invite_v2::InviteToken,
    no_longer_wanted,
    pq::{
        AuthenticatedServerConnection, ConnectionAuthError, LeafError, PeerAuthFailure,
        PqPinnedServerVerifier, certified_client_leaf, pq_client_config_with_resolver,
        pq_tls_connect_with_context,
    },
    relay_refusal, small_answer,
};
use crate::{
    BoxAnswerBody, CarrierKind, CustomCarrier, DirectAddressPolicy, DirectDialLimits,
    DirectEndpointKey, DirectHostname, DirectQuicConfig, DiscoveryCandidateKey, HostResolver,
    HostnameKey, MAX_CONCURRENT_DIRECT_ATTEMPTS, PendingLateUpgrade, StagedDialInput,
    StagedDialWinner, StagedDirectWay, StagedWay, canonical_relay, dial_staged_input_with_upgrade,
    direct_resolver::dial_direct_quic_only_with_permits,
    protocol::{SessionError, SessionErrorCode, Way},
};
#[cfg(test)]
use crate::{OsHostResolver, way_to_default_staged_way};

/// The body of every request a redeeming Server asks: each is whole before
/// it is asked, so it can be asked again by another way.
pub type RequestBody = Full<Bytes>;

/// How long a socket a Pairing is carried over — dialled to a direct way, or
/// to the Relay a join is made at — may sit idle before it is probed, and how
/// long between probes, so a Serving Server or a Relay that vanished is found
/// out.
pub const SOCKET_KEEPALIVE: tokio::time::Duration = tokio::time::Duration::from_secs(15);

/// How many unanswered probes find what such a socket reaches gone.
pub const SOCKET_KEEPALIVE_PROBES: u32 = 3;

/// How long what such a socket sends may go unacknowledged before the
/// connection is given up, where the platform can be told.
#[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
pub const SOCKET_USER_TIMEOUT: tokio::time::Duration = tokio::time::Duration::from_secs(30);

/// Which proxy, if any, a Server dials a direct way through, chosen by the
/// way's address as HTTP clients choose one.
#[derive(Clone, Debug)]
pub struct DirectProxies {
    pub rules: Arc<Matcher>,
    /// Whether a loopback address is sent to a proxy as any other is.
    pub loopback: bool,
}

impl DirectProxies {
    /// The proxies the environment names, as HTTP clients read them:
    /// `HTTPS_PROXY`, or else `ALL_PROXY`, with any credentials it carries,
    /// for every address `NO_PROXY` does not exempt. A loopback address is
    /// never sent to one, since a proxy elsewhere could reach only its own.
    pub fn from_environment() -> Self {
        Self {
            // The environment alone: the operating system's own proxy
            // settings, which `from_system` reads wherever another dependency
            // has switched that on, are for reaching a Relay.
            rules: Arc::new(Matcher::from_env()),
            loopback: false,
        }
    }

    /// The proxies `HTTPS_PROXY` set to `https_proxy` and `NO_PROXY` to
    /// `no_proxy` would name, loopback addresses not excepted.
    pub fn given(https_proxy: &str, no_proxy: &str) -> Self {
        Self {
            rules: Arc::new(Matcher::builder().https(https_proxy).no(no_proxy).build()),
            loopback: true,
        }
    }

    /// The proxy a socket to `address` is tunnelled through, where one is.
    pub fn for_address(&self, address: SocketAddr) -> Option<Intercept> {
        if !self.loopback && address.ip().to_canonical().is_loopback() {
            return None;
        }
        self.rules
            .intercept(&format!("https://{address}").parse().ok()?)
    }

    /// The proxy a connection to `host` on `port` would use before resolution,
    /// matching against the canonical ASCII host without any trailing root dot.
    pub fn for_hostname(&self, host: &DirectHostname, port: u16) -> Option<Intercept> {
        self.rules.intercept(
            &format!("https://{}:{port}", host.proxy_match_host())
                .parse()
                .ok()?,
        )
    }

    /// The proxy a socket to `host` resolved to `address` is tunnelled through,
    /// where one is.
    ///
    /// Exempts the connection whenever `NO_PROXY` matches either the hostname
    /// itself or the resolved IP address, and honours `self.loopback` for
    /// resolved loopback addresses.
    pub fn for_hostname_and_address(
        &self,
        host: &DirectHostname,
        address: SocketAddr,
    ) -> Option<Intercept> {
        let host_proxy = self.for_hostname(host, address.port())?;
        let _addr_proxy = self.for_address(address)?;
        Some(host_proxy)
    }
}

/// A held client a Serving Server is asked through.
pub type StrongClient = Arc<PairingHttpClient>;

/// Opens a TCP socket to an eligible direct `address`, tunnelling through
/// `proxy` when one applies. Only plain `http` proxies are tunnelled through;
/// any other proxy scheme fails before anything is dialled without leaking the
/// proxy URL or credentials.
pub(crate) async fn open_direct_socket(
    address: SocketAddr,
    proxy: Option<Intercept>,
    policy: DirectAddressPolicy,
) -> std::io::Result<Box<dyn ByteStream>> {
    let address = policy.normalize_socket_addr(address).map_err(|reason| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("direct address {address} is not eligible: {reason}"),
        )
    })?;
    let target = format!("https://{address}")
        .parse::<Uri>()
        .map_err(std::io::Error::other)?;
    let socket = match proxy {
        Some(proxy) => {
            // TLS to a proxy is never built, so an `https` proxy would
            // be sent its credentials in the clear, and a SOCKS proxy
            // speaks no CONNECT. Neither is dialled, and the refusal
            // names the scheme alone, never the proxy's URL.
            let scheme = proxy.uri().scheme_str().unwrap_or_default();
            if scheme != "http" {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "a direct way is tunnelled through an `http` proxy alone, and \
                         the one named for it is `{scheme}`"
                    ),
                ));
            }
            let mut tunnel = Tunnel::new(proxy.uri().clone(), direct_dialer());
            if let Some(credentials) = proxy.basic_auth() {
                tunnel = tunnel.with_auth(credentials.clone());
            }
            let stream = connected(tunnel, target).await?;
            return Ok(Box::new(stream.into_inner()));
        }
        None => connected(direct_dialer(), target).await?,
    };
    let stream = socket.into_inner();
    if let Ok(peer_addr) = stream.peer_addr() {
        let local_ip = stream.local_addr().ok().map(|a| a.ip());
        Ok(Box::new(crate::ObservedSocketStream::new(
            stream, peer_addr, local_ip,
        )))
    } else {
        Ok(Box::new(stream))
    }
}

/// Opens a direct TCP socket confined strictly to the receiving OS interface
/// `(interface_index, interface_name)` for a matched on-link LAN discovery
/// candidate (ADR-0120, #1174).
///
/// Guarantees:
/// - NEVER tunnels through any HTTP proxy.
/// - Fails closed when `interface_index == 0`, `interface_name` is empty,
///   `address` is ineligible under `policy`, or the platform cannot enforce
///   interface confinement on the socket.
/// - Applies the same `TCP_NODELAY`, `SO_KEEPALIVE`, and Linux
///   `TCP_USER_TIMEOUT` options as [`direct_dialer`].
pub(crate) async fn open_direct_socket_on_interface(
    address: SocketAddr,
    interface_index: u32,
    interface_name: &str,
    policy: DirectAddressPolicy,
) -> std::io::Result<Box<dyn ByteStream>> {
    if interface_index == 0 || interface_name.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "LAN discovery candidate interface confinement is uncertain",
        ));
    }
    let address = policy.normalize_socket_addr(address).map_err(|reason| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("direct address {address} is not eligible: {reason}"),
        )
    })?;
    let socket = match address {
        SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
        SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
    };
    {
        let sock_ref = socket2::SockRef::from(&socket);
        sock_ref.set_tcp_nodelay(true)?;
        let keepalive = socket2::TcpKeepalive::new()
            .with_time(SOCKET_KEEPALIVE)
            .with_interval(SOCKET_KEEPALIVE)
            .with_retries(SOCKET_KEEPALIVE_PROBES);
        sock_ref.set_tcp_keepalive(&keepalive)?;
        #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
        sock_ref.set_tcp_user_timeout(Some(SOCKET_USER_TIMEOUT))?;
        bind_socket_to_interface(
            &sock_ref,
            address.is_ipv4(),
            interface_index,
            interface_name,
        )?;
    }
    let stream = socket.connect(address).await?;
    if let Ok(peer_addr) = stream.peer_addr() {
        let local_ip = stream.local_addr().ok().map(|a| a.ip());
        Ok(Box::new(crate::ObservedSocketStream::new(
            stream, peer_addr, local_ip,
        )))
    } else {
        Ok(Box::new(stream))
    }
}

/// Binds an ephemeral local UDP socket confined strictly to the receiving OS
/// interface `(interface_index, interface_name)` for a matched on-link LAN
/// discovery QUIC candidate (ADR-0120, #1189).
///
/// Fails closed when `interface_index == 0`, `interface_name` is empty, or the
/// platform cannot enforce interface confinement on the UDP socket.
pub fn bind_udp_socket_on_interface(
    is_ipv4: bool,
    interface_index: u32,
    interface_name: &str,
) -> std::io::Result<std::net::UdpSocket> {
    if interface_index == 0 || interface_name.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "LAN discovery candidate interface confinement is uncertain",
        ));
    }
    let domain = if is_ipv4 {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let socket = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    if !is_ipv4 {
        let _ = socket.set_only_v6(true);
    }
    {
        let sock_ref = socket2::SockRef::from(&socket);
        bind_socket_to_interface(&sock_ref, is_ipv4, interface_index, interface_name)?;
    }
    let bind_addr: SocketAddr = if is_ipv4 {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::from(([0u16; 8], 0))
    };
    socket.bind(&bind_addr.into())?;
    socket.set_nonblocking(true)?;
    Ok(std::net::UdpSocket::from(socket))
}

fn bind_socket_to_interface(
    sock_ref: &socket2::SockRef<'_>,
    is_ipv4: bool,
    interface_index: u32,
    interface_name: &str,
) -> std::io::Result<()> {
    let Some(idx) = std::num::NonZeroU32::new(interface_index) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "interface index must be nonzero",
        ));
    };

    #[cfg(any(
        target_os = "ios",
        target_os = "visionos",
        target_os = "macos",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "illumos",
        target_os = "solaris",
    ))]
    {
        let _ = interface_name;
        if is_ipv4 {
            sock_ref.bind_device_by_index_v4(Some(idx))
        } else {
            sock_ref.bind_device_by_index_v6(Some(idx))
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let by_index = if is_ipv4 {
            sock_ref.bind_device_by_index_v4(Some(idx))
        } else {
            sock_ref.bind_device_by_index_v6(Some(idx))
        };
        match by_index {
            Ok(()) => Ok(()),
            Err(err) if err.raw_os_error() == Some(libc::ENOPROTOOPT) => {
                sock_ref.bind_device(Some(interface_name.as_bytes()))
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket as _;
        use windows_sys::Win32::Networking::WinSock::{
            IP_UNICAST_IF, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKET, SOCKET_ERROR,
            setsockopt,
        };
        let _ = interface_name;
        let raw_socket = sock_ref.as_raw_socket() as SOCKET;
        // Per WinSock documentation: IP_UNICAST_IF takes interface index in
        // network byte order, whereas IPV6_UNICAST_IF takes host byte order.
        let (level, optname, value) = if is_ipv4 {
            (IPPROTO_IP, IP_UNICAST_IF, idx.get().to_be())
        } else {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, idx.get())
        };
        // SAFETY: `raw_socket` is a live Winsock handle owned by `sock_ref`,
        // and `value` is a properly aligned 4-byte `u32` option buffer.
        let rc = unsafe {
            setsockopt(
                raw_socket,
                level,
                optname,
                (&raw const value).cast(),
                std::mem::size_of::<u32>() as i32,
            )
        };
        if rc == SOCKET_ERROR {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[cfg(not(any(
        target_os = "ios",
        target_os = "visionos",
        target_os = "macos",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "linux",
        target_os = "android",
        windows,
    )))]
    {
        let _ = (sock_ref, is_ipv4, idx, interface_name);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "interface confinement is unsupported on this platform",
        ))
    }
}

/// Obtains a connection to the Serving Server `way` reaches, as `dialer`
/// dials it: the byte stream the Pairing's pinned-key TLS, and everything
/// asked over it, run over. A direct way is dialled at its address, through
/// a tunnel the proxy named for it opens, where one is. Only a plain `http`
/// proxy is tunnelled through: a way named a proxy of any other kind fails
/// before anything is dialled. A Relay way is joined to the Serving Server
/// at its Relay, while the connection is `wanted`.
pub async fn open_connection(
    way: &Way,
    dialer: &WayDialer,
    wanted: Wanted,
) -> std::io::Result<Box<dyn ByteStream>> {
    match way {
        Way::Direct(address) => {
            let normalized = dialer
                .direct_address_policy
                .normalize_socket_addr(*address)
                .map_err(|reason| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("direct address {address} is not eligible: {reason}"),
                    )
                })?;
            open_direct_socket(
                normalized,
                dialer.proxies.for_address(normalized),
                dialer.direct_address_policy,
            )
            .await
        }
        Way::Hostname { .. } => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "hostname direct ways are dialled through the staged direct resolver",
        )),
        Way::Wsl { port } => {
            if !dialer.wsl.can_dial() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "WSL ways cannot be dialled on this machine",
                ));
            }
            dialer
                .wsl
                .dial(dialer.wsl.current_vm_id(), *port, wanted)
                .await
        }
        Way::Relay(relay) => match dialer.relays.get() {
            Some(relays) => relays.join(relay.clone(), dialer.server, wanted).await,
            None => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "this server reaches no relay",
            )),
        },
        Way::Unknown => Err(std::io::Error::other(
            "a way of a kind this build does not know cannot be dialled",
        )),
    }
}

/// What `connector` connects to `target`, once it is ready to.
pub async fn connected<C>(mut connector: C, target: Uri) -> std::io::Result<C::Response>
where
    C: tower_service::Service<Uri>,
    C::Error: Into<BoxError>,
{
    std::future::poll_fn(|context| connector.poll_ready(context))
        .await
        .map_err(std::io::Error::other)?;
    connector.call(target).await.map_err(std::io::Error::other)
}

/// What dials a direct way's socket, or the socket to the proxy tunnelling
/// to it: an HTTP client's dialer, which sets the socket up alike on every
/// platform — sending without delay, probed while idle, and given up on where
/// what it sends goes unacknowledged.
pub fn direct_dialer() -> HttpConnector {
    let mut dialer = HttpConnector::new();
    dialer.enforce_http(false);
    dialer.set_nodelay(true);
    dialer.set_keepalive(Some(SOCKET_KEEPALIVE));
    dialer.set_keepalive_interval(Some(SOCKET_KEEPALIVE));
    dialer.set_keepalive_retries(Some(SOCKET_KEEPALIVE_PROBES));
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    dialer.set_tcp_user_timeout(Some(SOCKET_USER_TIMEOUT));
    dialer
}

/// Whether a request may safely be sent again over another carrier if a
/// delivery attempt fails without a complete answer.
///
/// Carrier-agnostic so HTTP/2 (direct, Relay byte join, WSL) and future HTTP/3
/// carriers share one delivery rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryPolicy {
    /// Repeating the request changes nothing (e.g. enrolment `Prepare`,
    /// `/health`, idempotent reads).
    Repeatable,
    /// The request has a non-idempotent side effect (e.g. enrolment `Commit`
    /// spending an invite token atomically, or non-idempotent mutations):
    /// fallback to another carrier is allowed only when the request provably
    /// did not reach the wire.
    AtMostOnce,
}

/// Carrier-agnostic fallback decision after a delivery attempt on one proven
/// carrier ends without a complete answer, shared by enrolment (`Prepare` /
/// `Commit`) and ordinary carried requests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryDecision {
    /// The request provably did not reach the wire (or is repeatable), so
    /// another way or carrier may be tried.
    FallbackAllowed,
    /// The request may have reached the server and must not be retried on any
    /// way or carrier; report an explicit uncertain outcome instead.
    OutcomeUncertain,
}

impl DeliveryPolicy {
    /// The delivery policy for one enrolment phase: `Prepare` spends nothing
    /// and may safely fall back across ways, whereas `Commit` spends the
    /// invite atomically and is strictly at-most-once.
    pub const fn for_enrollment(phase: crate::EnrollmentPhase) -> Self {
        match phase {
            crate::EnrollmentPhase::Prepare => Self::Repeatable,
            crate::EnrollmentPhase::Commit => Self::AtMostOnce,
        }
    }

    /// Decides whether fallback to another carrier is allowed after a delivery
    /// attempt failed without receiving response headers.
    ///
    /// Pass `may_have_reached_wire = false` only when the carrier proves that
    /// no bytes of this request reached the wire.
    pub const fn on_unanswered(self, may_have_reached_wire: bool) -> DeliveryDecision {
        match (self, may_have_reached_wire) {
            (Self::AtMostOnce, true) => DeliveryDecision::OutcomeUncertain,
            (Self::Repeatable, _) | (Self::AtMostOnce, false) => DeliveryDecision::FallbackAllowed,
        }
    }

    /// Decides whether fallback to another carrier is allowed after response
    /// headers arrived (proving the request reached the server) when the
    /// response body was lost or unreadable.
    pub const fn on_lost_response(self) -> DeliveryDecision {
        match self {
            Self::AtMostOnce => DeliveryDecision::OutcomeUncertain,
            Self::Repeatable => DeliveryDecision::FallbackAllowed,
        }
    }
}

/// The explicit uncertain failure returned when an enrolment `Commit` may have
/// reached the serving server and its reply was lost.
pub fn enrollment_outcome_unknown() -> PairingFailure {
    PairingFailure::new(
        SessionErrorCode::PairingOutcomeUnknown,
        "Pairing confirmation may have reached the server, and its answer was lost. Create a new \
         invite to try again.",
    )
}

/// Asks the Serving Server whose full 32-byte identity pin is `server_pin` for
/// `enrollment` by `ways`, carrying `enrollment_token` exclusively in the
/// freshly authenticated client RFC 9925 unsigned leaf CommonName (never in the
/// HTTP body). Returns the enrollment response together with the verified
/// serving [`CanonicalIdentity`] learned from successful authentication.
///
/// Connecting is separated from delivering: ways may race to establish a fresh
/// proven connection, but only the winning connection delivers the request.
/// For [`crate::EnrollmentPhase::Commit`], fallback to another way is allowed
/// only when delivery provably did not reach the wire; any lost reply after
/// possible delivery returns [`SessionErrorCode::PairingOutcomeUnknown`] with
/// no retry.
#[cfg(test)]
pub async fn dial_enrollment(
    ways: &[Way],
    server_pin: Fingerprint,
    enrollment_token: &InviteToken,
    identity: &IdentityMaterial,
    dialer: WayDialer,
    protocol: crate::PairingProtocol,
    enrollment: &EnrollmentRequest,
) -> std::result::Result<(EnrollmentResponse, CanonicalIdentity), PairingFailure> {
    let staged_ways: Vec<StagedWay> = ways.iter().filter_map(way_to_default_staged_way).collect();
    dial_enrollment_staged(
        &staged_ways,
        server_pin,
        enrollment_token,
        identity,
        dialer,
        Arc::new(OsHostResolver::default()),
        DirectDialLimits::default(),
        protocol,
        enrollment,
    )
    .await
}

/// Like [`dial_enrollment`], dialling structured v2 [`StagedWay`] entries
/// (direct IPs, hostnames resolved per dial via `resolver`, WSL, and Relays)
/// using the shared direct-dial scheduler with `allow_unchosen_relays` enabled
/// so unchosen Invite Relays still report actionable `RelayLoginNeeded`
/// refusals.
#[allow(clippy::too_many_arguments)]
pub async fn dial_enrollment_staged(
    ways: &[StagedWay],
    server_pin: Fingerprint,
    enrollment_token: &InviteToken,
    identity: &IdentityMaterial,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    protocol: crate::PairingProtocol,
    enrollment: &EnrollmentRequest,
) -> std::result::Result<(EnrollmentResponse, CanonicalIdentity), PairingFailure> {
    let client = Arc::new(
        paired_http_client(server_pin, identity, Some(enrollment_token), dialer)
            .map_err(internal_pairing_failure)?,
    );
    let mut input = StagedDialInput::from_staged_ways_and_lan(ways, Vec::new());
    input.allow_unchosen_relays = true;
    let policy = DeliveryPolicy::for_enrollment(enrollment.phase);
    let enrollment = serde_json::to_vec(enrollment).expect("an enrollment request always encodes");
    let asking = || {
        let mut request = Request::post("/v1/pairing/enroll")
            .header(header::CONTENT_TYPE, "application/json")
            .body(RequestBody::from(enrollment.clone()))
            .expect("an enrollment request is well formed");
        request.headers_mut().extend(protocol.stated());
        request
    };
    let mut enrollment_limits = limits;
    // Enrolment Prepare and Commit NEVER perform a background late upgrade and
    // NEVER duplicate Commit (Spec #1168, ADR-0121).
    enrollment_limits.allow_late_upgrade = false;
    let enrolled = first_answer_staged_with_policy(
        &client,
        &input,
        &resolver,
        enrollment_limits,
        policy,
        None,
        asking,
        |answer| async move {
            match answer {
                Ok(response) if response.status().is_success() => {
                    match small_answer(response).await {
                        Some(enrolled) => WayAttempt::Answered(enrolled),
                        None => match policy.on_lost_response() {
                            DeliveryDecision::OutcomeUncertain => {
                                WayAttempt::Rejected(enrollment_outcome_unknown())
                            }
                            DeliveryDecision::FallbackAllowed => {
                                WayAttempt::Rejected(PairingFailure::new(
                                    SessionErrorCode::PairingConnectionFailed,
                                    "Serving server returned an invalid enrollment response",
                                ))
                            }
                        },
                    }
                }
                Ok(response) => {
                    WayAttempt::Rejected(decode_enrollment_response(response, policy).await)
                }
                // `first_answer_staged_with_policy` already intercepts
                // `OutcomeUncertain` before invoking the judge, so any `Err`
                // reaching here is safe to fall back from (repeatable Prepare,
                // or provably unsent Commit).
                Err(_) => WayAttempt::TryNext,
            }
        },
    )
    .await;
    match enrolled {
        Ok(answered) => Ok((answered.value, answered.server.identity().clone())),
        Err(NoAnswer::Refused(failure)) => Err(failure),
        Err(NoAnswer::Revoked { .. }) => Err(PairingFailure::new(
            SessionErrorCode::PairingAuthenticationFailed,
            "Remote refused this Server's key",
        )),
        Err(NoAnswer::Incompatible { behind, .. }) => Err(behind.refusal()),
        Err(NoAnswer::Uncertain) => Err(enrollment_outcome_unknown()),
        Err(NoAnswer::Unreached(failures)) => match failures.primary() {
            PrimaryUnreached::RelayRefused(refusal) => Err(PairingFailure::refused(refusal)),
            PrimaryUnreached::UnsupportedStrategy => Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Update Shaman on this machine to recognise this identity.",
            )),
            PrimaryUnreached::WrongPin => Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "offered address presented a key other than the Invite's pinned key",
            )),
            PrimaryUnreached::FailedProof => Err(PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "offered address failed identity verification",
            )),
            PrimaryUnreached::ConnectionFailed => Err(PairingFailure::new(
                SessionErrorCode::PairingConnectionFailed,
                "could not reach an offered address with the Invite's pinned key",
            )),
        },
    }
}

/// Coalesced state for bounded suspended-listener LAN recovery probes.
///
/// While one probe pass is running (`in_flight == true`), a fresh LAN match
/// arriving mid-probe sets `pending_followup = true` and returns immediately.
/// If the active pass finishes without proving a connection, the probe runs
/// ONE bounded follow-up pass with the latest fresh LAN candidates so
/// separately-delivered IPv4/IPv6 or multi-interface announcements are never
/// lost.
#[derive(Default)]
pub struct SuspendedLanProbeState {
    pub in_flight: bool,
    pub pending_followup: bool,
}

/// Single-authority slot for the active `GET /v1/pairing/updates` feed task on
/// one [`PairingHttpClient`]. Dropping `cancel` and aborting `task` fences and
/// stops an old pairing feed locally without waiting on a vanished producer.
/// Every claim and every fence increments `generation` under this mutex so an
/// older task exiting concurrently can never clobber `following`, re-loop, or
/// start a stale update stream.
#[derive(Default)]
pub struct PairingFeedSlot {
    pub generation: u64,
    pub cancel: Option<watch::Sender<()>>,
    pub task: Option<tokio::task::AbortHandle>,
}

/// Outcome of verifying compatible authenticated `GET /health` on one exact
/// connection after fresh pinned PQ mTLS 1.3 proof and HTTP/2 startup.
#[derive(Debug)]
pub enum ConnectionHealthResult {
    /// The exact connection answered 200 OK with compatible headers and
    /// [`PairingHealth`] (accepting paused peers with an empty grant).
    Compatible(Box<PairingHealth>),
    /// The pinned server answered 401 Unauthorized on this exact connection.
    Revoked,
    /// The pinned server answered incompatibly (409 `Behind` or incompatible
    /// stated/body protocol version).
    Incompatible(Behind),
    /// The health check timed out, lost the transport, returned an unexpected
    /// status, or carried an unreadable payload.
    Failed,
}

/// Proves compatible authenticated `GET /health` on the exact connection
/// `carrier` within `deadline`, accepting paused peers (200 OK with empty
/// grant) and rejecting incompatible protocol versions, 401 revocations, and
/// unreadable/failing responses.
pub async fn verify_connection_health(
    carrier: &Carrier,
    protocol: PairingProtocol,
    deadline: tokio::time::Duration,
) -> ConnectionHealthResult {
    let mut request = Request::get("/health")
        .body(RequestBody::default())
        .expect("a health check is well formed");
    request.headers_mut().extend(protocol.stated());
    let check = async {
        let Ok(response) = carrier.clone().send(request).await else {
            return ConnectionHealthResult::Failed;
        };
        let status = response.status();
        if status == http::StatusCode::UNAUTHORIZED {
            return ConnectionHealthResult::Revoked;
        }
        if status == http::StatusCode::CONFLICT {
            let behind = small_answer::<SessionError>(response)
                .await
                .and_then(|err| match err.code {
                    SessionErrorCode::PairingPeerBehind => Some(Behind::Peer),
                    SessionErrorCode::PairingServerBehind => Some(Behind::Server),
                    _ => None,
                });
            return behind.map_or(
                ConnectionHealthResult::Failed,
                ConnectionHealthResult::Incompatible,
            );
        }
        if !status.is_success() {
            return ConnectionHealthResult::Failed;
        }
        if !protocol.speaks_with_stated(response.headers()) {
            return ConnectionHealthResult::Incompatible(Behind::Server);
        }
        let Some(health) = small_answer::<PairingHealth>(response).await else {
            return ConnectionHealthResult::Failed;
        };
        if !protocol.speaks_with(health.protocol_version) {
            return ConnectionHealthResult::Incompatible(Behind::Server);
        }
        ConnectionHealthResult::Compatible(Box::new(health))
    };
    tokio::time::timeout(deadline, check)
        .await
        .unwrap_or(ConnectionHealthResult::Failed)
}

/// Verifies `GET /health` on `winner` when `verify_health` is `Some`, attaching
/// the verified health snapshot on success and returning `false` on rejection,
/// failure, or exhausted budget.
async fn verify_staged_winner_health(
    winner: &mut StagedDialWinner,
    verify_health: Option<PairingProtocol>,
    budget: std::time::Duration,
) -> bool {
    let Some(protocol) = verify_health else {
        return true;
    };
    if budget.is_zero() {
        return false;
    }
    match verify_connection_health(&winner.carrier, protocol, budget).await {
        ConnectionHealthResult::Compatible(health) => {
            winner.carrier.verified_health = Some(Arc::new(*health));
            true
        }
        ConnectionHealthResult::Revoked
        | ConnectionHealthResult::Incompatible(_)
        | ConnectionHealthResult::Failed => false,
    }
}

/// Returns `true` if `input` contains at least one permitted candidate way.
pub(crate) fn has_any_staged_way(input: &StagedDialInput) -> bool {
    !input.wsl_ports.is_empty()
        || !input.recent_direct.is_empty()
        || !input.lan_candidates.is_empty()
        || !input.unproven_direct.is_empty()
        || !input.relays.is_empty()
}

/// Returns `true` if `input` contains at least one direct/LAN candidate that
/// advertises a UDP port for direct QUIC/HTTP/3.
pub(crate) fn has_any_quic_staged_way(input: &StagedDialInput) -> bool {
    input
        .recent_direct
        .iter()
        .any(crate::direct_resolver::direct_way_has_udp)
        || input
            .unproven_direct
            .iter()
            .any(crate::direct_resolver::direct_way_has_udp)
        || input
            .lan_candidates
            .iter()
            .any(|candidate| candidate.ports.udp.is_some())
}

/// Excludes `winner` from `input` after an attempt-local failure (such as a
/// failing `GET /health` on that one candidate) so subsequent dial rounds try
/// only remaining permitted ways. Returns `true` if any candidate remains.
pub(crate) fn exclude_staged_winner(
    input: &mut StagedDialInput,
    winner: &StagedDialWinner,
) -> bool {
    if let Some(lan_key) = winner.lan_candidate {
        input.lan_candidates.retain(|c| c.key() != lan_key);
    } else {
        match &winner.way {
            StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                let target = ip.tcp_socket_addr();
                input.recent_direct.retain(|w| {
                    !matches!(w, StagedDirectWay::Ip(other) if other.tcp_socket_addr() == target)
                });
                input.unproven_direct.retain(|w| {
                    !matches!(w, StagedDirectWay::Ip(other) if other.tcp_socket_addr() == target)
                });
            }
            StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
                let key = host.key();
                input.recent_direct.retain(
                    |w| !matches!(w, StagedDirectWay::Hostname(other) if other.key() == key),
                );
                input.unproven_direct.retain(
                    |w| !matches!(w, StagedDirectWay::Hostname(other) if other.key() == key),
                );
            }
            StagedWay::Wsl { port } => {
                input.wsl_ports.retain(|p| p != port);
            }
            StagedWay::Relay(relay) => {
                input.relays.retain(|r| r != relay);
            }
        }
    }
    has_any_staged_way(input)
}

/// Dials permitted candidates in `remaining` and, when `verify_health` is
/// `Some`, requires a compatible authenticated `GET /health` on that exact
/// winning connection.
///
/// - `Compatible`: attaches `verified_health` and returns the proven winner.
/// - `Revoked` / `Incompatible`: fails immediately with `health_rejection`
///   (authoritative pinned-server refusal).
/// - `Failed`: releases ONLY that failing connection, excludes that candidate,
///   and continues trying remaining permitted ways (other direct addresses,
///   hostnames, WSL, or healthy Relays) within the total dial budget.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_and_verify_staged(
    remaining: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
    permits: Option<Arc<tokio::sync::Semaphore>>,
    verify_health: Option<PairingProtocol>,
    observations: &AtomicU64,
) -> StagedDialOutcome {
    let mut no_upgrade = limits;
    no_upgrade.allow_late_upgrade = false;
    let (outcome, _pending) = dial_and_verify_staged_with_upgrade(
        remaining,
        tls,
        dialer,
        resolver,
        no_upgrade,
        wanted,
        permits,
        verify_health,
        observations,
    )
    .await;
    outcome
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_and_verify_staged_with_upgrade(
    mut remaining: StagedDialInput,
    tls: PinnedTls,
    dialer: WayDialer,
    resolver: Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    wanted: Wanted,
    permits: Option<Arc<tokio::sync::Semaphore>>,
    verify_health: Option<PairingProtocol>,
    observations: &AtomicU64,
) -> (StagedDialOutcome, Option<PendingLateUpgrade>) {
    let total_deadline = tokio::time::Instant::now() + dialer.handshake_timeout;
    let mut accumulated_failures = AttemptFailures::default();

    while has_any_staged_way(&remaining) {
        let now = tokio::time::Instant::now();
        if now >= total_deadline {
            break;
        }
        let round_budget = total_deadline.saturating_duration_since(now);
        let dialed = tokio::time::timeout(
            round_budget,
            dial_staged_input_with_upgrade(
                remaining.clone(),
                tls.clone(),
                dialer.clone(),
                Arc::clone(&resolver),
                limits,
                wanted.clone(),
                permits.clone(),
            ),
        )
        .await;
        let result = match dialed {
            Ok(Ok(result)) => result,
            Ok(Err(failed)) => {
                accumulated_failures.merge(&failed.failures);
                break;
            }
            Err(_) => break,
        };
        let mut winner = result.winner;
        let failed_udp_keys = result.failed_udp_keys_for_winner;
        let late_upgrade = result.late_upgrade;
        let Some(protocol) = verify_health else {
            let udp_fallback = !failed_udp_keys.is_empty();
            let mut udp_suppressed = false;
            for key in failed_udp_keys {
                if dialer
                    .direct_quic
                    .suppression
                    .record_udp_reachability_failure_with_working_tcp(key)
                {
                    udp_suppressed = true;
                }
            }
            return (
                StagedDialOutcome {
                    winner: Some(winner),
                    health_rejection: None,
                    failures: accumulated_failures,
                    udp_fallback,
                    udp_suppressed,
                },
                late_upgrade,
            );
        };
        let health_budget = total_deadline.saturating_duration_since(tokio::time::Instant::now());
        if health_budget.is_zero() {
            winner.carrier.give_up();
            drop(late_upgrade);
            break;
        }
        match verify_connection_health(&winner.carrier, protocol, health_budget).await {
            ConnectionHealthResult::Compatible(health) => {
                // Only record confirmed UDP reachability failures once TCP
                // actually passed authenticated `/health`.
                let udp_fallback = !failed_udp_keys.is_empty();
                let mut udp_suppressed = false;
                for key in failed_udp_keys {
                    if dialer
                        .direct_quic
                        .suppression
                        .record_udp_reachability_failure_with_working_tcp(key)
                    {
                        udp_suppressed = true;
                    }
                }
                winner.carrier.verified_health = Some(Arc::new(*health));
                return (
                    StagedDialOutcome {
                        winner: Some(winner),
                        health_rejection: None,
                        failures: accumulated_failures,
                        udp_fallback,
                        udp_suppressed,
                    },
                    late_upgrade,
                );
            }
            ConnectionHealthResult::Revoked => {
                let (way, _) = staged_winner_identity(&winner);
                let server = winner.carrier.server.clone();
                let observation = next_observation(observations);
                winner.carrier.give_up();
                drop(late_upgrade);
                return (
                    StagedDialOutcome {
                        winner: None,
                        health_rejection: Some(CarrierHealthRejection::Revoked {
                            way,
                            server,
                            observation,
                        }),
                        failures: accumulated_failures,
                        udp_fallback: false,
                        udp_suppressed: false,
                    },
                    None,
                );
            }
            ConnectionHealthResult::Incompatible(behind) => {
                let (way, _) = staged_winner_identity(&winner);
                let observation = next_observation(observations);
                winner.carrier.give_up();
                drop(late_upgrade);
                return (
                    StagedDialOutcome {
                        winner: None,
                        health_rejection: Some(CarrierHealthRejection::Incompatible {
                            way,
                            behind,
                            observation,
                        }),
                        failures: accumulated_failures,
                        udp_fallback: false,
                        udp_suppressed: false,
                    },
                    None,
                );
            }
            ConnectionHealthResult::Failed => {
                winner.carrier.give_up();
                drop(late_upgrade);
                if !exclude_staged_winner(&mut remaining, &winner) {
                    break;
                }
            }
        }
    }

    (
        StagedDialOutcome {
            winner: None,
            health_rejection: None,
            failures: accumulated_failures,
            udp_fallback: false,
            udp_suppressed: false,
        },
        None,
    )
}

/// Callback invoked when [`PairingHttpClient`] observes a significant
/// transport transition so owning [`super::Redeemer`] instances record
/// redacted connectivity history (ADR-0124, #1190, #1252, #1281).
pub type ConnectivityObserver =
    Arc<dyn Fn(shaman_protocol::ConnectivityHistoryEvent) + Send + Sync>;

/// The pinned-key client a Serving Server is asked through. Over each way it
/// is asked by, it keeps one connection — dialled to a direct way, or joined
/// at a Relay way's Relay — runs the pinned-key PQ mTLS 1.3 over it, and has
/// it carry everything asked by that way together, as HTTP/2. Which way carries
/// each request is chosen as [`PairingHttpClient::carrier`] says.
pub struct PairingHttpClient {
    /// The pinned-key PQ mTLS 1.3 factory building a fresh connector and
    /// attempt-scoped verifier for each connection attempt.
    pub tls: PinnedTls,
    pub dialer: WayDialer,
    /// When `Some`, every fresh ordinary connection MUST pass compatible
    /// authenticated `GET /health` on that exact connection before carrying
    /// ordinary traffic (always `None` for enrolment).
    pub health_protocol: Option<PairingProtocol>,
    /// The connection each way asked by so far is asked over.
    pub over_ways: StdMutex<HashMap<Way, Arc<SharedConnection>>>,
    /// Ephemeral standing direct HTTP/2 connection established via hostname
    /// resolution (never persisted to `remotes.json`), cleared when direct ways
    /// are suspended (`Closed`) or the hostname is withdrawn.
    pub standing_direct_hostname: Arc<StdMutex<Option<(HostnameKey, SocketAddr, Carrier)>>>,
    /// Ephemeral standing direct HTTP/2 connection established via a fresh
    /// interface-confined LAN discovery match (never persisted to
    /// `remotes.json`), cleared on wake, network/interface/policy change,
    /// listener closure, or membership change.
    pub standing_direct_lan: Arc<StdMutex<Option<(DiscoveryCandidateKey, Carrier)>>>,
    /// Coalesced in-flight guard and single follow-up latch for bounded LAN
    /// recovery probes while a Remote's listener is suspended (`Closed`).
    pub suspended_lan_probe: Arc<StdMutex<SuspendedLanProbeState>>,
    /// Single per-remote direct-attempt concurrency budget shared across
    /// active-relay upgrades and suspended-listener LAN probes (default 4).
    pub direct_attempt_permits: StdMutex<(usize, Arc<tokio::sync::Semaphore>)>,
    /// In-flight way-race dials coalesced across concurrent callers sharing the
    /// same ways snapshot for this remote, preserving the direct/WSL head start
    /// racing relay ways without aborting concurrent single-way probes.
    pub in_flight_dial: Arc<StdMutex<Vec<InFlightRemoteDial>>>,
    /// In-flight staged direct/LAN/WSL/Relay dials coalesced across concurrent
    /// callers sharing the same candidate set for this remote.
    pub in_flight_staged_dial: Arc<StdMutex<Vec<InFlightStagedDial>>>,
    /// Monotonic identifier for remote-wide coalesced dials.
    pub remote_dials_started: AtomicU64,
    /// How many concurrent callers coalesced onto an in-flight remote dial.
    pub remote_dials_coalesced: AtomicU64,
    /// Lets go, as the client goes, of every connection still being made for
    /// it, so none is made, and no join asked at a Relay, once nothing is
    /// asked of the Serving Server. What makes a connection listens for it
    /// without holding the client.
    pub interest: watch::Sender<()>,
    /// How the direct ways are being tried again in the background.
    pub direct_retry: Arc<StdMutex<DirectRetry>>,
    /// Exponentially backed-off background direct QUIC upgrade state while a
    /// standing direct TCP connection carries work.
    pub(crate) direct_quic_upgrade: Arc<StdMutex<DirectQuicUpgrade>>,
    /// Tracks whether the latest `PacketDemand` / window demand permits
    /// speculative upgrades (defaults to `true` for direct `PairingHttpClient`
    /// callers that never receive demand updates, and drops to `false` when the
    /// last window leaves or is backgrounded).
    pub(crate) demand_allows_upgrades: Arc<AtomicBool>,
    /// Wake active readers after a carrier is visible, even if its path
    /// and health were already reported before installation.
    pub(crate) carrier_installed: watch::Sender<()>,
    pub(crate) relay_upgrade: StdMutex<Option<RelayUpgrade>>,
    /// Coalesced bounded active direct retry triggered by changed
    /// `PairingUpdate` offers during active Relay use (Spec #1168, #507).
    pub changed_offer_retry: Arc<StdMutex<ChangedOfferRetry>>,
    /// Coordinates the single bounded late direct QUIC upgrade permitted after
    /// TCP answers first (Spec #1168, ADR-0121, #1189).
    pub(crate) late_upgrade: Arc<LateUpgradeSlot>,
    /// How many bounded active direct retry loops were started on changed offers.
    pub direct_retries_started: AtomicU64,
    /// How many rapid changed-offer retry requests coalesced into an in-flight retry.
    pub direct_retries_coalesced: AtomicU64,
    /// Whether what the Serving Server tells of the Relays it Serves through,
    /// and of what this Server may do there, is followed through this client:
    /// watched by what waits to be told, which hears nothing once it is not.
    pub following: watch::Sender<Following>,
    /// Single-authority handle for the active `GET /v1/pairing/updates` feed
    /// task on this client, fenced and aborted locally before resubscription
    /// on ordinary connection replacement.
    pub pairing_feed: StdMutex<PairingFeedSlot>,
    /// How many times the Serving Server has answered, as one paired with
    /// this Server does, what was asked through this client: so following
    /// what it tells, once that ends, can say whether it has answered since.
    pub answers: AtomicU64,
    /// Monotonic observation sequence shared with the owning [`super::Redeemer`]
    /// so every request sent over this client carries an ordering stamp that
    /// fences obsolete responses.
    pub observations: Arc<AtomicU64>,
    /// Which of the Pairings made since this Server started the client was
    /// made for, as [`super::StoredRemote`]'s generation says.
    pub generation: u64,
    /// Shared Low Data Mode policy flag (ADR-0123): suppresses speculative
    /// upgrades and standby while allowing necessary recovery.
    pub low_data_mode: Arc<AtomicBool>,
    /// Shared background pause gate (ADR-0123): suppresses speculative
    /// background upgrades and pauses HTTP/2 keepalives while allowing primary
    /// connections to survive.
    pub backgrounded: Arc<crate::KeepalivePause>,
    /// The path kind of the carrier most recently selected to carry active
    /// requests/streams on this client, used to distinguish the actual
    /// selected-work path from idle or draining overlapping connections.
    pub active_work_path: StdMutex<Option<shaman_protocol::ServingPathKind>>,
    /// Optional observer notified on real transport transitions (connect,
    /// fallback, UDP suppression, late upgrade, disconnect) for bounded
    /// redacted connectivity history (ADR-0124, #1190).
    pub connectivity_observer: Option<ConnectivityObserver>,
    /// Process-local weak registry of all established carriers for this client
    /// (standing and draining alike), pruned on actual closure. Never owns or
    /// prolongs any transport carrier or standby lease (`#1278`).
    pub tracked_connections: StdMutex<Vec<Weak<CarrierObservation>>>,
    /// Optional lightweight notifier invoked when a connection establishes,
    /// drains, binds/unbinds a subscription, or closes.
    pub connection_change_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Result of validating a Remote's currently standing connections with
/// authenticated `GET /health` (ADR-0123, Spec #1168 Phase 2).
pub enum SurvivorValidation {
    /// At least one surviving connection passed compatible authenticated
    /// `GET /health` within the deadline.
    Survived {
        checked: crate::ConnectionsChecked,
        health: Option<Box<PairingHealth>>,
    },
    /// A pinned server answered `401 Unauthorized` on a surviving connection.
    Revoked {
        way: Way,
        server: AuthenticatedServerConnection,
    },
    /// A pinned server answered with an incompatible protocol version.
    Incompatible { way: Way, behind: Behind },
    /// No standing connection answered healthy within the deadline (every
    /// checked connection failed, timed out, or was absent).
    Failed { checked: crate::ConnectionsChecked },
}

/// Outcome of one coalesced remote-wide way-race dial.
#[derive(Clone, Default)]
pub struct RemoteDialOutcome {
    pub winner: Option<(Way, Carrier)>,
    pub failed: Vec<Way>,
    pub failures: AttemptFailures,
}

/// Outcome when fresh-connection compatible authenticated `GET /health`
/// verification rejects an endpoint definitively on that exact connection.
#[derive(Clone, Debug)]
pub enum CarrierHealthRejection {
    /// The pinned server returned authenticated 401 Unauthorized on `/health`.
    Revoked {
        way: Way,
        server: AuthenticatedServerConnection,
        observation: u64,
    },
    /// The pinned server answered `/health` incompatibly (`Behind::Peer` or
    /// `Behind::Server`).
    Incompatible {
        way: Way,
        behind: Behind,
        observation: u64,
    },
}

/// Key identifying a coalesced staged remote dial across concurrent callers.
#[derive(Clone, Eq, PartialEq)]
pub struct StagedDialKey {
    pub wsl_ports: Vec<u32>,
    pub recent_direct: Vec<StagedDirectWay>,
    pub lan_keys: Vec<DiscoveryCandidateKey>,
    pub unproven_direct: Vec<StagedDirectWay>,
    pub relays: Vec<String>,
    pub allow_unchosen_relays: bool,
    pub verify_health: Option<PairingProtocol>,
}

impl StagedDialKey {
    pub fn from_input(input: &StagedDialInput, verify_health: Option<PairingProtocol>) -> Self {
        Self {
            wsl_ports: input.wsl_ports.clone(),
            recent_direct: input.recent_direct.clone(),
            lan_keys: input.lan_candidates.iter().map(|c| c.key()).collect(),
            unproven_direct: input.unproven_direct.clone(),
            relays: input.relays.clone(),
            allow_unchosen_relays: input.allow_unchosen_relays,
            verify_health,
        }
    }
}

/// Outcome of one coalesced staged remote dial.
#[derive(Clone, Default)]
pub struct StagedDialOutcome {
    pub winner: Option<StagedDialWinner>,
    pub health_rejection: Option<CarrierHealthRejection>,
    pub failures: AttemptFailures,
    pub udp_fallback: bool,
    pub udp_suppressed: bool,
}

/// A staged remote dial shared across concurrent callers asking for the same
/// remote.
pub struct InFlightStagedDial {
    pub id: u64,
    pub key: StagedDialKey,
    pub outcome: Shared<BoxFuture<'static, StagedDialOutcome>>,
    pub waiting: Weak<watch::Sender<()>>,
    pub abort: tokio::task::AbortHandle,
}

struct WaitingOnStagedDial {
    in_flight: Arc<StdMutex<Vec<InFlightStagedDial>>>,
    id: u64,
    waiting: Option<Arc<watch::Sender<()>>>,
}

impl Drop for WaitingOnStagedDial {
    fn drop(&mut self) {
        drop(self.waiting.take());
        let mut current = self
            .in_flight
            .lock()
            .expect("in-flight staged dial lock is not poisoned");
        if let Some(pos) = current
            .iter()
            .position(|flight| flight.id == self.id && flight.waiting.strong_count() == 0)
        {
            let flight = current.remove(pos);
            flight.abort.abort();
        }
    }
}

/// A remote-wide way-race dial shared across concurrent callers asking for the
/// same remote.
pub struct InFlightRemoteDial {
    pub id: u64,
    pub ways: Vec<Way>,
    pub outcome: Shared<BoxFuture<'static, RemoteDialOutcome>>,
    pub waiting: Weak<watch::Sender<()>>,
    pub abort: tokio::task::AbortHandle,
}

struct WaitingOnRemoteDial {
    in_flight: Arc<StdMutex<Vec<InFlightRemoteDial>>>,
    id: u64,
    waiting: Option<Arc<watch::Sender<()>>>,
}

impl Drop for WaitingOnRemoteDial {
    fn drop(&mut self) {
        drop(self.waiting.take());
        let mut current = self
            .in_flight
            .lock()
            .expect("in-flight remote dial lock is not poisoned");
        if let Some(pos) = current
            .iter()
            .position(|flight| flight.id == self.id && flight.waiting.strong_count() == 0)
        {
            let flight = current.remove(pos);
            flight.abort.abort();
        }
    }
}

/// Whether what a Serving Server tells its Peer is followed through a client.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Following {
    /// Not just now: it is once the Serving Server next answers.
    Unfollowed,
    Followed,
    /// The Serving Server would not tell, or told what none does: it is not
    /// asked again through this client.
    Refused,
}

/// Allocates the next monotonic observation sequence number from `counter`.
pub fn next_observation(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, Ordering::AcqRel) + 1
}

/// One packet retry per HTTP/2 connection and network. The stream permits
/// identify the exact byte connection without keeping it alive.
pub(crate) struct RelayUpgrade {
    fallback: Weak<tokio::sync::Semaphore>,
    network: u64,
    cancel: watch::Sender<()>,
}

impl PairingHttpClient {
    /// Notes which carrier kind is actively carrying selected work for this
    /// remote so [`Self::active_connections`] marks the true active path rather
    /// than guessing by static priority order when multiple paths overlap.
    pub fn note_active_work_carrier(&self, kind: CarrierKind) {
        *self
            .active_work_path
            .lock()
            .expect("active_work_path lock is not poisoned") = Some(kind.to_serving_path_kind());
    }

    fn record_event(&self, event: shaman_protocol::ConnectivityHistoryEvent) {
        if let Some(observer) = &self.connectivity_observer {
            observer(event);
        }
    }

    fn notify_connection_change(&self) {
        if let Some(notifier) = &self.connection_change_notifier {
            notifier();
        }
    }

    /// Registers `carrier`'s observation record in this client's passive weak
    /// registry so its lifecycle (establishment, path attribution, work
    /// bindings, draining, and actual closure) is visible without ever keeping
    /// the underlying transport alive (`#1278`, `#1281`).
    pub fn track_carrier(&self, carrier: &Carrier) {
        if let Some(notifier) = &self.connection_change_notifier {
            carrier
                .observation
                .attach_change_notifier(Arc::clone(notifier));
        }
        if let Some(observer) = &self.connectivity_observer {
            carrier
                .observation
                .attach_history_observer(Arc::clone(observer));
        }
        let id = carrier.observation.connection_id_num();
        let mut tracked = self
            .tracked_connections
            .lock()
            .expect("tracked_connections lock is not poisoned");
        let mut already_present = false;
        tracked.retain(|weak| {
            let Some(obs) = weak.upgrade() else {
                return false;
            };
            if obs.is_closed() {
                obs.sync_observed_paths();
                return false;
            }
            if obs.connection_id_num() == id {
                already_present = true;
            }
            true
        });
        if !already_present && !carrier.observation.is_closed() {
            tracked.push(Arc::downgrade(&carrier.observation));
            drop(tracked);
            carrier.observation.record_established();
            if let Some(custom) = carrier.observation.custom_carrier() {
                let weak_obs = Arc::downgrade(&carrier.observation);
                let change_notifier = self.connection_change_notifier.clone();
                custom.set_observation_hook(Arc::new(move || {
                    if let Some(obs) = weak_obs.upgrade() {
                        obs.sync_observed_paths();
                    }
                    if let Some(notifier) = &change_notifier {
                        notifier();
                    }
                }));
            }
            self.notify_connection_change();
        }
    }

    /// Passively reads per-connection live records for this outgoing pairing
    /// without starting any network I/O or prolonging any connection (`#1278`).
    ///
    /// Includes all standing and draining connections until actual closure,
    /// with process-local opaque connection IDs, actual primary path instances,
    /// explicit missing-evidence labels, and actual subscription bindings.
    pub fn live_connection_records(
        &self,
        remote_alias: &str,
    ) -> Vec<shaman_protocol::LiveConnectionRecord> {
        self.live_connection_records_at(remote_alias, std::time::Instant::now())
    }

    /// Like [`Self::live_connection_records`], computing response and backup
    /// validation ages relative to `now` for deterministic injected-clock tests
    /// (`#1280`).
    pub fn live_connection_records_at(
        &self,
        remote_alias: &str,
        now: std::time::Instant,
    ) -> Vec<shaman_protocol::LiveConnectionRecord> {
        self.live_connection_records_with_sockets_at(remote_alias, now)
            .into_iter()
            .map(|entry| entry.record)
            .collect()
    }

    /// Like [`Self::live_connection_records_at`], also returning each live
    /// connection's current actual remote socket address (never serialized on
    /// the wire; used locally for passive Tailscale address matching, `#1288`).
    pub fn live_connection_records_with_sockets_at(
        &self,
        remote_alias: &str,
        now: std::time::Instant,
    ) -> Vec<shaman_protocol::LiveConnectionWithSocket> {
        let mut by_id: std::collections::BTreeMap<u64, Arc<CarrierObservation>> =
            std::collections::BTreeMap::new();
        {
            let mut tracked = self
                .tracked_connections
                .lock()
                .expect("tracked_connections lock is not poisoned");
            tracked.retain(|weak| {
                let Some(obs) = weak.upgrade() else {
                    return false;
                };
                if obs.is_closed() {
                    return false;
                }
                by_id.insert(obs.connection_id_num(), obs);
                true
            });
        }
        for carrier in self.live_carriers() {
            if !carrier.observation.is_closed() {
                by_id
                    .entry(carrier.observation.connection_id_num())
                    .or_insert_with(|| Arc::clone(&carrier.observation));
            }
        }
        let peer_fp = self.tls.expected_pin.to_hex();
        by_id
            .into_values()
            .filter_map(|obs| {
                let remote_addr = obs.primary_remote_addr();
                let local_ip = obs.primary_local_ip();
                obs.snapshot_at(&peer_fp, remote_alias, now).map(|record| {
                    shaman_protocol::LiveConnectionWithSocket {
                        record,
                        remote_addr,
                        local_ip,
                    }
                })
            })
            .collect()
    }

    /// Invalidates pre-wake/pre-roam route and backup validation evidence on
    /// all currently tracked connections while keeping saved pairings and
    /// allowing independently confirmed post-invalidation survivors (`#1280`).
    pub fn invalidate_route_evidence_at(&self, now: std::time::Instant) {
        let mut observations = Vec::new();
        {
            let mut tracked = self
                .tracked_connections
                .lock()
                .expect("tracked_connections lock is not poisoned");
            tracked.retain(|weak| {
                let Some(obs) = weak.upgrade() else {
                    return false;
                };
                if obs.is_closed() {
                    return false;
                }
                observations.push(obs);
                true
            });
        }
        for carrier in self.live_carriers() {
            if !carrier.observation.is_closed() {
                observations.push(Arc::clone(&carrier.observation));
            }
        }
        for obs in observations {
            obs.invalidate_evidence_at(now);
        }
        self.notify_connection_change();
    }

    pub(crate) fn has_live_carrier(&self) -> bool {
        !self.live_carriers().is_empty()
    }

    /// Returns one already-open standing carrier without dialling, probing, or
    /// prolonging any connection (`#1295`).
    pub(crate) fn existing_standing_carrier(&self) -> Option<Carrier> {
        self.live_carriers().into_iter().next()
    }

    /// Snapshot leases without marking a request as carried or opening a way.
    fn live_carriers(&self) -> Vec<Carrier> {
        let mut live: Vec<_> = self
            .over_ways
            .lock()
            .unwrap()
            .values()
            .filter_map(|shared| shared.peek_standing())
            .collect();
        if let Some((_, _, c)) = self.standing_direct_hostname.lock().unwrap().as_ref()
            && !c.is_closed()
        {
            live.push(c.clone());
        }
        if let Some((_, c)) = self.standing_direct_lan.lock().unwrap().as_ref()
            && !c.is_closed()
        {
            live.push(c.clone());
        }
        live
    }

    /// Updates foreground/upgrade demand for direct TCP → direct QUIC upgrades
    /// even when no relay ways are configured on the `Redeemer`.
    pub(crate) fn set_direct_quic_upgrade_demand(
        self: &Arc<Self>,
        foreground: bool,
        upgrades: bool,
        direct_context: impl FnOnce() -> DirectQuicUpgradeContext,
    ) -> bool {
        let demand_allows = foreground && upgrades;
        self.demand_allows_upgrades
            .store(demand_allows, Ordering::Release);
        if !demand_allows || !self.speculative_upgrades_allowed() {
            self.direct_quic_upgrade
                .lock()
                .expect("direct QUIC upgrade lock is not poisoned")
                .cancel_in_flight();
            self.late_upgrade.cancel();
            false
        } else if self.tls.enrollment_token().is_none() && self.needs_direct_quic_upgrade() {
            // If a standing direct TCP carrier (with no standing WSL or direct
            // QUIC carrier ahead of it) survived a network change, wake, or
            // foreground / Low Data Mode transition with no new HTTP requests,
            // resume its timer-driven background QUIC upgrade with fresh ways,
            // limits, and hook.
            self.ensure_direct_quic_upgrade_timer(direct_context());
            true
        } else {
            false
        }
    }

    pub(crate) fn set_packet_demand(
        self: &Arc<Self>,
        demand: crate::PacketDemand,
        direct_context: impl FnOnce() -> DirectQuicUpgradeContext,
        upgrade_hook: impl FnOnce() -> ConnectionUpgradedHook,
    ) {
        let live = self.live_carriers();
        for carrier in &live {
            if let CarrierSender::Custom(custom) = &carrier.sender {
                custom.set_packet_demand(demand.clone());
            }
        }

        if self.set_direct_quic_upgrade_demand(demand.foreground, demand.upgrades, direct_context) {
            self.cancel_relay_upgrade();
            return;
        }

        // HTTP/2 cannot coordinate probes. Give an eligible byte fallback one
        // packet-only retry after the initial race, keeping HTTP/2 in use
        // until the new connection proves both its identity and its health.
        let ([only], Some(relay)) = (
            live.as_slice(),
            demand.relay.filter(|_| {
                demand.foreground
                    && demand.upgrades
                    && self.speculative_upgrades_allowed()
                    && self.tls.enrollment_token().is_none()
            }),
        ) else {
            self.cancel_relay_upgrade();
            return;
        };
        if only.kind() != CarrierKind::Http2Relay
            || self
                .over_ways
                .lock()
                .unwrap()
                .get(&Way::Relay(relay.clone()))
                .and_then(|shared| shared.peek_standing())
                .is_none_or(|standing| !Arc::ptr_eq(&only.places, &standing.places))
        {
            self.cancel_relay_upgrade();
            return;
        }
        let fallback = Arc::downgrade(&only.places);
        let mut slot = self.relay_upgrade.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|old| old.network == demand.network && old.fallback.ptr_eq(&fallback))
        {
            return;
        }
        let (cancel, mut cancelled) = watch::channel(());
        *slot = Some(RelayUpgrade {
            fallback: fallback.clone(),
            network: demand.network,
            cancel,
        });
        drop(slot);

        let weak = Arc::downgrade(self);
        let on_upgraded = upgrade_hook();
        let delay = self.dialer.direct_retry_interval;
        tokio::spawn(async move {
            let wanted = Wanted(cancelled.clone());
            let retry = async {
                tokio::time::sleep(delay).await;
                let Some(client) = weak.upgrade() else { return };
                let current = || {
                    wanted.still()
                        && client.speculative_upgrades_allowed()
                        && demand.ways.packet_login(&relay)
                        && matches!(client.live_carriers().as_slice(), [only] if fallback.ptr_eq(&Arc::downgrade(&only.places)))
                };
                if !current() {
                    return;
                }
                let mut trace = crate::traversal::RelayDial::start(demand.server);
                trace.event("retrying QUIC from HTTP/2");
                let connect = client.verified_packet_relay(&relay, wanted.clone(), &trace);
                let Ok(Some(carrier)) =
                    tokio::time::timeout(client.dialer.handshake_timeout, connect).await
                else {
                    trace.finish("packet retry failed, retaining HTTP/2");
                    return;
                };
                if !current() {
                    carrier.give_up();
                    return;
                }
                let winner = StagedDialWinner {
                    way: StagedWay::Relay(relay),
                    carrier,
                    resolved_address: None,
                    lan_candidate: None,
                };
                if on_upgraded(&client, winner).is_some() {
                    trace.finish("upgraded HTTP/2 to QUIC");
                }
            };
            tokio::select! {
                biased;
                _ = cancelled.changed() => {},
                _ = retry => {},
            }
        });
    }

    pub(crate) fn cancel_relay_upgrade(&self) {
        // Keep a completed attempt recorded across visibility updates.
        self.relay_upgrade
            .lock()
            .unwrap()
            .take_if(|attempt| !attempt.cancel.is_closed());
    }

    async fn verified_packet_relay(
        &self,
        relay: &str,
        wanted: Wanted,
        trace: &crate::traversal::RelayDial,
    ) -> Option<Carrier> {
        let protocol = self.health_protocol?;
        let mut carrier = crate::direct_resolver::dial_packet_relay(
            relay,
            &self.dialer,
            &self.tls,
            wanted,
            trace,
        )
        .await?;
        let ConnectionHealthResult::Compatible(health) =
            verify_connection_health(&carrier, protocol, self.dialer.handshake_timeout).await
        else {
            carrier.give_up();
            return None;
        };
        carrier.verified_health = Some(Arc::new(*health));
        Some(carrier)
    }

    pub(crate) fn backup_answered_since(&self, start: std::time::Instant) -> bool {
        self.live_carriers().iter().any(
            |c| matches!(&c.sender, CarrierSender::Custom(custom) if custom.backup_answered_since(start)),
        )
    }

    pub(crate) fn has_validated_backup(&self) -> bool {
        self.live_carriers().iter().any(
            |c| matches!(&c.sender, CarrierSender::Custom(custom) if custom.has_validated_backup()),
        )
    }

    /// Passively inspects all currently live non-closed connections held by
    /// this client across `over_ways`, ephemeral hostname carriers, and
    /// ephemeral LAN carriers, distinguishing overlapping connections by path
    /// kind and count and marking the carrier actually carrying selected work
    /// (falling back to the highest-priority live path if none is recorded yet;
    /// ADR-0124, #1190). Performs zero network I/O.
    pub fn active_connections(&self) -> Vec<shaman_protocol::ActiveConnectionDetail> {
        use shaman_protocol::{ActiveConnectionDetail, RelayLegCarrier, ServingPathKind};
        use std::collections::BTreeMap;

        let mut counts: BTreeMap<ServingPathKind, u32> = BTreeMap::new();
        let mut packet = None;
        for carrier in self.live_carriers() {
            if carrier.kind() == CarrierKind::Http3Relay
                && let CarrierSender::Custom(custom) = &carrier.sender
            {
                let local = custom.local_relay_udp();
                packet = Some(match packet {
                    Some(previous) if previous != local => None,
                    _ => local,
                });
            }
            *counts
                .entry(carrier.kind().to_serving_path_kind())
                .or_default() += 1;
        }

        const ORDER: [ServingPathKind; 5] = [
            ServingPathKind::DirectWsl,
            ServingPathKind::DirectQuic,
            ServingPathKind::DirectTcp,
            ServingPathKind::RelayQuic,
            ServingPathKind::RelayHttp2WebSocket,
        ];
        let tracked_work_path = *self
            .active_work_path
            .lock()
            .expect("active_work_path lock is not poisoned");
        let selected_path = tracked_work_path
            .filter(|kind| counts.get(kind).copied().unwrap_or(0) > 0)
            .or_else(|| {
                ORDER
                    .into_iter()
                    .find(|kind| counts.get(kind).copied().unwrap_or(0) > 0)
            });

        let mut details = Vec::new();
        for kind in ORDER {
            if let Some(&connections) = counts.get(&kind)
                && connections > 0
            {
                let carrying_selected_work = selected_path == Some(kind);
                let this_device_carrier = match kind {
                    ServingPathKind::RelayHttp2WebSocket => Some(RelayLegCarrier::WebSocket),
                    ServingPathKind::RelayQuic => packet.flatten().map(|udp| {
                        if udp {
                            RelayLegCarrier::Udp
                        } else {
                            RelayLegCarrier::WebSocket
                        }
                    }),
                    _ => None,
                };
                details.push(ActiveConnectionDetail {
                    path: kind,
                    connections,
                    carrying_selected_work,
                    this_device_carrier,
                    remote_carrier: None,
                });
            }
        }
        details
    }

    /// Passively inspects in-progress dial or upgrade attempts for this remote
    /// without starting any network I/O (ADR-0124, #1190).
    pub fn active_attempts(&self) -> Vec<shaman_protocol::RemoteAttemptDetail> {
        let mut attempts = Vec::new();
        if self.late_upgrade.is_in_flight() {
            attempts.push(shaman_protocol::RemoteAttemptDetail {
                label: "Trying direct HTTP/3".to_owned(),
            });
        }
        let trying_direct = self
            .changed_offer_retry
            .lock()
            .expect("changed_offer_retry lock is not poisoned")
            .trying
            || self
                .direct_retry
                .lock()
                .expect("direct_retry lock is not poisoned")
                .trying;
        if trying_direct {
            attempts.push(shaman_protocol::RemoteAttemptDetail {
                label: "Trying direct".to_owned(),
            });
        }
        let dialing = !self
            .in_flight_dial
            .lock()
            .expect("in_flight_dial lock is not poisoned")
            .is_empty()
            || !self
                .in_flight_staged_dial
                .lock()
                .expect("in_flight_staged_dial lock is not poisoned")
                .is_empty();
        if dialing && attempts.is_empty() {
            attempts.push(shaman_protocol::RemoteAttemptDetail {
                label: "Connecting".to_owned(),
            });
        }
        attempts
    }

    /// Takes up following what the Serving Server tells, answering whether
    /// nothing did so already.
    pub fn begin_following(&self) -> bool {
        let mut slot = self
            .pairing_feed
            .lock()
            .expect("pairing feed slot lock is not poisoned");
        let begun = self.following.send_if_modified(|following| {
            let begun = *following == Following::Unfollowed;
            if begun {
                *following = Following::Followed;
            }
            begun
        });
        if begun {
            slot.generation = slot.generation.wrapping_add(1);
        }
        begun
    }

    /// Atomically claims the single authoritative managed pairing-feed slot
    /// when `following` is [`Following::Unfollowed`], returning its generation
    /// token and cancellation receiver. Any older task holding a previous
    /// generation token is fenced and cannot clobber `following` or re-loop.
    pub fn try_claim_pairing_feed(&self) -> Option<(u64, watch::Receiver<()>)> {
        let (old_cancel, old_task, claimed) = {
            let mut slot = self
                .pairing_feed
                .lock()
                .expect("pairing feed slot lock is not poisoned");
            let begun = self.following.send_if_modified(|following| {
                let begun = *following == Following::Unfollowed;
                if begun {
                    *following = Following::Followed;
                }
                begun
            });
            if !begun {
                return None;
            }
            slot.generation = slot.generation.wrapping_add(1).max(1);
            let generation = slot.generation;
            let (cancel_tx, cancel_rx) = watch::channel(());
            let old_cancel = slot.cancel.replace(cancel_tx);
            let old_task = slot.task.take();
            (old_cancel, old_task, (generation, cancel_rx))
        };
        drop(old_cancel);
        if let Some(task) = old_task {
            task.abort();
        }
        Some(claimed)
    }

    /// Attaches `abort` to the active managed pairing-feed slot only if
    /// `generation` is still current; otherwise aborts `abort` immediately so a
    /// task spawned concurrently with [`Self::fence_pairing_feed`] never lingers.
    pub fn attach_pairing_feed_task(&self, generation: u64, abort: tokio::task::AbortHandle) {
        let stale = {
            let mut slot = self
                .pairing_feed
                .lock()
                .expect("pairing feed slot lock is not poisoned");
            if slot.generation == generation && slot.cancel.is_some() {
                slot.task.replace(abort)
            } else {
                Some(abort)
            }
        };
        if let Some(task) = stale {
            task.abort();
        }
    }

    /// Whether `generation` is still the current managed pairing-feed authority.
    pub fn is_pairing_feed_current(&self, generation: u64) -> bool {
        let slot = self
            .pairing_feed
            .lock()
            .expect("pairing feed slot lock is not poisoned");
        slot.generation == generation && slot.cancel.is_some()
    }

    /// Whether a managed `keep_up` pairing feed task currently holds the slot.
    pub fn has_managed_pairing_feed(&self) -> bool {
        let slot = self
            .pairing_feed
            .lock()
            .expect("pairing feed slot lock is not poisoned");
        slot.cancel.is_some()
    }

    /// Transitions `following` to `next` ONLY if `generation` is still the
    /// current pairing-feed authority. A fenced task exiting concurrently
    /// returns `false` without touching `following` or the replacement slot.
    pub fn finish_pairing_feed(&self, generation: u64, next: Following) -> bool {
        let (old_cancel, old_task) = {
            let mut slot = self
                .pairing_feed
                .lock()
                .expect("pairing feed slot lock is not poisoned");
            if slot.generation != generation || slot.cancel.is_none() {
                return false;
            }
            if next == Following::Followed {
                return true;
            }
            let old_cancel = slot.cancel.take();
            let old_task = slot.task.take();
            self.following.send_replace(next);
            (old_cancel, old_task)
        };
        drop(old_cancel);
        drop(old_task);
        true
    }

    /// Fences and stops any active `GET /v1/pairing/updates` feed task on this
    /// client locally without waiting on a vanished producer, incrementing the
    /// feed generation and resetting `following` atomically under the slot lock
    /// so a single replacement feed may start immediately.
    pub fn fence_pairing_feed(&self) {
        let (old_cancel, old_task) = {
            let mut slot = self
                .pairing_feed
                .lock()
                .expect("pairing feed slot lock is not poisoned");
            slot.generation = slot.generation.wrapping_add(1).max(1);
            let old = (slot.cancel.take(), slot.task.take());
            self.following.send_replace(Following::Unfollowed);
            old
        };
        drop(old_cancel);
        if let Some(task) = old_task {
            task.abort();
        }
    }

    /// Immediately cuts standing connections on disabled ways while preserving
    /// independent permitted paths (Spec #1168, ADR-0121, #1187).
    pub fn cut_disabled_ways(
        &self,
        direct_suspended: bool,
        active_direct_ips: &HashSet<SocketAddr>,
        active_hostnames: &HashSet<HostnameKey>,
        active_relays: &HashSet<String>,
    ) {
        if direct_suspended {
            self.cancel_direct_retry(false);
        }
        let hostname = {
            let mut slot = self.standing_direct_hostname.lock().unwrap();
            slot.take_if(|(key, _, _)| direct_suspended || !active_hostnames.contains(key))
        };
        if let Some((_, _, carrier)) = hostname {
            self.retire_direct(carrier, Some(active_relays));
        }
        if direct_suspended {
            let lan = self.standing_direct_lan.lock().unwrap().take();
            if let Some((_, carrier)) = lan {
                self.retire_direct(carrier, Some(active_relays));
            }
        }

        let to_cut: Vec<_> = {
            let over = self
                .over_ways
                .lock()
                .expect("Pairing client lock is not poisoned");
            over.iter()
                .filter_map(|(way, conn)| match way {
                    Way::Direct(addr) if direct_suspended || !active_direct_ips.contains(addr) => {
                        Some((true, Arc::clone(conn)))
                    }
                    Way::Relay(relay) if !active_relays.contains(relay) => {
                        Some((false, Arc::clone(conn)))
                    }
                    _ => None,
                })
                .collect()
        };
        for (direct, conn) in to_cut {
            if direct && let Some(carrier) = conn.peek_standing() {
                conn.retire_standing();
                self.retire_direct(carrier, Some(active_relays));
            } else {
                conn.give_up_standing();
            }
        }
    }

    // Drop the candidate address independently of a proven relay path.
    // No new TLS handshake or subscription publisher on a same-connection move.
    fn retire_direct(&self, carrier: Carrier, allowed: Option<&HashSet<String>>) {
        if let CarrierSender::Custom(custom) = &carrier.sender
            && let Some(relay) = custom.retire_direct()
            && allowed.is_none_or(|ways| ways.contains(&relay))
        {
            self.over(&Way::Relay(relay)).install_standing(carrier);
        } else if allowed.is_some() {
            carrier.give_up();
        }
    }

    /// Immediately cuts every standing connection and in-flight dial on this
    /// client and fences its pairing feed (used on peer removal, authenticated
    /// revocation, or identity replacement).
    pub fn give_up_all_standing(&self) {
        self.fence_pairing_feed();
        self.abandon_in_flight_dial();
        self.cancel_relay_upgrade();
        self.cancel_direct_retry(false);
        if let Some((_, _, carrier)) = self
            .standing_direct_hostname
            .lock()
            .expect("standing hostname direct lock is not poisoned")
            .take()
        {
            carrier.give_up();
        }
        if let Some((_, carrier)) = self
            .standing_direct_lan
            .lock()
            .expect("standing LAN direct lock is not poisoned")
            .take()
        {
            carrier.give_up();
        }
        let connections: Vec<Arc<SharedConnection>> = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .values()
            .cloned()
            .collect();
        for conn in connections {
            conn.give_up_standing();
        }
        let _ = self
            .active_work_path
            .lock()
            .expect("active_work_path lock is not poisoned")
            .take();
    }

    /// Installs a freshly proven replacement [`StagedDialWinner`] for new
    /// traffic and retires all other standing connections without aborting
    /// already in-flight requests on them.
    pub fn install_replaced_winner(
        &self,
        winner: StagedDialWinner,
    ) -> (Way, Option<DirectEndpointKey>, Carrier) {
        let winner_id = winner.carrier.observation.connection_id();
        let replaced_kind = winner.carrier.kind();
        let replaced_path = replaced_kind.to_serving_path_kind();
        let superseded: Vec<(String, shaman_protocol::ServingPathKind)> = self
            .live_carriers()
            .into_iter()
            .filter(|c| c.observation.connection_id() != winner_id)
            .map(|c| {
                (
                    c.observation.connection_id(),
                    c.kind().to_serving_path_kind(),
                )
            })
            .collect();
        self.track_carrier(&winner.carrier);
        self.note_active_work_carrier(replaced_kind);
        if replaced_kind == CarrierKind::Http2Tcp {
            self.arm_direct_quic_upgrade_if_unarmed();
        }
        let installed = if let Some(lan_key) = winner.lan_candidate {
            let way = Way::Direct(lan_key.tcp_socket_addr());
            *self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned") =
                Some((lan_key, winner.carrier.clone()));
            self.retire_all_standing_except(None, false, true);
            (way, None, winner.carrier)
        } else {
            match winner.way {
                StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                    let way = Way::Direct(ip.tcp_socket_addr());
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    self.retire_all_standing_except(Some(&way), false, false);
                    (way, Some(ip.direct_key()), winner.carrier)
                }
                StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
                    let key = host.key();
                    let way = Way::Hostname {
                        host: key.canonical_ascii.clone(),
                        port: key.ports.tcp.get(),
                    };
                    if let Some(resolved_addr) = winner.resolved_address {
                        *self
                            .standing_direct_hostname
                            .lock()
                            .expect("standing hostname direct lock is not poisoned") =
                            Some((key, resolved_addr, winner.carrier.clone()));
                    }
                    self.retire_all_standing_except(None, true, false);
                    (way, Some(host.direct_key()), winner.carrier)
                }
                StagedWay::Wsl { port } => {
                    let way = Way::Wsl { port };
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    self.retire_all_standing_except(Some(&way), false, false);
                    (way, None, winner.carrier)
                }
                StagedWay::Relay(relay) => {
                    let way = Way::Relay(relay);
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    self.retire_all_standing_except(Some(&way), false, false);
                    (way, None, winner.carrier)
                }
            }
        };
        self.carrier_installed.send_replace(());
        for (old_id, old_path) in superseded {
            self.record_event(
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::Replaced,
                )
                .with_connection_id(old_id)
                .with_previous_path(Some(old_path))
                .with_path(Some(replaced_path))
                .with_replacement_connection_id(winner_id.clone()),
            );
        }
        installed
    }

    /// Installs a freshly proven Direct, Hostname, WSL, or ephemeral LAN
    /// upgrade winner so all new traffic, reopened subscriptions, and the
    /// reopened pairing feed immediately prefer it ahead of any superseded
    /// direct carrier or Relay, while letting in-flight requests finish where
    /// they started and leaving independent permitted Relay connections
    /// standing for draining work and fallback.
    pub fn install_upgraded_direct_winner(
        &self,
        winner: StagedDialWinner,
    ) -> (Way, Option<DirectEndpointKey>, Carrier) {
        let winner_id = winner.carrier.observation.connection_id();
        let upgraded_kind = winner.carrier.kind();
        let upgraded_path = upgraded_kind.to_serving_path_kind();
        let target_way = if let Some(lan_key) = &winner.lan_candidate {
            Some(Way::Direct(lan_key.tcp_socket_addr()))
        } else {
            match &winner.way {
                StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                    Some(Way::Direct(ip.tcp_socket_addr()))
                }
                StagedWay::Direct(StagedDirectWay::Hostname(_)) => None,
                StagedWay::Wsl { port } => Some(Way::Wsl { port: *port }),
                StagedWay::Relay(relay) => Some(Way::Relay(relay.clone())),
            }
        };
        let is_relay_upgrade = matches!(winner.way, StagedWay::Relay(_));
        let mut superseded: Vec<(String, shaman_protocol::ServingPathKind)> = Vec::new();
        if !is_relay_upgrade {
            if let Some((_, _, old)) = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned")
                .as_ref()
                && !old.is_closed()
                && old.observation.connection_id() != winner_id
            {
                superseded.push((
                    old.observation.connection_id(),
                    old.kind().to_serving_path_kind(),
                ));
            }
            if let Some((_, old)) = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned")
                .as_ref()
                && !old.is_closed()
                && old.observation.connection_id() != winner_id
            {
                superseded.push((
                    old.observation.connection_id(),
                    old.kind().to_serving_path_kind(),
                ));
            }
            let direct_standing: Vec<Carrier> = self
                .over_ways
                .lock()
                .expect("Pairing client lock is not poisoned")
                .iter()
                .filter(|(way, _)| {
                    matches!(way, Way::Direct(_)) || target_way.as_ref() == Some(*way)
                })
                .filter_map(|(_, shared)| shared.peek_standing())
                .collect();
            for old in direct_standing {
                let old_id = old.observation.connection_id();
                if old_id != winner_id && !superseded.iter().any(|(id, _)| id == &old_id) {
                    superseded.push((old_id, old.kind().to_serving_path_kind()));
                }
            }
        } else if let Some(way) = &target_way
            && let Some(old) = self.over(way).peek_standing()
            && old.observation.connection_id() != winner_id
        {
            superseded.push((
                old.observation.connection_id(),
                old.kind().to_serving_path_kind(),
            ));
        }

        self.track_carrier(&winner.carrier);
        self.note_active_work_carrier(upgraded_kind);
        if upgraded_kind == CarrierKind::Http2Tcp {
            self.arm_direct_quic_upgrade_if_unarmed();
        }
        let installed = if let Some(lan_key) = winner.lan_candidate {
            let way = Way::Direct(lan_key.tcp_socket_addr());
            self.install_standing_lan(lan_key, winner.carrier.clone());
            self.retire_standing_direct_except(None, false, true);
            (way, None, winner.carrier)
        } else {
            match winner.way {
                StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                    let way = Way::Direct(ip.tcp_socket_addr());
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    self.retire_standing_direct_except(Some(&way), false, false);
                    (way, Some(ip.direct_key()), winner.carrier)
                }
                StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
                    let key = host.key();
                    let way = Way::Hostname {
                        host: key.canonical_ascii.clone(),
                        port: key.ports.tcp.get(),
                    };
                    if let Some(resolved_addr) = winner.resolved_address {
                        *self
                            .standing_direct_hostname
                            .lock()
                            .expect("standing hostname direct lock is not poisoned") =
                            Some((key, resolved_addr, winner.carrier.clone()));
                        self.retire_standing_direct_except(None, true, false);
                    } else {
                        winner.carrier.give_up();
                    }
                    (way, Some(host.direct_key()), winner.carrier)
                }
                StagedWay::Wsl { port } => {
                    let way = Way::Wsl { port };
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    self.retire_standing_direct_except(None, false, false);
                    (way, None, winner.carrier)
                }
                StagedWay::Relay(relay) => {
                    let way = Way::Relay(relay);
                    self.over(&way)
                        .install_standing_replacing(winner.carrier.clone());
                    (way, None, winner.carrier)
                }
            }
        };
        self.carrier_installed.send_replace(());
        for (old_id, old_path) in superseded {
            self.record_event(
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::Replaced,
                )
                .with_connection_id(old_id)
                .with_previous_path(Some(old_path))
                .with_path(Some(upgraded_path))
                .with_replacement_connection_id(winner_id.clone()),
            );
        }
        installed
    }

    /// Retires superseded direct standing connections (direct IPs, hostname,
    /// and LAN) other than the kept target without interrupting in-flight
    /// requests and while leaving independent Relay connections standing.
    fn retire_standing_direct_except(
        &self,
        keep_way: Option<&Way>,
        keep_hostname: bool,
        keep_lan: bool,
    ) {
        if !keep_hostname
            && let Some((_, _, old)) = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned")
                .take()
        {
            old.observation.mark_draining();
        }
        if !keep_lan
            && let Some((_, old)) = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned")
                .take()
        {
            old.observation.mark_draining();
        }
        let connections: Vec<Arc<SharedConnection>> = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .iter()
            .filter(|(way, _)| matches!(way, Way::Direct(_)) && keep_way != Some(*way))
            .map(|(_, conn)| Arc::clone(conn))
            .collect();
        for conn in connections {
            conn.retire_standing();
        }
    }

    /// Retires every standing connection other than the kept target so new
    /// requests use the replacement connection while already in-flight requests
    /// finish where they started.
    pub fn retire_all_standing_except(
        &self,
        keep_way: Option<&Way>,
        keep_hostname: bool,
        keep_lan: bool,
    ) {
        if !keep_hostname
            && let Some((_, _, old)) = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned")
                .take()
        {
            old.observation.mark_draining();
        }
        if !keep_lan
            && let Some((_, old)) = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned")
                .take()
        {
            old.observation.mark_draining();
        }
        let connections: Vec<Arc<SharedConnection>> = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .iter()
            .filter(|(way, _)| keep_way != Some(*way))
            .map(|(_, conn)| Arc::clone(conn))
            .collect();
        for conn in connections {
            conn.retire_standing();
        }
    }

    /// Returns `true` when speculative background direct upgrades are permitted
    /// under current Low Data Mode and foreground/background policy (ADR-0123).
    pub fn speculative_upgrades_allowed(&self) -> bool {
        !self.low_data_mode.load(Ordering::Acquire) && !self.backgrounded.is_paused()
    }

    /// Returns `true` when this client currently holds at least one open
    /// standing connection (direct, hostname, LAN, WSL, or Relay).
    pub fn has_any_standing_connection(&self) -> bool {
        if self.standing_hostname_direct().is_some() || self.standing_lan_direct().is_some() {
            return true;
        }
        let connections = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        connections.iter().any(|conn| conn.standing().is_some())
    }

    /// Returns `true` when at least one coalesced staged dial or per-way dial
    /// is currently in flight on this client.
    pub fn has_in_flight_staged_dials(&self) -> bool {
        let has_staged = {
            let mut staged = self
                .in_flight_staged_dial
                .lock()
                .expect("in-flight staged dial lock is not poisoned");
            staged.retain(|flight| {
                if flight.waiting.strong_count() == 0 {
                    flight.abort.abort();
                    false
                } else {
                    true
                }
            });
            !staged.is_empty()
        };
        if has_staged {
            return true;
        }
        let connections = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        connections.iter().any(|conn| conn.is_making())
    }

    /// Validates all currently standing connections on this client via
    /// authenticated `GET /health` within `deadline`, keeping healthy survivors
    /// (and returning the live [`PairingHealth`] for immediate grant
    /// reconciliation), reporting definitive 401/incompatible rejections
    /// immediately, and giving up dead/timed-out survivors.
    pub async fn validate_standing_connections(
        &self,
        protocol: PairingProtocol,
        deadline: tokio::time::Duration,
    ) -> SurvivorValidation {
        enum OneCheck {
            Healthy(Box<PairingHealth>),
            AnsweredNoHealth,
            Revoked {
                way: Way,
                server: AuthenticatedServerConnection,
            },
            Incompatible {
                way: Way,
                behind: Behind,
            },
            GivenUp,
            Abandoned,
            NoneStanding,
        }

        let over_ways: Vec<(Way, Arc<SharedConnection>)> = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .iter()
            .map(|(way, conn)| (way.clone(), Arc::clone(conn)))
            .collect();

        let way_checks = over_ways.into_iter().map(|(way, conn)| async move {
            match conn.check_health(protocol, deadline).await {
                CheckedHealth::Healthy(health) => OneCheck::Healthy(health),
                CheckedHealth::AnsweredNoHealth => OneCheck::AnsweredNoHealth,
                CheckedHealth::Revoked(server) => OneCheck::Revoked { way, server },
                CheckedHealth::Incompatible(behind) => OneCheck::Incompatible { way, behind },
                CheckedHealth::GivenUp => OneCheck::GivenUp,
                CheckedHealth::Abandoned => OneCheck::Abandoned,
                CheckedHealth::NoneStanding => OneCheck::NoneStanding,
            }
        });

        async fn check_standing_carrier<K>(
            slot: &StdMutex<Option<K>>,
            extract: impl FnOnce(&K) -> Option<(Way, Carrier)>,
            matches_places: impl FnOnce(&K, &Arc<tokio::sync::Semaphore>) -> bool,
            protocol: PairingProtocol,
            deadline: tokio::time::Duration,
        ) -> OneCheck {
            let standing = {
                let mut guard = slot.lock().expect("standing carrier lock is not poisoned");
                match guard.as_ref() {
                    Some(entry) => match extract(entry) {
                        Some(pair) => Some(pair),
                        None => {
                            *guard = None;
                            None
                        }
                    },
                    None => None,
                }
            };
            let Some((way, carrier)) = standing else {
                return OneCheck::NoneStanding;
            };
            let checked_places = Arc::clone(&carrier.places);
            let server = carrier.server.clone();
            match verify_connection_health(&carrier, protocol, deadline).await {
                ConnectionHealthResult::Compatible(health) => OneCheck::Healthy(health),
                other => {
                    {
                        let mut guard = slot.lock().expect("standing carrier lock is not poisoned");
                        if guard
                            .as_ref()
                            .is_some_and(|current| matches_places(current, &checked_places))
                        {
                            *guard = None;
                        }
                    }
                    carrier.give_up();
                    match other {
                        ConnectionHealthResult::Revoked => OneCheck::Revoked { way, server },
                        ConnectionHealthResult::Incompatible(behind) => {
                            OneCheck::Incompatible { way, behind }
                        }
                        ConnectionHealthResult::Failed => OneCheck::GivenUp,
                        ConnectionHealthResult::Compatible(_) => unreachable!(),
                    }
                }
            }
        }

        let hostname_check = check_standing_carrier(
            &self.standing_direct_hostname,
            |(host_key, _, carrier)| {
                (!carrier.is_closed()).then(|| {
                    (
                        Way::Hostname {
                            host: host_key.canonical_ascii.clone(),
                            port: host_key.ports.tcp.get(),
                        },
                        carrier.clone(),
                    )
                })
            },
            |(_, _, current), checked_places| Arc::ptr_eq(&current.places, checked_places),
            protocol,
            deadline,
        );

        let lan_check = check_standing_carrier(
            &self.standing_direct_lan,
            |(lan_key, carrier)| {
                (!carrier.is_closed())
                    .then(|| (Way::Direct(lan_key.tcp_socket_addr()), carrier.clone()))
            },
            |(_, current), checked_places| Arc::ptr_eq(&current.places, checked_places),
            protocol,
            deadline,
        );

        let (mut results, host_res, lan_res, staged_res) = futures_util::future::join4(
            futures_util::future::join_all(way_checks),
            hostname_check,
            lan_check,
            self.check_in_flight_staged_dials(deadline),
        )
        .await;
        results.push(host_res);
        results.push(lan_res);
        for staged in staged_res {
            results.push(match staged {
                CheckedConnection::Answered => OneCheck::AnsweredNoHealth,
                CheckedConnection::GivenUp => OneCheck::GivenUp,
                CheckedConnection::Abandoned => OneCheck::Abandoned,
                CheckedConnection::NoneStanding => OneCheck::NoneStanding,
            });
        }

        let mut answered = 0usize;
        let mut given_up = 0usize;
        let mut abandoned = 0usize;
        let mut health: Option<Box<PairingHealth>> = None;
        let mut revoked: Option<(Way, AuthenticatedServerConnection)> = None;
        let mut incompatible: Option<(Way, Behind)> = None;

        for result in results {
            match result {
                OneCheck::Healthy(h) => {
                    answered += 1;
                    if health.is_none() {
                        health = Some(h);
                    }
                }
                OneCheck::AnsweredNoHealth => {
                    answered += 1;
                }
                OneCheck::Revoked { way, server } => {
                    given_up += 1;
                    if revoked.is_none() {
                        revoked = Some((way, server));
                    }
                }
                OneCheck::Incompatible { way, behind } => {
                    given_up += 1;
                    if incompatible.is_none() {
                        incompatible = Some((way, behind));
                    }
                }
                OneCheck::GivenUp => {
                    given_up += 1;
                }
                OneCheck::Abandoned => {
                    abandoned += 1;
                }
                OneCheck::NoneStanding => {}
            }
        }
        if abandoned > 0 {
            self.abandon_in_flight_dial();
        }
        if let Some((way, server)) = revoked {
            return SurvivorValidation::Revoked { way, server };
        }
        let checked = crate::ConnectionsChecked {
            answered,
            given_up,
            abandoned,
        };
        if answered > 0 {
            return SurvivorValidation::Survived { checked, health };
        }
        if let Some((way, behind)) = incompatible {
            return SurvivorValidation::Incompatible { way, behind };
        }
        SurvivorValidation::Failed { checked }
    }

    /// Returns `true` when this client currently holds a live, health-validated
    /// standing HTTP/2 connection on at least one way permitted by `input`.
    pub fn has_live_validated_connection(&self, input: &StagedDialInput) -> bool {
        let is_validated = |carrier: &Carrier| {
            !carrier.is_closed()
                && (self.health_protocol.is_none() || carrier.verified_health.is_some())
        };
        for &port in &input.wsl_ports {
            let way = Way::Wsl { port };
            if self.dialer.dials(&way)
                && self
                    .over(&way)
                    .standing()
                    .as_ref()
                    .is_some_and(is_validated)
            {
                return true;
            }
        }
        for direct in input
            .recent_direct
            .iter()
            .chain(input.unproven_direct.iter())
        {
            if let StagedDirectWay::Ip(ip) = direct {
                let way = Way::Direct(ip.tcp_socket_addr());
                if self.dialer.dials(&way)
                    && self
                        .over(&way)
                        .standing()
                        .as_ref()
                        .is_some_and(is_validated)
                {
                    return true;
                }
            }
        }
        if let Some((host_key, _, carrier)) = self.standing_hostname_direct_with_key() {
            let still_offered = input
                .recent_direct
                .iter()
                .chain(input.unproven_direct.iter())
                .any(|d| matches!(d, StagedDirectWay::Hostname(h) if h.key() == host_key));
            if still_offered && is_validated(&carrier) {
                return true;
            }
        }
        if let Some((_, carrier)) = self.standing_lan_direct()
            && is_validated(&carrier)
        {
            return true;
        }
        for relay in &input.relays {
            let way = Way::Relay(relay.clone());
            if (input.allow_unchosen_relays || self.dialer.dials(&way))
                && self
                    .over(&way)
                    .standing()
                    .as_ref()
                    .is_some_and(is_validated)
            {
                return true;
            }
        }
        false
    }

    /// Whether this client was made for the Pairing of `server_pin` made
    /// `generation`th: it pins that full fingerprint, and was made for that
    /// very Pairing.
    pub fn pins(&self, server_pin: Fingerprint, generation: u64) -> bool {
        self.dialer.server == server_pin && self.generation == generation
    }

    /// Allocates the next monotonic observation sequence number for a request
    /// sent through this client.
    pub fn next_observation(&self) -> u64 {
        next_observation(&self.observations)
    }
}

/// How a Serving Server's direct ways are being tried again in the
/// background, while what is asked of it rides a joined stream.
#[derive(Default)]
pub struct DirectRetry {
    /// When they were last tried.
    pub tried: Option<tokio::time::Instant>,
    /// Whether they are being tried just now.
    pub trying: bool,
    /// Monotonic generation bumped on cancellation (e.g. `Closed`, network
    /// change, or a newer changed-offer retry) so an in-flight background
    /// direct retry cannot install a stale or disabled carrier.
    pub generation: u64,
    /// Cancellation channel for the currently running background direct retry.
    pub cancel_current: Option<watch::Sender<()>>,
}

#[derive(Default)]
pub(crate) struct LateUpgradeSlot {
    cancel: StdMutex<Option<watch::Sender<()>>>,
    next_id: AtomicU64,
    active_id: AtomicU64,
    done: tokio::sync::Notify,
}

impl LateUpgradeSlot {
    fn begin(&self) -> (u64, watch::Receiver<()>) {
        let (cancel_tx, cancel_rx) = watch::channel(());
        let mut slot = self
            .cancel
            .lock()
            .expect("late upgrade cancel lock is not poisoned");
        // Cancel any superseded late upgrade before installing this one.
        drop(slot.replace(cancel_tx));
        let next = self
            .next_id
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
            .max(1);
        self.active_id.store(next, Ordering::Release);
        (next, cancel_rx)
    }

    fn finish(&self, id: u64) {
        let _ = self
            .active_id
            .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
        self.done.notify_waiters();
    }

    fn cancel(&self) {
        let mut slot = self
            .cancel
            .lock()
            .expect("late upgrade cancel lock is not poisoned");
        drop(slot.take());
        self.active_id.store(0, Ordering::Release);
        self.done.notify_waiters();
    }

    fn is_in_flight(&self) -> bool {
        self.active_id.load(Ordering::Acquire) != 0
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.done.notified()
    }
}

#[derive(Clone)]
pub(crate) struct DirectQuicUpgradeContext {
    pub(crate) input: StagedDialInput,
    pub(crate) resolver: Arc<dyn HostResolver>,
    pub(crate) limits: DirectDialLimits,
    pub(crate) on_upgraded: Option<ConnectionUpgradedHook>,
}

enum NextRetryAction {
    StalePass,
    ProbeNow,
    WaitUntil(tokio::time::Instant),
}

pub(crate) struct DirectQuicUpgrade {
    network_generation: u64,
    backoff_step: usize,
    next_retry_at: Option<tokio::time::Instant>,
    backoff: [std::time::Duration; 4],
    timer_running: bool,
    generation: u64,
    cancel_current: Option<watch::Sender<()>>,
    latest_context: Option<DirectQuicUpgradeContext>,
}

impl Default for DirectQuicUpgrade {
    fn default() -> Self {
        Self {
            network_generation: 0,
            backoff_step: 0,
            next_retry_at: None,
            backoff: crate::DEFAULT_QUIC_UPGRADE_BACKOFF,
            timer_running: false,
            generation: 0,
            cancel_current: None,
            latest_context: None,
        }
    }
}

impl DirectQuicUpgrade {
    /// Arms the initial `backoff[0]` delay after a standing direct TCP carrier
    /// is installed (or its bounded late upgrade fails), so the first
    /// background retry waits `backoff[0]` and subsequent failures advance to
    /// `backoff[1] -> backoff[2] -> backoff[3]`.
    fn arm_after_tcp_install(
        &mut self,
        network_generation: u64,
        backoff: [std::time::Duration; 4],
    ) {
        self.network_generation = network_generation;
        self.backoff = backoff;
        self.backoff_step = 1;
        self.next_retry_at = Some(tokio::time::Instant::now() + backoff[0]);
    }

    /// Arms `backoff[0]` when a direct TCP carrier is installed outside
    /// `carrier_staged` (e.g. `install_replaced_winner`, `install_standing_lan`,
    /// or `install_upgraded_direct_winner`) and no unexpired backoff is armed
    /// for `network_generation`.
    fn arm_if_unarmed(&mut self, network_generation: u64) {
        let now = tokio::time::Instant::now();
        let unexpired_same_net = self.network_generation == network_generation
            && self.next_retry_at.is_some_and(|at| now < at);
        if !unexpired_same_net {
            let backoff = self.backoff;
            self.arm_after_tcp_install(network_generation, backoff);
        }
    }

    /// Stores the latest upgrade context (tightening any previously armed
    /// production-default deadline to `context.limits.quic_upgrade_backoff[0]`
    /// when a shorter injectable backoff is supplied).
    fn store_context(&mut self, context: DirectQuicUpgradeContext) {
        let new_backoff = context.limits.quic_upgrade_backoff;
        if let Some(deadline) = self.next_retry_at {
            let max_initial = tokio::time::Instant::now() + new_backoff[0];
            if self.backoff_step <= 1 && deadline > max_initial {
                self.next_retry_at = Some(max_initial);
            }
        }
        self.backoff = new_backoff;
        self.latest_context = Some(context);
    }

    fn try_begin_timer(&mut self, network_generation: u64) -> Option<(u64, watch::Receiver<()>)> {
        if self.network_generation != network_generation {
            self.cancel_in_flight();
            self.network_generation = network_generation;
            self.backoff_step = 0;
            self.next_retry_at = None;
        }
        if self.timer_running {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let (cancel_tx, cancel_rx) = watch::channel(());
        self.timer_running = true;
        self.cancel_current = Some(cancel_tx);
        Some((self.generation, cancel_rx))
    }

    fn is_current(&self, pass_gen: u64) -> bool {
        self.generation == pass_gen
    }

    fn latest_context(&self) -> Option<DirectQuicUpgradeContext> {
        self.latest_context.clone()
    }

    /// Decides whether `pass_gen` should probe now, sleep until a backoff
    /// deadline, or exit because it was superseded. Resets backoff immediately
    /// if `network_generation` advanced while the task was alive.
    fn next_retry_action(&mut self, pass_gen: u64, network_generation: u64) -> NextRetryAction {
        if self.generation != pass_gen {
            return NextRetryAction::StalePass;
        }
        if self.network_generation != network_generation {
            self.network_generation = network_generation;
            self.backoff_step = 0;
            self.next_retry_at = None;
        }
        match self.next_retry_at {
            Some(deadline) if tokio::time::Instant::now() < deadline => {
                NextRetryAction::WaitUntil(deadline)
            }
            _ => NextRetryAction::ProbeNow,
        }
    }

    /// Finishes `pass_gen`, returning `true` if the pass is still current.
    fn finish_pass(&mut self, pass_gen: u64) -> bool {
        let still_current = self.generation == pass_gen;
        if still_current {
            self.cancel_current = None;
            self.timer_running = false;
        }
        still_current
    }

    fn record_success(&mut self) {
        self.backoff_step = 0;
        self.next_retry_at = None;
    }

    fn record_failure(&mut self, backoff: [std::time::Duration; 4]) {
        self.backoff = backoff;
        let delay = backoff[self.backoff_step.min(backoff.len() - 1)];
        self.backoff_step = self.backoff_step.saturating_add(1);
        self.next_retry_at = Some(tokio::time::Instant::now() + delay);
    }

    /// Cancels any in-flight background pass without wiping backoff (which is
    /// reset by `network_generation` changes or successful QUIC promotion).
    fn cancel_in_flight(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.timer_running = false;
        drop(self.cancel_current.take());
    }

    /// Evicts memory-only LAN candidates from the cached context so a network
    /// change or wake never re-dials stale LAN matches.
    fn evict_lan_candidates(&mut self) {
        if let Some(context) = self.latest_context.as_mut() {
            context.input.lan_candidates.clear();
        }
    }
}

/// Callback invoked when a changed-offer direct retry proves a direct endpoint
/// healthy, allowing [`crate::Redeemer`] to record the winning endpoint in
/// surviving success history.
pub type DirectRetrySuccessHook = Arc<dyn Fn(DirectEndpointKey) + Send + Sync>;

/// Callback invoked when a background direct/WSL/LAN upgrade produces a
/// freshly proven winner, **before** it is installed on `client`.
///
/// The hook validates all Redeemer-level fences (identity epoch, network
/// generation, LAN browse generation/freshness, pairing/client validity, and
/// live allowed-way checks). If every fence still holds, it fences any managed
/// pairing feed locally, installs the upgraded winner on `client`, records
/// direct endpoint success, applies live grants, and notifies
/// `connection_changes`, returning `Some(direct_key)`. If any fence is stale
/// or the way is no longer permitted, it releases the carrier via
/// `winner.carrier.give_up()` without installing it, without fencing the live
/// feed, and without bumping `connection_changes`, returning `None`.
pub type ConnectionUpgradedHook = Arc<
    dyn Fn(&Arc<PairingHttpClient>, StagedDialWinner) -> Option<Option<DirectEndpointKey>>
        + Send
        + Sync,
>;

/// Parameters for one coalesced changed-offer / LAN direct retry pass.
pub struct ChangedOfferRetryRequest {
    pub dial_input: StagedDialInput,
    pub relayed: Vec<Way>,
    pub protocol: PairingProtocol,
    pub resolver: Arc<dyn HostResolver>,
    pub limits: DirectDialLimits,
    pub on_success: Option<DirectRetrySuccessHook>,
    pub on_upgraded: Option<ConnectionUpgradedHook>,
}

/// Coalescing state for bounded active direct retries triggered by changed
/// `PairingUpdate` offers while actively using a Relay.
#[derive(Default)]
pub struct ChangedOfferRetry {
    /// Whether a changed-offer direct retry worker task is currently running.
    pub trying: bool,
    /// Monotonic generation bumped on every new offer or cancellation so an
    /// in-flight pass is superseded immediately and cannot install a stale or
    /// suspended carrier.
    pub generation: u64,
    /// Cancellation channel for the currently running pass; dropped immediately
    /// on supersession or listener `Closed`.
    pub cancel_current: Option<watch::Sender<()>>,
    /// Latest changed direct-way offer queued while a retry pass is already in
    /// flight, coalescing rapid updates into at most one follow-up pass.
    pub pending_offer: Option<ChangedOfferRetryRequest>,
}

impl PairingHttpClient {
    /// What carries one request to the Serving Server by one of `ways`, which
    /// are in the order each kind of way is dialled in: a direct way's
    /// connection standing, where one is; or else a Relay way's, at once,
    /// the direct ways tried again meanwhile in the background so the next
    /// request finds one standing where a direct way answers again; and
    /// otherwise a new dial.
    ///
    /// A new dial tries the direct ways first, one after another, and starts
    /// the Relay ways beside them, one after another, once the head start
    /// has passed with no direct way answering — or as soon as every direct
    /// way has failed. A way answers once the pinned-key TLS over a
    /// connection it gave is done, the Serving Server having proven its
    /// pinned key, and HTTP/2 is under way over it. A way presenting another
    /// key never answers. Whichever answers first carries the request, and
    /// the others are let go: a connection being made, or made, for nothing
    /// else is given up — a direct dial dropped, a join given up unasked or
    /// let go. What a connection already carries stays on it.
    ///
    /// Ways `asked` has seen fail are not dialled again, and each that fails
    /// now is noted there. `None` once every way has failed.
    pub async fn carrier(&self, ways: &[Way], asked: &mut Asked) -> Option<(Way, Carrier)> {
        let untried = |kind: &dyn Fn(&Way) -> bool| {
            ways.iter()
                .filter(|way| kind(way) && !asked.failed.contains(way))
                .cloned()
                .collect::<Vec<_>>()
        };
        let direct = untried(&|way| {
            matches!(way, Way::Direct(_) | Way::Wsl { .. }) && self.dialer.dials(way)
        });
        let relayed = untried(&|way| matches!(way, Way::Relay(_)));
        for way in &direct {
            if let Some(standing) = self.over(way).standing() {
                self.track_carrier(&standing);
                return Some((way.clone(), standing));
            }
        }
        if let Some((addr, standing)) = self.standing_hostname_direct() {
            let way = Way::Direct(addr);
            if !asked.failed.contains(&way) {
                self.track_carrier(&standing);
                return Some((way, standing));
            }
        }
        if let Some((key, standing)) = self.standing_lan_direct() {
            let way = Way::Direct(key.tcp_socket_addr());
            if !asked.failed.contains(&way) {
                self.track_carrier(&standing);
                return Some((way, standing));
            }
        }
        for way in &relayed {
            if let Some(standing) = self.over(way).standing() {
                self.track_carrier(&standing);
                self.retry_direct(&direct);
                return Some((way.clone(), standing));
            }
        }
        if asked.failed.is_empty() {
            let (id, outcome, waiting) = self.coalesced_remote_dial(ways, &direct, &relayed);
            let _guard = WaitingOnRemoteDial {
                in_flight: Arc::clone(&self.in_flight_dial),
                id,
                waiting: Some(waiting),
            };
            let result = outcome.await;
            asked.failed.extend(result.failed);
            asked.failures.merge(&result.failures);
            if let Some((_, ref carrier)) = result.winner {
                self.track_carrier(carrier);
            }
            return result.winner;
        }
        let (mut direct_failed, mut relayed_failed) = (Vec::new(), Vec::new());
        let dialling = async {
            for way in &direct {
                match self.over(way).carrier().await {
                    Ok(carrier) => {
                        self.track_carrier(&carrier);
                        return Some((way.clone(), carrier));
                    }
                    Err(failure) => direct_failed.push((way.clone(), failure.kind)),
                }
            }
            None
        };
        let joining = async {
            for way in &relayed {
                match self.over(way).carrier().await {
                    Ok(carrier) => {
                        self.track_carrier(&carrier);
                        return Some((way.clone(), carrier));
                    }
                    Err(failure) => relayed_failed.push((way.clone(), failure.kind)),
                }
            }
            None
        };
        let carrier = race(dialling, joining, self.dialer.direct_head_start).await;
        for (way, kind) in direct_failed.into_iter().chain(relayed_failed) {
            asked.failures.record(&way, &kind);
            asked.failed.push(way);
        }
        carrier
    }

    /// Joins an already-running remote-wide way-race dial for `ways`, or starts
    /// one preserving the direct/WSL head start racing relay ways.
    fn coalesced_remote_dial(
        &self,
        ways: &[Way],
        direct: &[Way],
        relayed: &[Way],
    ) -> (
        u64,
        Shared<BoxFuture<'static, RemoteDialOutcome>>,
        Arc<watch::Sender<()>>,
    ) {
        let mut current = self
            .in_flight_dial
            .lock()
            .expect("in-flight remote dial lock is not poisoned");
        current.retain(|flight| {
            if flight.waiting.strong_count() == 0 {
                flight.abort.abort();
                false
            } else {
                true
            }
        });
        if let Some((id, outcome, waiting)) = current.iter().find_map(|flight| {
            (flight.ways == ways)
                .then(|| {
                    flight
                        .waiting
                        .upgrade()
                        .map(|w| (flight.id, flight.outcome.clone(), w))
                })
                .flatten()
        }) {
            self.remote_dials_coalesced.fetch_add(1, Ordering::AcqRel);
            return (id, outcome, waiting);
        }
        let id = self.remote_dials_started.fetch_add(1, Ordering::AcqRel) + 1;
        let direct_conns: Vec<(Way, Arc<SharedConnection>)> = direct
            .iter()
            .map(|way| (way.clone(), self.over(way)))
            .collect();
        let relayed_conns: Vec<(Way, Arc<SharedConnection>)> = relayed
            .iter()
            .map(|way| (way.clone(), self.over(way)))
            .collect();
        let head_start = self.dialer.direct_head_start;
        let waiting = Arc::new(watch::Sender::new(()));
        let mut interest = waiting.subscribe();
        let in_flight = Arc::clone(&self.in_flight_dial);
        let task = tokio::spawn(async move {
            let mut direct_failed = Vec::new();
            let mut relayed_failed = Vec::new();
            let racing = async {
                let dialling = async {
                    for (way, conn) in &direct_conns {
                        match conn.carrier().await {
                            Ok(carrier) => return Some((way.clone(), carrier)),
                            Err(failure) => direct_failed.push((way.clone(), failure.kind)),
                        }
                    }
                    None
                };
                let joining = async {
                    for (way, conn) in &relayed_conns {
                        match conn.carrier().await {
                            Ok(carrier) => return Some((way.clone(), carrier)),
                            Err(failure) => relayed_failed.push((way.clone(), failure.kind)),
                        }
                    }
                    None
                };
                race(dialling, joining, head_start).await
            };
            let winner = tokio::select! {
                biased;
                () = async { while interest.changed().await.is_ok() {} } => None,
                winner = racing => winner,
            };
            let mut failed = Vec::new();
            let mut failures = AttemptFailures::default();
            for (way, kind) in direct_failed.into_iter().chain(relayed_failed) {
                failures.record(&way, &kind);
                failed.push(way);
            }
            {
                let mut slot = in_flight
                    .lock()
                    .expect("in-flight remote dial lock is not poisoned");
                slot.retain(|flight| flight.id != id);
            }
            RemoteDialOutcome {
                winner,
                failed,
                failures,
            }
        });
        let abort = task.abort_handle();
        let outcome: Shared<BoxFuture<'static, RemoteDialOutcome>> =
            async move { task.await.unwrap_or_default() }
                .boxed()
                .shared();
        current.push(InFlightRemoteDial {
            id,
            ways: ways.to_vec(),
            outcome: outcome.clone(),
            waiting: Arc::downgrade(&waiting),
            abort,
        });
        (id, outcome, waiting)
    }

    /// Abandons any currently in-flight coalesced remote dials (e.g. during an
    /// explicit foreground/network check).
    pub fn abandon_in_flight_dial(&self) {
        let mut current = self
            .in_flight_dial
            .lock()
            .expect("in-flight remote dial lock is not poisoned");
        for flight in current.drain(..) {
            flight.abort.abort();
        }
        drop(current);
        let mut staged = self
            .in_flight_staged_dial
            .lock()
            .expect("in-flight staged dial lock is not poisoned");
        for flight in staged.drain(..) {
            flight.abort.abort();
        }
    }

    /// Checks any currently in-flight coalesced staged dials within `deadline`,
    /// mirroring [`Connection::check`]: one that finishes with a winner within
    /// `deadline` reports [`CheckedConnection::Answered`], while one still
    /// hanging at `deadline` is removed, aborted, and reported as
    /// [`CheckedConnection::Abandoned`].
    pub async fn check_in_flight_staged_dials(
        &self,
        deadline: tokio::time::Duration,
    ) -> Vec<CheckedConnection> {
        let flights: Vec<(u64, Shared<BoxFuture<'static, StagedDialOutcome>>)> = {
            let mut staged = self
                .in_flight_staged_dial
                .lock()
                .expect("in-flight staged dial lock is not poisoned");
            staged.retain(|flight| {
                if flight.waiting.strong_count() == 0 {
                    flight.abort.abort();
                    false
                } else {
                    true
                }
            });
            staged
                .iter()
                .map(|flight| (flight.id, flight.outcome.clone()))
                .collect()
        };
        let checks = flights.into_iter().map(|(id, outcome)| async move {
            match tokio::time::timeout(deadline, outcome).await {
                Ok(result) if result.winner.is_some() => CheckedConnection::Answered,
                Ok(_) => CheckedConnection::NoneStanding,
                Err(_) => {
                    let mut staged = self
                        .in_flight_staged_dial
                        .lock()
                        .expect("in-flight staged dial lock is not poisoned");
                    let mut removed = false;
                    staged.retain(|flight| {
                        if flight.id == id {
                            flight.abort.abort();
                            removed = true;
                            false
                        } else {
                            true
                        }
                    });
                    if removed {
                        CheckedConnection::Abandoned
                    } else {
                        CheckedConnection::NoneStanding
                    }
                }
            }
        });
        futures_util::future::join_all(checks).await
    }

    /// Selects a standing carrier or runs the shared staged direct/LAN/WSL/Relay
    /// scheduler for `input`, returning `(winning_way, persistent_direct_key, carrier)`.
    ///
    /// When `require_health` is `true` and `self.health_protocol` is `Some`,
    /// any freshly dialed connection MUST pass compatible authenticated
    /// `GET /health` on that exact connection before being installed or
    /// returned. When `require_health` is `false` (used by `GET /health`
    /// probes themselves), a freshly dialed carrier is returned without
    /// installing it as standing until the caller verifies the health answer.
    ///
    /// Ephemeral LAN matches, WSL ways, and Relays always return `direct_key = None`
    /// so they are never persisted into `answered_direct`.
    pub async fn carrier_staged(
        self: &Arc<Self>,
        input: &StagedDialInput,
        resolver: &Arc<dyn HostResolver>,
        limits: DirectDialLimits,
        asked: &mut Asked,
        require_health: bool,
        on_upgraded: Option<&ConnectionUpgradedHook>,
    ) -> std::result::Result<
        Option<(
            Way,
            Option<DirectEndpointKey>,
            Carrier,
            Option<StagedDialWinner>,
        )>,
        CarrierHealthRejection,
    > {
        // 1. Standing WSL connection.
        for &port in &input.wsl_ports {
            let way = Way::Wsl { port };
            if !asked.failed.contains(&way)
                && self.dialer.dials(&way)
                && let Some(standing) = self.over(&way).standing()
            {
                self.track_carrier(&standing);
                self.note_active_work_carrier(standing.kind());
                return Ok(Some((way, None, standing, None)));
            }
        }

        let ensure_tcp_quic_upgrade = |kind: CarrierKind| {
            if kind == CarrierKind::Http2Tcp {
                self.ensure_direct_quic_upgrade_timer(DirectQuicUpgradeContext {
                    input: input.clone(),
                    resolver: Arc::clone(resolver),
                    limits,
                    on_upgraded: on_upgraded.cloned(),
                });
            }
        };

        // 2. Standing saved direct IP connection (recent successes first).
        for direct in input
            .recent_direct
            .iter()
            .chain(input.unproven_direct.iter())
        {
            if let StagedDirectWay::Ip(ip) = direct {
                let way = Way::Direct(ip.tcp_socket_addr());
                if !asked.failed.contains(&way)
                    && self.dialer.dials(&way)
                    && let Some(standing) = self.over(&way).standing()
                {
                    self.track_carrier(&standing);
                    self.note_active_work_carrier(standing.kind());
                    ensure_tcp_quic_upgrade(standing.kind());
                    return Ok(Some((way, Some(ip.direct_key()), standing, None)));
                }
            }
        }

        // 3. Standing ephemeral hostname connection (only while that hostname
        //    is still present in this dial input).
        if let Some((host_key, _resolved_addr, standing)) = self.standing_hostname_direct_with_key()
        {
            let still_offered = input
                .recent_direct
                .iter()
                .chain(input.unproven_direct.iter())
                .any(
                    |direct| matches!(direct, StagedDirectWay::Hostname(h) if h.key() == host_key),
                );
            if still_offered {
                let way = Way::Hostname {
                    host: host_key.canonical_ascii.clone(),
                    port: host_key.ports.tcp.get(),
                };
                if !asked.failed.contains(&way) {
                    self.track_carrier(&standing);
                    self.note_active_work_carrier(standing.kind());
                    ensure_tcp_quic_upgrade(standing.kind());
                    return Ok(Some((
                        way,
                        Some(DirectEndpointKey::Hostname(host_key)),
                        standing,
                        None,
                    )));
                }
            }
        }

        // 4. Standing ephemeral interface-confined LAN connection.
        if let Some((lan_key, standing)) = self.standing_lan_direct() {
            let way = Way::Direct(lan_key.tcp_socket_addr());
            if !asked.failed.contains(&way) {
                self.track_carrier(&standing);
                self.note_active_work_carrier(standing.kind());
                ensure_tcp_quic_upgrade(standing.kind());
                return Ok(Some((way, None, standing, None)));
            }
        }

        // 5. Standing Relay connection (triggering periodic background direct
        //    retry when any direct/WSL/LAN candidates are available).
        let filtered = filter_staged_input_for_asked(input, &asked.failed);
        for relay in &filtered.relays {
            let way = Way::Relay(relay.clone());
            if (filtered.allow_unchosen_relays || self.dialer.dials(&way))
                && let Some(standing) = self.over(&way).standing()
            {
                self.track_carrier(&standing);
                self.note_active_work_carrier(standing.kind());
                self.retry_direct_staged(&filtered, resolver, limits, on_upgraded.cloned());
                return Ok(Some((way, None, standing, None)));
            }
        }

        if !has_any_staged_way(&filtered) {
            return Ok(None);
        }

        let verify_health = require_health.then_some(self.health_protocol).flatten();

        let result = if asked.failed.is_empty() {
            let (id, outcome, waiting) = self.coalesced_staged_dial(
                &filtered,
                resolver,
                limits,
                verify_health,
                on_upgraded.cloned(),
            );
            let _guard = WaitingOnStagedDial {
                in_flight: Arc::clone(&self.in_flight_staged_dial),
                id,
                waiting: Some(waiting),
            };
            outcome.await
        } else {
            let permits = self.direct_attempt_permits(limits.max_concurrent_direct_attempts);
            let (outcome, pending_upgrade) = dial_and_verify_staged_with_upgrade(
                filtered.clone(),
                self.tls.clone(),
                self.dialer.clone(),
                Arc::clone(resolver),
                limits,
                Wanted(self.interest.subscribe()),
                Some(permits),
                verify_health,
                &self.observations,
            )
            .await;
            if let Some(pending) = pending_upgrade {
                self.spawn_bounded_late_upgrade(
                    pending,
                    verify_health,
                    on_upgraded.cloned(),
                    limits.quic_upgrade_backoff,
                );
            }
            outcome
        };

        asked.failures.merge(&result.failures);
        if let Some(rejection) = result.health_rejection {
            return Err(rejection);
        }
        let Some(winner) = result.winner else {
            return Ok(None);
        };
        let winner_kind = winner.carrier.kind();
        let winner_path = winner_kind.to_serving_path_kind();
        if winner_kind == CarrierKind::Http2Tcp {
            self.arm_direct_quic_upgrade_after_tcp(limits.quic_upgrade_backoff);
        }
        let outcome = if require_health || self.health_protocol.is_none() {
            let (way, direct_key, carrier) = self.install_staged_winner(winner);
            ensure_tcp_quic_upgrade(winner_kind);
            (way, direct_key, carrier, None)
        } else {
            let (way, direct_key) = staged_winner_identity(&winner);
            let carrier = winner.carrier.clone();
            self.track_carrier(&carrier);
            self.note_active_work_carrier(carrier.kind());
            (way, direct_key, carrier, Some(winner))
        };
        let winner_id = outcome.2.observation.connection_id();
        if result.udp_suppressed {
            self.record_event(
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::UdpSuppressed,
                )
                .with_connection_id(winner_id)
                .with_path(Some(winner_path))
                .with_reason(shaman_protocol::RemoteDiagnosticReason::UdpDidNotAnswer),
            );
        } else if result.udp_fallback {
            self.record_event(
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::Fallback,
                )
                .with_connection_id(winner_id)
                .with_path(Some(winner_path))
                .with_reason(shaman_protocol::RemoteDiagnosticReason::UdpDidNotAnswer),
            );
        }
        Ok(Some(outcome))
    }

    pub fn install_staged_winner(
        &self,
        winner: StagedDialWinner,
    ) -> (Way, Option<DirectEndpointKey>, Carrier) {
        self.track_carrier(&winner.carrier);
        let installed = self.install_if_vacant(winner);
        self.carrier_installed.send_replace(());
        installed
    }

    fn install_if_vacant(
        &self,
        winner: StagedDialWinner,
    ) -> (Way, Option<DirectEndpointKey>, Carrier) {
        self.note_active_work_carrier(winner.carrier.kind());
        if let Some(lan_key) = winner.lan_candidate {
            let way = Way::Direct(lan_key.tcp_socket_addr());
            let mut slot = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned");
            let already_live = slot
                .as_ref()
                .is_some_and(|(_, existing)| !existing.is_closed());
            if !already_live {
                *slot = Some((lan_key, winner.carrier.clone()));
            }
            return (way, None, winner.carrier);
        }
        match winner.way {
            StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                let way = Way::Direct(ip.tcp_socket_addr());
                let shared = self.over(&way);
                if shared.standing().is_none() {
                    shared.install_standing(winner.carrier.clone());
                }
                (way, Some(ip.direct_key()), winner.carrier)
            }
            StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
                let key = host.key();
                let way = Way::Hostname {
                    host: key.canonical_ascii.clone(),
                    port: key.ports.tcp.get(),
                };
                if let Some(resolved_addr) = winner.resolved_address {
                    let mut slot = self
                        .standing_direct_hostname
                        .lock()
                        .expect("standing hostname direct lock is not poisoned");
                    let already_live = slot
                        .as_ref()
                        .is_some_and(|(_, _, existing)| !existing.is_closed());
                    if !already_live {
                        *slot = Some((key, resolved_addr, winner.carrier.clone()));
                    }
                }
                (way, Some(host.direct_key()), winner.carrier)
            }
            StagedWay::Wsl { port } => {
                let way = Way::Wsl { port };
                let shared = self.over(&way);
                if shared.standing().is_none() {
                    shared.install_standing(winner.carrier.clone());
                }
                (way, None, winner.carrier)
            }
            StagedWay::Relay(relay) => {
                let way = Way::Relay(relay);
                let shared = self.over(&way);
                if shared.standing().is_none() {
                    shared.install_standing(winner.carrier.clone());
                }
                (way, None, winner.carrier)
            }
        }
    }

    fn coalesced_staged_dial(
        self: &Arc<Self>,
        input: &StagedDialInput,
        resolver: &Arc<dyn HostResolver>,
        limits: DirectDialLimits,
        verify_health: Option<PairingProtocol>,
        on_upgraded: Option<ConnectionUpgradedHook>,
    ) -> (
        u64,
        Shared<BoxFuture<'static, StagedDialOutcome>>,
        Arc<watch::Sender<()>>,
    ) {
        let key = StagedDialKey::from_input(input, verify_health);
        let mut current = self
            .in_flight_staged_dial
            .lock()
            .expect("in-flight staged dial lock is not poisoned");
        current.retain(|flight| {
            if flight.waiting.strong_count() == 0 {
                flight.abort.abort();
                false
            } else {
                true
            }
        });
        if let Some((id, outcome, waiting)) = current.iter().find_map(|flight| {
            (flight.key == key)
                .then(|| {
                    flight
                        .waiting
                        .upgrade()
                        .map(|w| (flight.id, flight.outcome.clone(), w))
                })
                .flatten()
        }) {
            self.remote_dials_coalesced.fetch_add(1, Ordering::AcqRel);
            return (id, outcome, waiting);
        }
        let id = self.remote_dials_started.fetch_add(1, Ordering::AcqRel) + 1;
        let dial_input = input.clone();
        let tls = self.tls.clone();
        let dialer = self.dialer.clone();
        let observations = Arc::clone(&self.observations);
        let resolver = Arc::clone(resolver);
        let permits = self.direct_attempt_permits(limits.max_concurrent_direct_attempts);
        let waiting = Arc::new(watch::Sender::new(()));
        let interest = waiting.subscribe();
        let in_flight = Arc::clone(&self.in_flight_staged_dial);
        let weak_client = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let (outcome, pending_upgrade) = dial_and_verify_staged_with_upgrade(
                dial_input,
                tls,
                dialer,
                resolver,
                limits,
                Wanted(interest),
                Some(permits),
                verify_health,
                &observations,
            )
            .await;
            if let Some(pending) = pending_upgrade {
                if let Some(client) = weak_client.upgrade() {
                    client.spawn_bounded_late_upgrade(
                        pending,
                        verify_health,
                        on_upgraded,
                        limits.quic_upgrade_backoff,
                    );
                } else {
                    drop(pending);
                }
            }
            {
                let mut slot = in_flight
                    .lock()
                    .expect("in-flight staged dial lock is not poisoned");
                slot.retain(|flight| flight.id != id);
            }
            outcome
        });
        let abort = task.abort_handle();
        let outcome: Shared<BoxFuture<'static, StagedDialOutcome>> =
            async move { task.await.unwrap_or_default() }
                .boxed()
                .shared();
        current.push(InFlightStagedDial {
            id,
            key,
            outcome: outcome.clone(),
            waiting: Arc::downgrade(&waiting),
            abort,
        });
        (id, outcome, waiting)
    }

    /// Runs the single permitted bounded late direct QUIC upgrade after TCP
    /// answered first (Spec #1168, ADR-0121, #1189).
    ///
    /// Guarantees:
    /// - Replaces any prior late-upgrade cancel handle so at most ONE bounded
    ///   late upgrade is ever active for this remote.
    /// - Never duplicates or aborts in-flight TCP requests; installs the proven
    ///   QUIC carrier for future requests via `on_upgraded` /
    ///   `install_upgraded_direct_winner` ONLY after compatible authenticated
    ///   `GET /health` passes on that exact QUIC connection.
    /// - Records a confirmed UDP reachability failure (with working TCP!) ONLY
    ///   when the late QUIC attempt fails with `UdpReachability`, and clears
    ///   suppression immediately on QUIC success.
    fn spawn_bounded_late_upgrade(
        self: &Arc<Self>,
        pending: PendingLateUpgrade,
        verify_health: Option<PairingProtocol>,
        on_upgraded: Option<ConnectionUpgradedHook>,
        quic_upgrade_backoff: [std::time::Duration; 4],
    ) {
        // Never overlap an in-flight bounded late upgrade with a background
        // timer probe in either direction.
        {
            let mut upgrade = self
                .direct_quic_upgrade
                .lock()
                .expect("direct QUIC upgrade lock is not poisoned");
            upgrade.cancel_in_flight();
            upgrade.evict_lan_candidates();
        }
        let (my_late_id, mut cancel_rx) = self.late_upgrade.begin();
        let initial_net_gen = self.dialer.direct_quic.current_network_generation();
        let late_upgrade = Arc::clone(&self.late_upgrade);
        let weak_client = Arc::downgrade(self);
        let suppression = Arc::clone(&self.dialer.direct_quic.suppression);
        let suppression_key = pending.suppression_key;
        let count_failure_against_working_tcp = pending.count_failure_against_working_tcp;
        let health_budget = pending.timeout;
        let mut client_interest = self.interest.subscribe();
        let (combined_cancel_tx, combined_cancel_rx) = watch::channel(());
        tokio::spawn(async move {
            struct ClearInFlight {
                slot: Arc<LateUpgradeSlot>,
                my_id: u64,
            }
            impl Drop for ClearInFlight {
                fn drop(&mut self) {
                    self.slot.finish(self.my_id);
                }
            }
            let _in_flight_guard = ClearInFlight {
                slot: late_upgrade,
                my_id: my_late_id,
            };
            let outcome = tokio::select! {
                biased;
                () = async { while client_interest.changed().await.is_ok() {} } => {
                    drop(combined_cancel_tx);
                    return;
                }
                () = async { while cancel_rx.changed().await.is_ok() {} } => {
                    drop(combined_cancel_tx);
                    return;
                }
                result = pending.finish(combined_cancel_rx) => {
                    drop(combined_cancel_tx);
                    result
                }
            };
            let mut winner = match outcome {
                Ok(winner) => winner,
                Err(err) => {
                    if err.kind.counts_as_udp_reachability_failure()
                        && count_failure_against_working_tcp
                    {
                        let suppressed = suppression
                            .record_udp_reachability_failure_with_working_tcp(suppression_key);
                        if let Some(client) = weak_client.upgrade() {
                            client.record_udp_reachability_fallback(suppressed);
                        }
                    }
                    if let Some(client) = weak_client.upgrade()
                        && client.dialer.direct_quic.current_network_generation() == initial_net_gen
                    {
                        client.arm_direct_quic_upgrade_after_tcp(quic_upgrade_backoff);
                    }
                    return;
                }
            };
            suppression.record_quic_success(suppression_key);
            let health_ok = tokio::select! {
                biased;
                () = async { while client_interest.changed().await.is_ok() {} } => {
                    winner.carrier.give_up();
                    return;
                }
                () = async { while cancel_rx.changed().await.is_ok() {} } => {
                    winner.carrier.give_up();
                    return;
                }
                ok = verify_staged_winner_health(&mut winner, verify_health, health_budget) => ok,
            };
            if !health_ok {
                winner.carrier.give_up();
                if cancel_rx.has_changed().is_ok()
                    && let Some(client) = weak_client.upgrade()
                    && client.dialer.direct_quic.current_network_generation() == initial_net_gen
                {
                    client.arm_direct_quic_upgrade_after_tcp(quic_upgrade_backoff);
                }
                return;
            }
            if cancel_rx.has_changed().is_err() {
                winner.carrier.give_up();
                return;
            }
            let Some(client) = weak_client
                .upgrade()
                .filter(|c| c.needs_direct_quic_upgrade())
            else {
                winner.carrier.give_up();
                return;
            };
            if let Some(cb) = on_upgraded {
                let _ = cb(&client, winner);
            } else {
                let _ = client.install_upgraded_direct_winner(winner);
            }
        });
    }

    fn record_udp_reachability_fallback(&self, suppressed: bool) {
        let kind = if suppressed {
            shaman_protocol::ConnectivityTransitionKind::UdpSuppressed
        } else {
            shaman_protocol::ConnectivityTransitionKind::Fallback
        };
        let tcp_conn_id = self
            .live_carriers()
            .into_iter()
            .find(|c| {
                c.kind().to_serving_path_kind() == shaman_protocol::ServingPathKind::DirectTcp
            })
            .map(|c| c.observation.connection_id());
        let mut event = shaman_protocol::ConnectivityHistoryEvent::outgoing(kind)
            .with_path(Some(shaman_protocol::ServingPathKind::DirectTcp))
            .with_reason(shaman_protocol::RemoteDiagnosticReason::UdpDidNotAnswer);
        if let Some(conn_id) = tcp_conn_id {
            event = event.with_connection_id(conn_id);
        }
        self.record_event(event);
    }

    /// Arms the initial exponential-backoff delay for background direct QUIC
    /// upgrades after a standing direct TCP connection was installed (or after
    /// its bounded late upgrade failed), avoiding an immediate duplicate dial.
    fn arm_direct_quic_upgrade_after_tcp(&self, backoff: [std::time::Duration; 4]) {
        let current_network = self.dialer.direct_quic.current_network_generation();
        self.direct_quic_upgrade
            .lock()
            .expect("direct QUIC upgrade lock is not poisoned")
            .arm_after_tcp_install(current_network, backoff);
    }

    fn arm_direct_quic_upgrade_if_unarmed(&self) {
        let current_network = self.dialer.direct_quic.current_network_generation();
        self.direct_quic_upgrade
            .lock()
            .expect("direct QUIC upgrade lock is not poisoned")
            .arm_if_unarmed(current_network);
    }

    /// Returns `true` when direct TCP is standing and no higher-preference
    /// transport (WSL or direct QUIC) is already standing alongside it.
    fn needs_direct_quic_upgrade(&self) -> bool {
        let live = self.live_carriers();
        let has_tcp = live.iter().any(|c| c.kind() == CarrierKind::Http2Tcp);
        let has_better = live.iter().any(|c| {
            matches!(
                c.kind(),
                CarrierKind::Http2Wsl | CarrierKind::Http3DirectQuic
            )
        });
        has_tcp && !has_better
    }

    /// Returns the IP of the currently standing direct TCP carrier (if any),
    /// queried live so UDP reachability attribution never blames a stale IP.
    fn standing_direct_tcp_ip(&self) -> Option<std::net::IpAddr> {
        if let Some((_, addr, carrier)) = self.standing_hostname_direct_with_key()
            && carrier.kind() == CarrierKind::Http2Tcp
        {
            return Some(addr.ip());
        }
        if let Some((lan_key, carrier)) = self.standing_lan_direct()
            && carrier.kind() == CarrierKind::Http2Tcp
        {
            return Some(lan_key.tcp_socket_addr().ip());
        }
        let connections: Vec<(Way, Carrier)> = self
            .over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .iter()
            .filter_map(|(way, shared)| shared.peek_standing().map(|c| (way.clone(), c)))
            .collect();
        connections
            .into_iter()
            .find_map(|(way, carrier)| match way {
                Way::Direct(addr) if carrier.kind() == CarrierKind::Http2Tcp => Some(addr.ip()),
                _ => None,
            })
    }

    /// Updates the latest direct QUIC upgrade context and ensures the
    /// timer-driven, exponentially backed-off background QUIC-only upgrade
    /// loop is running while a standing direct TCP connection (`Http2Tcp`)
    /// carries work.
    pub(crate) fn ensure_direct_quic_upgrade_timer(
        self: &Arc<Self>,
        context: DirectQuicUpgradeContext,
    ) {
        let has_quic = has_any_quic_staged_way(&context.input);
        let current_network = self.dialer.direct_quic.current_network_generation();
        let can_start = self.speculative_upgrades_allowed()
            && self.demand_allows_upgrades.load(Ordering::Acquire)
            && self.dialer.direct_quic.dialer().is_some()
            && has_quic
            && self.needs_direct_quic_upgrade();
        // Always record the latest context (even when speculative upgrades are
        // temporarily paused) so resuming on foreground / Low Data Mode exit
        // can start the timer immediately without a new `carrier_staged` call.
        let maybe_timer = {
            let mut guard = self
                .direct_quic_upgrade
                .lock()
                .expect("direct QUIC upgrade lock is not poisoned");
            guard.store_context(context);
            if !has_quic {
                guard.cancel_in_flight();
                None
            } else {
                can_start
                    .then(|| guard.try_begin_timer(current_network))
                    .flatten()
            }
        };
        if let Some((pass_gen, cancel_rx)) = maybe_timer {
            self.spawn_direct_quic_upgrade_timer(pass_gen, cancel_rx);
        }
    }

    fn spawn_direct_quic_upgrade_timer(
        self: &Arc<Self>,
        pass_gen: u64,
        mut cancel_rx: watch::Receiver<()>,
    ) {
        let weak_client = Arc::downgrade(self);
        let upgrade_state = Arc::clone(&self.direct_quic_upgrade);
        let tls = self.tls.clone();
        let dialer = self.dialer.clone();
        let health_protocol = self.health_protocol;
        let mut interest = self.interest.subscribe();
        let mut carrier_installed = self.carrier_installed.subscribe();
        tokio::spawn(async move {
            struct FinishPass {
                state: Arc<StdMutex<DirectQuicUpgrade>>,
                pass_gen: u64,
            }
            impl Drop for FinishPass {
                fn drop(&mut self) {
                    let _ = self
                        .state
                        .lock()
                        .expect("direct QUIC upgrade lock is not poisoned")
                        .finish_pass(self.pass_gen);
                }
            }
            let _finish_guard = FinishPass {
                state: Arc::clone(&upgrade_state),
                pass_gen,
            };

            enum BgOutcome {
                Cancelled,
                Winner(Box<StagedDialWinner>),
                Failed(Vec<crate::UdpSuppressionKey>),
            }

            loop {
                let Some(client) = weak_client.upgrade() else {
                    break;
                };
                if !client.speculative_upgrades_allowed()
                    || !client.demand_allows_upgrades.load(Ordering::Acquire)
                    || !client.needs_direct_quic_upgrade()
                {
                    break;
                }

                // Never overlap with an in-flight bounded PendingLateUpgrade;
                // wait for it to settle and then re-evaluate standing state.
                if client.late_upgrade.is_in_flight() {
                    let late_upgrade = Arc::clone(&client.late_upgrade);
                    let notified = late_upgrade.notified();
                    if late_upgrade.is_in_flight() {
                        drop(client);
                        tokio::select! {
                            biased;
                            () = async { while interest.changed().await.is_ok() {} } => break,
                            () = async { while cancel_rx.changed().await.is_ok() {} } => break,
                            () = notified => continue,
                        }
                    }
                    continue;
                }

                let net_gen = dialer.direct_quic.current_network_generation();
                let (action, context) = {
                    let mut guard = upgrade_state
                        .lock()
                        .expect("direct QUIC upgrade lock is not poisoned");
                    (
                        guard.next_retry_action(pass_gen, net_gen),
                        guard.latest_context(),
                    )
                };
                match action {
                    NextRetryAction::StalePass => break,
                    NextRetryAction::WaitUntil(deadline) => {
                        drop(client);
                        tokio::select! {
                            biased;
                            () = async { while interest.changed().await.is_ok() {} } => break,
                            () = async { while cancel_rx.changed().await.is_ok() {} } => break,
                            changed = carrier_installed.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                                continue;
                            }
                            () = tokio::time::sleep_until(deadline) => continue,
                        }
                    }
                    NextRetryAction::ProbeNow => {}
                }

                let Some(context) = context else {
                    break;
                };
                if !has_any_quic_staged_way(&context.input) {
                    break;
                }
                let permits =
                    client.direct_attempt_permits(context.limits.max_concurrent_direct_attempts);
                drop(client);

                let (pass_wanted_tx, pass_wanted_rx) = watch::channel(());
                let total_deadline = tokio::time::Instant::now() + dialer.handshake_timeout;
                let dial_and_verify = async {
                    let Ok((dialed, failed_udp_keys)) = tokio::time::timeout(
                        dialer.handshake_timeout,
                        dial_direct_quic_only_with_permits(
                            context.input,
                            tls.clone(),
                            dialer.clone(),
                            context.resolver,
                            context.limits,
                            Wanted(pass_wanted_rx),
                            Some(permits),
                        ),
                    )
                    .await
                    else {
                        return BgOutcome::Failed(Vec::new());
                    };
                    match dialed {
                        Ok(mut winner) => {
                            let health_budget = total_deadline
                                .saturating_duration_since(tokio::time::Instant::now());
                            if verify_staged_winner_health(
                                &mut winner,
                                health_protocol,
                                health_budget,
                            )
                            .await
                            {
                                BgOutcome::Winner(Box::new(winner))
                            } else {
                                winner.carrier.give_up();
                                BgOutcome::Failed(failed_udp_keys)
                            }
                        }
                        Err(_) => BgOutcome::Failed(failed_udp_keys),
                    }
                };
                let outcome = tokio::select! {
                    biased;
                    () = async { while interest.changed().await.is_ok() {} } => {
                        drop(pass_wanted_tx);
                        BgOutcome::Cancelled
                    }
                    () = async { while cancel_rx.changed().await.is_ok() {} } => {
                        drop(pass_wanted_tx);
                        BgOutcome::Cancelled
                    }
                    outcome = dial_and_verify => {
                        drop(pass_wanted_tx);
                        outcome
                    }
                };

                match outcome {
                    BgOutcome::Winner(winner) => {
                        let (still_current, latest_hook) = {
                            let guard = upgrade_state
                                .lock()
                                .expect("direct QUIC upgrade lock is not poisoned");
                            (
                                guard.is_current(pass_gen),
                                guard
                                    .latest_context()
                                    .and_then(|ctx| ctx.on_upgraded)
                                    .or(context.on_upgraded),
                            )
                        };
                        let Some(client) = weak_client
                            .upgrade()
                            .filter(|c| still_current && c.needs_direct_quic_upgrade())
                        else {
                            winner.carrier.give_up();
                            break;
                        };
                        let promoted = if let Some(cb) = latest_hook {
                            cb(&client, *winner).is_some()
                        } else {
                            let _ = client.install_upgraded_direct_winner(*winner);
                            true
                        };
                        let mut guard = upgrade_state
                            .lock()
                            .expect("direct QUIC upgrade lock is not poisoned");
                        if promoted {
                            if guard.is_current(pass_gen) {
                                guard.record_success();
                            }
                            break;
                        }
                        // A stale promotion fence rejected the winner: do NOT
                        // mark success; back off and retry if TCP still stands.
                        if !guard.is_current(pass_gen) {
                            break;
                        }
                        if dialer.direct_quic.current_network_generation() == net_gen {
                            guard.record_failure(context.limits.quic_upgrade_backoff);
                        }
                    }
                    BgOutcome::Failed(failed_udp_keys) => {
                        let still_current = {
                            let mut guard = upgrade_state
                                .lock()
                                .expect("direct QUIC upgrade lock is not poisoned");
                            if !guard.is_current(pass_gen) {
                                false
                            } else {
                                // Only advance backoff if the network did not
                                // change mid-probe (otherwise let the next
                                // loop iteration reset and probe immediately).
                                if dialer.direct_quic.current_network_generation() == net_gen {
                                    guard.record_failure(context.limits.quic_upgrade_backoff);
                                }
                                true
                            }
                        };
                        if !still_current {
                            break;
                        }
                        // Only record UDP reachability failures for the IP
                        // where TCP is currently proven working (preventing
                        // cross-IP false suppression of an unreachable IP).
                        if let Some(client) = weak_client.upgrade()
                            && let Some(standing_tcp_ip) = client.standing_direct_tcp_ip()
                        {
                            let matching_udp_keys: Vec<_> = failed_udp_keys
                                .into_iter()
                                .filter(|key| key.udp_address.ip() == standing_tcp_ip)
                                .collect();
                            let mut suppressed = false;
                            let had_udp_failure = !matching_udp_keys.is_empty();
                            for key in matching_udp_keys {
                                if dialer
                                    .direct_quic
                                    .suppression
                                    .record_udp_reachability_failure_with_working_tcp(key)
                                {
                                    suppressed = true;
                                }
                            }
                            if had_udp_failure {
                                client.record_udp_reachability_fallback(suppressed);
                            }
                        }
                    }
                    BgOutcome::Cancelled => break,
                }
            }
        });
    }

    /// Periodic background direct retry triggered when requests ride a
    /// standing Relay, throttled by `direct_retry_interval` and running through
    /// the shared staged direct scheduler (direct/WSL/LAN only, never relays).
    fn retry_direct_staged(
        self: &Arc<Self>,
        input: &StagedDialInput,
        resolver: &Arc<dyn HostResolver>,
        limits: DirectDialLimits,
        on_upgraded: Option<ConnectionUpgradedHook>,
    ) {
        if !self.speculative_upgrades_allowed() {
            return;
        }
        let mut direct_only = input.clone();
        direct_only.relays.clear();
        if !has_any_staged_way(&direct_only) {
            return;
        }
        let (pass_gen, mut cancel_rx) = {
            // A changed offer is dialling these ways already, and a second
            // connection would only take the place of the one it makes. Held
            // until this pass is claimed, so an offer changing meanwhile finds
            // it to cancel.
            let changed_offer = self
                .changed_offer_retry
                .lock()
                .expect("changed-offer direct retry lock is not poisoned");
            if changed_offer.trying {
                return;
            }
            let mut retry = self
                .direct_retry
                .lock()
                .expect("direct retry lock is not poisoned");
            let now = tokio::time::Instant::now();
            let lately = retry
                .tried
                .is_some_and(|tried| now < tried + self.dialer.direct_retry_interval);
            if retry.trying || lately {
                return;
            }
            retry.generation = retry.generation.wrapping_add(1);
            let (cancel_tx, cancel_rx) = watch::channel(());
            retry.tried = Some(now);
            retry.trying = true;
            retry.cancel_current = Some(cancel_tx);
            (retry.generation, cancel_rx)
        };
        let weak_client = Arc::downgrade(self);
        let retry = Arc::clone(&self.direct_retry);
        let tls = self.tls.clone();
        let dialer = self.dialer.clone();
        let health_protocol = self.health_protocol;
        let observations = Arc::clone(&self.observations);
        let resolver = Arc::clone(resolver);
        let permits = self.direct_attempt_permits(limits.max_concurrent_direct_attempts);
        let mut interest = self.interest.subscribe();
        tokio::spawn(async move {
            let (pass_wanted_tx, pass_wanted_rx) = watch::channel(());
            let winner = tokio::select! {
                biased;
                () = async { while interest.changed().await.is_ok() {} } => {
                    drop(pass_wanted_tx);
                    None
                }
                () = async { while cancel_rx.changed().await.is_ok() {} } => {
                    drop(pass_wanted_tx);
                    None
                }
                winner = async {
                    // One may have come to stand since this was asked for.
                    if weak_client.upgrade()?.has_standing_direct_for_input(&direct_only) {
                        return None;
                    }
                    dial_and_verify_staged(
                        direct_only,
                        tls,
                        dialer,
                        resolver,
                        limits,
                        Wanted(pass_wanted_rx),
                        Some(permits),
                        health_protocol,
                        &observations,
                    )
                    .await
                    .winner
                } => {
                    drop(pass_wanted_tx);
                    winner
                }
            };
            let candidate = {
                let mut guard = retry.lock().expect("direct retry lock is not poisoned");
                let still_current = guard.generation == pass_gen;
                if still_current {
                    guard.cancel_current = None;
                }
                guard.trying = false;
                if let Some(winner) = winner {
                    if still_current && let Some(client) = weak_client.upgrade() {
                        Some((client, winner))
                    } else {
                        winner.carrier.give_up();
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((client, winner)) = candidate {
                if let Some(cb) = on_upgraded {
                    let _ = cb(&client, winner);
                } else {
                    let _ = client.install_upgraded_direct_winner(winner);
                }
            }
        });
    }

    /// Tries the direct ways `direct` again in the background, one after
    /// another, where none was tried within the retry interval and none is
    /// being tried just now: the connection of the first whose pinned-key TLS
    /// is done, with HTTP/2 under way over it, stands for the next request,
    /// which goes directly. A way presenting another key never stands, and
    /// nothing already carried is moved. The tries hold no interest in the
    /// Serving Server of their own, so they end with the last of it.
    pub fn retry_direct(&self, direct: &[Way]) {
        if !self.speculative_upgrades_allowed() {
            return;
        }
        let (pass_gen, mut cancel_rx) = {
            let mut retry = self
                .direct_retry
                .lock()
                .expect("direct retry lock is not poisoned");
            let now = tokio::time::Instant::now();
            let lately = retry
                .tried
                .is_some_and(|tried| now < tried + self.dialer.direct_retry_interval);
            if direct.is_empty() || retry.trying || lately {
                return;
            }
            retry.generation = retry.generation.wrapping_add(1);
            let (cancel_tx, cancel_rx) = watch::channel(());
            retry.tried = Some(now);
            retry.trying = true;
            retry.cancel_current = Some(cancel_tx);
            (retry.generation, cancel_rx)
        };
        let trying = direct.iter().map(|way| self.over(way)).collect::<Vec<_>>();
        let (retry, handshake_timeout) = (self.direct_retry.clone(), self.dialer.handshake_timeout);
        let mut interest = self.interest.subscribe();
        tokio::spawn(async move {
            let tries = async {
                for connection in trying {
                    // Asked for as a request would ask for it, so it stands
                    // as one that has carried something does.
                    let dialled = tokio::time::timeout(handshake_timeout, connection.carrier());
                    if matches!(dialled.await, Ok(Ok(_))) {
                        break;
                    }
                }
            };
            tokio::select! {
                biased;
                () = async { while interest.changed().await.is_ok() {} } => {}
                () = async { while cancel_rx.changed().await.is_ok() {} } => {}
                () = tries => {}
            }
            let mut guard = retry.lock().expect("direct retry lock is not poisoned");
            if guard.generation == pass_gen {
                guard.cancel_current = None;
            }
            guard.trying = false;
        });
    }

    /// Returns a live ephemeral standing direct connection established via
    /// hostname resolution, clearing it if closed.
    pub fn standing_hostname_direct(&self) -> Option<(SocketAddr, Carrier)> {
        self.standing_hostname_direct_with_key()
            .map(|(_, addr, carrier)| (addr, carrier))
    }

    /// Returns a live ephemeral standing direct connection established via
    /// hostname resolution along with its canonical [`HostnameKey`], clearing
    /// it if closed.
    pub fn standing_hostname_direct_with_key(&self) -> Option<(HostnameKey, SocketAddr, Carrier)> {
        let mut slot = self
            .standing_direct_hostname
            .lock()
            .expect("standing hostname direct lock is not poisoned");
        match slot.as_ref() {
            Some((key, addr, carrier)) if !carrier.is_closed() => Some((
                key.clone(),
                *addr,
                Carrier {
                    standing: true,
                    ..carrier.clone()
                },
            )),
            Some(_) => {
                *slot = None;
                None
            }
            None => None,
        }
    }

    /// Returns a live ephemeral standing direct connection established via a
    /// matched interface-confined LAN discovery candidate, clearing it if
    /// closed.
    pub fn standing_lan_direct(&self) -> Option<(DiscoveryCandidateKey, Carrier)> {
        let mut slot = self
            .standing_direct_lan
            .lock()
            .expect("standing LAN direct lock is not poisoned");
        match slot.as_ref() {
            Some((key, carrier)) if !carrier.is_closed() => Some((
                *key,
                Carrier {
                    standing: true,
                    ..carrier.clone()
                },
            )),
            Some(_) => {
                *slot = None;
                None
            }
            None => None,
        }
    }

    /// Returns any currently open standing carrier (LAN, hostname, direct IP,
    /// WSL, or relay) without dialling a new connection or extending any
    /// connection's lifetime (Spec #1276 Phase 3, #1291).
    pub fn any_standing_carrier(&self) -> Option<Carrier> {
        if let Some((_, carrier)) = self.standing_lan_direct() {
            return Some(carrier);
        }
        if let Some((_, carrier)) = self.standing_hostname_direct() {
            return Some(carrier);
        }
        let connections: Vec<Arc<SharedConnection>> = self
            .over_ways
            .lock()
            .expect("over_ways lock is not poisoned")
            .values()
            .cloned()
            .collect();
        connections.into_iter().find_map(|shared| shared.standing())
    }

    /// Installs an already-authenticated ephemeral LAN discovery carrier for
    /// future requests (never persisted to `remotes.json`).
    pub fn install_standing_lan(&self, key: DiscoveryCandidateKey, carrier: Carrier) {
        let is_tcp = carrier.kind() == CarrierKind::Http2Tcp;
        self.track_carrier(&carrier);
        let previous = self
            .standing_direct_lan
            .lock()
            .expect("standing LAN direct lock is not poisoned")
            .replace((key, carrier));
        if let Some((_, old)) = previous {
            old.observation.mark_draining();
        }
        if is_tcp {
            self.arm_direct_quic_upgrade_if_unarmed();
        }
        self.carrier_installed.send_replace(());
    }

    /// Clears the ephemeral standing LAN discovery carrier for future requests
    /// (without interrupting already in-flight requests).
    pub fn clear_standing_lan(&self) {
        let lan = self.standing_direct_lan.lock().unwrap().take();
        if let Some((_, carrier)) = lan {
            self.retire_direct(carrier, None);
        }
    }

    /// Returns the single shared per-remote direct-attempt semaphore for this
    /// client (bounded to `max_concurrent`, default 4).
    pub fn direct_attempt_permits(&self, max_concurrent: usize) -> Arc<tokio::sync::Semaphore> {
        let cap = max_concurrent.max(1);
        let mut guard = self
            .direct_attempt_permits
            .lock()
            .expect("direct attempt permits lock is not poisoned");
        if guard.0 != cap {
            *guard = (cap, Arc::new(tokio::sync::Semaphore::new(cap)));
        }
        Arc::clone(&guard.1)
    }

    /// Clears the ephemeral standing LAN discovery carrier if it belonged to
    /// `interface_index`.
    pub fn clear_standing_lan_for_interface(&self, interface_index: u32) {
        let mut slot = self
            .standing_direct_lan
            .lock()
            .expect("standing LAN direct lock is not poisoned");
        let lan = slot.take_if(|(key, _)| key.interface_index == interface_index);
        drop(slot);
        if let Some((_, carrier)) = lan {
            self.retire_direct(carrier, None);
        }
    }

    /// Checks the ephemeral standing hostname direct connection, if any, within
    /// `deadline`, keeping it if it answers and evicting + giving it up if not.
    pub async fn check_standing_hostname(
        &self,
        request: Request<RequestBody>,
        deadline: tokio::time::Duration,
    ) -> CheckedConnection {
        let Some(carrier) = ({
            let mut slot = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned");
            match slot.as_ref() {
                Some((_, _, carrier)) if !carrier.is_closed() => Some(carrier.clone()),
                Some(_) => {
                    *slot = None;
                    None
                }
                None => None,
            }
        }) else {
            return CheckedConnection::NoneStanding;
        };
        let checked_places = Arc::clone(&carrier.places);
        let to_give_up = carrier.clone();
        if matches!(
            tokio::time::timeout(deadline, carrier.send(request)).await,
            Ok(Ok(_))
        ) {
            return CheckedConnection::Answered;
        }
        {
            let mut slot = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned");
            if slot
                .as_ref()
                .is_some_and(|(_, _, current)| Arc::ptr_eq(&current.places, &checked_places))
            {
                *slot = None;
            }
        }
        to_give_up.give_up();
        CheckedConnection::GivenUp
    }

    /// Checks the ephemeral standing LAN discovery direct connection, if any,
    /// within `deadline`, keeping it if it answers and evicting + giving it up
    /// if not.
    pub async fn check_standing_lan(
        &self,
        request: Request<RequestBody>,
        deadline: tokio::time::Duration,
    ) -> CheckedConnection {
        let Some(carrier) = ({
            let mut slot = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned");
            match slot.as_ref() {
                Some((_, carrier)) if !carrier.is_closed() => Some(carrier.clone()),
                Some(_) => {
                    *slot = None;
                    None
                }
                None => None,
            }
        }) else {
            return CheckedConnection::NoneStanding;
        };
        let checked_places = Arc::clone(&carrier.places);
        let to_give_up = carrier.clone();
        if matches!(
            tokio::time::timeout(deadline, carrier.send(request)).await,
            Ok(Ok(_))
        ) {
            return CheckedConnection::Answered;
        }
        {
            let mut slot = self
                .standing_direct_lan
                .lock()
                .expect("standing LAN direct lock is not poisoned");
            if slot
                .as_ref()
                .is_some_and(|(_, current)| Arc::ptr_eq(&current.places, &checked_places))
            {
                *slot = None;
            }
        }
        to_give_up.give_up();
        CheckedConnection::GivenUp
    }

    /// Drops any ephemeral standing hostname direct connection whose
    /// [`HostnameKey`] is no longer in `active_hostnames` (without interrupting
    /// already in-flight requests).
    pub fn prune_standing_hostname(&self, active_hostnames: &HashSet<HostnameKey>) {
        let mut slot = self
            .standing_direct_hostname
            .lock()
            .expect("standing hostname direct lock is not poisoned");
        if let Some((key, _, _)) = slot.as_ref()
            && !active_hostnames.contains(key)
        {
            *slot = None;
        }
    }

    /// Cancels any in-flight `retry_direct_staged` / `retry_direct` pass so it
    /// cannot install a stale or superseded direct carrier.
    fn cancel_background_direct_retry(&self) {
        let mut retry = self
            .direct_retry
            .lock()
            .expect("direct retry lock is not poisoned");
        retry.generation = retry.generation.wrapping_add(1);
        drop(retry.cancel_current.take());
    }

    fn cancel_changed_offer_retry(&self) {
        let mut retry = self
            .changed_offer_retry
            .lock()
            .expect("changed-offer direct retry lock is not poisoned");
        retry.generation = retry.generation.wrapping_add(1);
        retry.pending_offer = None;
        drop(retry.cancel_current.take());
    }

    /// Immediately cancels any in-flight direct retry pass (both changed-offer
    /// and background `retry_direct_staged`) and clears any queued
    /// `pending_offer` (for example when the Serving listener transitions to
    /// `Closed` or a network change occurs, ensuring stale or suspended ways
    /// are never installed). Optionally clears the ephemeral standing hostname
    /// and LAN connections.
    pub fn cancel_direct_retry(&self, clear_standing_hostname: bool) {
        self.cancel_background_direct_retry();
        {
            let mut upgrade = self
                .direct_quic_upgrade
                .lock()
                .expect("direct QUIC upgrade lock is not poisoned");
            upgrade.cancel_in_flight();
            upgrade.evict_lan_candidates();
        }
        self.late_upgrade.cancel();
        self.cancel_changed_offer_retry();
        if clear_standing_hostname {
            *self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned") = None;
            self.clear_standing_lan();
        }
    }

    /// Whether any direct/WSL way in `direct` currently has a live standing
    /// HTTP/2 connection.
    pub fn has_standing_direct(&self, direct: &[Way]) -> bool {
        direct.iter().any(|way| {
            matches!(way, Way::Direct(_) | Way::Wsl { .. })
                && self.dialer.dials(way)
                && self.over(way).standing().is_some()
        })
    }

    /// Whether any direct candidate in `input` (WSL, recent/unproven saved
    /// direct ways, or ephemeral LAN) currently has a live standing HTTP/2
    /// connection.
    pub fn has_standing_direct_for_input(&self, input: &StagedDialInput) -> bool {
        if self.standing_lan_direct().is_some() {
            return true;
        }
        let standing_host = {
            let mut slot = self
                .standing_direct_hostname
                .lock()
                .expect("standing hostname direct lock is not poisoned");
            match slot.as_ref() {
                Some((key, _, carrier)) if !carrier.is_closed() => Some(key.clone()),
                Some(_) => {
                    *slot = None;
                    None
                }
                None => None,
            }
        };
        if input.wsl_ports.iter().any(|port| {
            let w = Way::Wsl { port: *port };
            self.dialer.dials(&w) && self.over(&w).standing().is_some()
        }) {
            return true;
        }
        input
            .recent_direct
            .iter()
            .chain(input.unproven_direct.iter())
            .any(|way| match way {
                StagedDirectWay::Ip(ip) => {
                    let w = Way::Direct(ip.tcp_socket_addr());
                    self.dialer.dials(&w) && self.over(&w).standing().is_some()
                }
                StagedDirectWay::Hostname(host) => standing_host.as_ref() == Some(&host.key()),
            })
    }

    /// Whether any Relay way in `relayed` currently has a live standing HTTP/2
    /// connection.
    pub fn has_standing_relay(&self, relayed: &[Way]) -> bool {
        relayed
            .iter()
            .any(|way| matches!(way, Way::Relay(_)) && self.over(way).standing().is_some())
    }

    /// Coalesces ONE bounded active direct retry when a `PairingUpdate` changes
    /// direct ways (IPs, hostnames, or WSL) or a fresh LAN candidate arrives
    /// during active Relay use (Spec #1168, ADR-0119, ADR-0120, #507, #1174).
    ///
    /// Guarantees:
    /// - Never probes idle remotes: returns `false` unless a Relay connection
    ///   is currently standing and no direct connection is standing.
    /// - Uses [`dial_staged_input_with_permits`] with [`DirectDialLimits`]
    ///   (sharing this client's per-remote 4-attempt direct concurrency budget,
    ///   250 ms stagger, per-attempt timeout, 2 s DNS lookup, 16 interleaved
    ///   addresses per hostname) under ONE shared total `handshake_timeout`
    ///   budget covering connect + TLS + HTTP/2 + full authenticated
    ///   `GET /health` including response body read.
    /// - Immediately cancels and supersedes any in-flight pass when a newer
    ///   offer arrives (coalescing rapid updates into the single worker loop),
    ///   and cancels cleanly when [`Self::cancel_direct_retry`] is called (e.g.
    ///   on listener `Closed`).
    /// - Holds only a `Weak` reference to `self`, stopping immediately if
    ///   interest in the Remote ends.
    /// - A winning LAN candidate is installed strictly as an ephemeral
    ///   `standing_direct_lan` carrier (never passed to `on_success` and never
    ///   persisted to `remotes.json`).
    pub fn retry_direct_on_changed_offer_with_lan(
        self: &Arc<Self>,
        mut request: ChangedOfferRetryRequest,
    ) -> bool {
        if !self.speculative_upgrades_allowed() {
            self.cancel_direct_retry(false);
            return false;
        }
        let filter_direct = |ways: Vec<StagedDirectWay>| -> Vec<StagedDirectWay> {
            ways.into_iter()
                .filter(|way| match way {
                    StagedDirectWay::Ip(ip) => {
                        self.dialer.dials(&Way::Direct(ip.tcp_socket_addr()))
                    }
                    StagedDirectWay::Hostname(_) => true,
                })
                .collect()
        };
        request
            .dial_input
            .wsl_ports
            .retain(|port| self.dialer.dials(&Way::Wsl { port: *port }));
        request.dial_input.recent_direct = filter_direct(request.dial_input.recent_direct);
        request.dial_input.unproven_direct = filter_direct(request.dial_input.unproven_direct);
        request.dial_input.lan_candidates.retain(|cand| {
            cand.interface_index != 0
                && !cand.interface_name.is_empty()
                && self
                    .dialer
                    .direct_address_policy
                    .is_eligible_socket_addr(cand.tcp_socket_addr())
                && self
                    .dialer
                    .proxies
                    .for_address(cand.tcp_socket_addr())
                    .is_none()
        });
        // Direct upgrade pass dials direct/WSL/LAN only — never relays.
        request.dial_input.relays.clear();

        let has_any_direct = !request.dial_input.wsl_ports.is_empty()
            || !request.dial_input.recent_direct.is_empty()
            || !request.dial_input.lan_candidates.is_empty()
            || !request.dial_input.unproven_direct.is_empty();
        if !has_any_direct
            || self.has_standing_direct_for_input(&request.dial_input)
            || !self.has_standing_relay(&request.relayed)
        {
            if has_any_direct
                && has_any_quic_staged_way(&request.dial_input)
                && self.needs_direct_quic_upgrade()
            {
                // Standing direct TCP: cancel only Relay->Direct retries and
                // refresh the direct QUIC upgrade timer with the latest
                // advertised ways (preserving any in-flight PendingLateUpgrade).
                self.cancel_background_direct_retry();
                self.cancel_changed_offer_retry();
                self.ensure_direct_quic_upgrade_timer(DirectQuicUpgradeContext {
                    input: request.dial_input,
                    resolver: request.resolver,
                    limits: request.limits,
                    on_upgraded: request.on_upgraded,
                });
                return false;
            }
            // Supersede and cancel any older in-flight retry pass (and clear
            // any queued offer) BEFORE returning so a previously mid-dial way
            // (e.g. a hostname that was just withdrawn) can never finish and
            // install itself as standing.
            self.cancel_direct_retry(false);
            return false;
        }
        let req = request;
        let (pass_gen, pass_cancel_rx) = {
            let mut retry = self
                .changed_offer_retry
                .lock()
                .expect("changed-offer direct retry lock is not poisoned");
            retry.generation = retry.generation.wrapping_add(1);
            if retry.trying {
                // Coalesce onto the active worker AND cancel the superseded
                // in-flight pass immediately so the newest offer starts at once.
                retry.pending_offer = Some(req);
                drop(retry.cancel_current.take());
                self.direct_retries_coalesced.fetch_add(1, Ordering::AcqRel);
                return false;
            }
            let (cancel_tx, cancel_rx) = watch::channel(());
            retry.trying = true;
            retry.pending_offer = None;
            retry.cancel_current = Some(cancel_tx);
            (retry.generation, cancel_rx)
        };
        // Supersede any older background `retry_direct_staged` pass so a
        // withdrawn direct way it was dialling cannot race with this offer:
        // only now that this pass is claimed, as none begins from here on.
        self.cancel_background_direct_retry();
        self.direct_retries_started.fetch_add(1, Ordering::AcqRel);

        let weak_client = Arc::downgrade(self);
        let retry_state = Arc::clone(&self.changed_offer_retry);
        let handshake_timeout = self.dialer.handshake_timeout;
        let mut client_interest = self.interest.subscribe();

        tokio::spawn(async move {
            let mut current_req = req;
            let mut current_gen = pass_gen;
            let mut current_cancel = pass_cancel_rx;

            loop {
                let deadline = tokio::time::Instant::now() + handshake_timeout;
                let (pass_wanted_tx, pass_wanted_rx) = watch::channel(());

                // Run the entire pass (dial_staged_input_with_permits +
                // authenticated GET /health + body read) under ONE shared total
                // deadline and cancel immediately on client drop, supersession,
                // or Closed.
                let attempt = async {
                    let client = weak_client.upgrade()?;
                    if client.has_standing_direct_for_input(&current_req.dial_input)
                        || !client.has_standing_relay(&current_req.relayed)
                    {
                        return None;
                    }
                    let tls = client.tls.clone();
                    let dialer = client.dialer.clone();
                    let observations = Arc::clone(&client.observations);
                    let permits = client
                        .direct_attempt_permits(current_req.limits.max_concurrent_direct_attempts);
                    drop(client);

                    dial_and_verify_staged(
                        current_req.dial_input.clone(),
                        tls,
                        dialer,
                        Arc::clone(&current_req.resolver),
                        current_req.limits,
                        Wanted(pass_wanted_rx),
                        Some(permits),
                        Some(current_req.protocol),
                        &observations,
                    )
                    .await
                    .winner
                };

                let pass_result = tokio::select! {
                    biased;
                    () = async { while client_interest.changed().await.is_ok() {} } => {
                        drop(pass_wanted_tx);
                        let mut retry = retry_state
                            .lock()
                            .expect("changed-offer direct retry lock is not poisoned");
                        retry.trying = false;
                        retry.pending_offer = None;
                        retry.cancel_current = None;
                        return;
                    }
                    () = async { while current_cancel.changed().await.is_ok() {} } => {
                        drop(pass_wanted_tx);
                        None
                    }
                    timed = tokio::time::timeout_at(deadline, attempt) => {
                        drop(pass_wanted_tx);
                        timed.ok().flatten()
                    }
                };

                let promotion_candidate = {
                    let retry = retry_state
                        .lock()
                        .expect("changed-offer direct retry lock is not poisoned");
                    let still_current = retry.generation == current_gen;
                    if let Some(winner) = pass_result {
                        if still_current && let Some(client) = weak_client.upgrade() {
                            Some((client, winner))
                        } else {
                            // Superseded or cancelled (e.g. Closed or network
                            // change) before promotion: release the carrier
                            // without installing it.
                            winner.carrier.give_up();
                            None
                        }
                    } else {
                        None
                    }
                };

                let promoted = if let Some((client, winner)) = promotion_candidate {
                    if let Some(hook) = current_req.on_upgraded.as_ref() {
                        match hook(&client, winner) {
                            Some(endpoint_key) => {
                                if let (Some(cb), Some(key)) =
                                    (current_req.on_success.as_ref(), endpoint_key)
                                {
                                    cb(key);
                                }
                                true
                            }
                            None => false,
                        }
                    } else {
                        let (_way, endpoint_key, _) = client.install_upgraded_direct_winner(winner);
                        if let (Some(cb), Some(key)) =
                            (current_req.on_success.as_ref(), endpoint_key)
                        {
                            cb(key);
                        }
                        true
                    }
                } else {
                    false
                };

                let next_pass = {
                    let mut retry = retry_state
                        .lock()
                        .expect("changed-offer direct retry lock is not poisoned");
                    if promoted && retry.generation == current_gen {
                        retry.trying = false;
                        retry.pending_offer = None;
                        retry.cancel_current = None;
                        None
                    } else if let Some(pending) = retry.pending_offer.take() {
                        let (cancel_tx, cancel_rx) = watch::channel(());
                        retry.cancel_current = Some(cancel_tx);
                        Some((pending, retry.generation, cancel_rx))
                    } else {
                        retry.trying = false;
                        retry.cancel_current = None;
                        None
                    }
                };

                match next_pass {
                    Some((pending, next_gen, next_cancel)) => {
                        current_req = pending;
                        current_gen = next_gen;
                        current_cancel = next_cancel;
                    }
                    None => return,
                }
            }
        });
        true
    }

    /// The connection the Serving Server is asked over by `way`.
    pub fn over(&self, way: &Way) -> Arc<SharedConnection> {
        self.over_ways
            .lock()
            .expect("Pairing client lock is not poisoned")
            .entry(way.clone())
            .or_insert_with(|| {
                Arc::new(SharedConnection {
                    connector: self.connector(way),
                    current: StdMutex::default(),
                    made: AtomicU64::default(),
                })
            })
            .clone()
    }

    /// What connects to the Serving Server by `way`, running the pinned-key
    /// PQ mTLS 1.3 over each connection, for as long as anything is asked of it.
    pub fn connector(&self, way: &Way) -> WayConnector {
        WayConnector {
            way: way.clone(),
            tls: self.tls.clone(),
            dialer: self.dialer.clone(),
            interest: self.interest.subscribe(),
        }
    }
}

/// Whichever of `direct` and `relayed` first comes to something, the other
/// let go: `relayed` is started only once `head_start` has passed, or as soon
/// as `direct` has come to nothing; nothing where both do.
pub async fn race<T>(
    direct: impl Future<Output = Option<T>>,
    relayed: impl Future<Output = Option<T>>,
    head_start: tokio::time::Duration,
) -> Option<T> {
    let (mut direct, mut relayed) = (std::pin::pin!(direct), std::pin::pin!(relayed));
    let mut head_start = std::pin::pin!(tokio::time::sleep(head_start));
    let (mut direct_done, mut relayed_begun, mut relayed_done) = (false, false, false);
    loop {
        tokio::select! {
            biased;
            carried = &mut direct, if !direct_done => match carried {
                Some(carried) => return Some(carried),
                None => (direct_done, relayed_begun) = (true, true),
            },
            () = &mut head_start, if !relayed_begun => relayed_begun = true,
            carried = &mut relayed, if relayed_begun && !relayed_done => match carried {
                Some(carried) => return Some(carried),
                None => relayed_done = true,
            },
            else => return None,
        }
    }
}

/// What a Serving Server answers over a Pairing connection.
pub type Answer = hyper::Response<AnswerBody>;

enum AnswerBodyInner {
    Http2(Incoming),
    Custom(BoxAnswerBody),
}

/// The body of what a Serving Server answers, holding the place what was
/// asked took among the streams its connection carries at once until the
/// body is read to its end or let go.
pub struct AnswerBody {
    inner: AnswerBodyInner,
    pub _place: Option<tokio::sync::OwnedSemaphorePermit>,
    pub observation: Option<Arc<CarrierObservation>>,
    pub subscription: Option<SubscriptionGuard>,
}

impl Drop for AnswerBody {
    fn drop(&mut self) {
        if let Some(obs) = self.observation.take() {
            obs.release_body();
        }
    }
}

impl http_body::Body for AnswerBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<Option<std::result::Result<hyper::body::Frame<Bytes>, BoxError>>> {
        let poll = match &mut self.inner {
            AnswerBodyInner::Http2(body) => Pin::new(body)
                .poll_frame(context)
                .map_err(|err| Box::new(err) as BoxError),
            AnswerBodyInner::Custom(body) => body.as_mut().poll_frame(context),
        };
        if matches!(poll, Poll::Ready(Some(Ok(_))))
            && let Some(obs) = &self.observation
        {
            obs.note_primary_response_now();
        }
        poll
    }

    fn is_end_stream(&self) -> bool {
        match &self.inner {
            AnswerBodyInner::Http2(body) => body.is_end_stream(),
            AnswerBodyInner::Custom(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        match &self.inner {
            AnswerBodyInner::Http2(body) => body.size_hint(),
            AnswerBodyInner::Custom(body) => body.size_hint(),
        }
    }
}

static NEXT_OUTGOING_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_OUTGOING_PATH_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_OUTGOING_SUBSCRIPTION_ID: AtomicU64 = AtomicU64::new(1);

/// Passive, process-local observation record for one authenticated outgoing
/// [`Carrier`] from establishment until actual closure (`#1248`, `#1278`).
///
/// Holds NO transport sender or semaphore permit so observing it can never
/// prolong a connection or keep standby alive.
pub struct CarrierObservation {
    connection_id: u64,
    correlation_id: Option<String>,
    base_path_id: u64,
    initial_kind: CarrierKind,
    draining: AtomicBool,
    driver_closed: AtomicBool,
    active_bodies: std::sync::atomic::AtomicUsize,
    subscriptions: StdMutex<Vec<shaman_protocol::BoundSubscription>>,
    last_response_at: StdMutex<Option<std::time::Instant>>,
    invalidated_at: StdMutex<Option<std::time::Instant>>,
    custom: Option<Weak<dyn CustomCarrier>>,
    /// Actual live remote `SocketAddr` observed on an unproxied HTTP/2 socket
    /// (`None` for WSL, proxied, synthetic, or custom carriers; `#1288`).
    remote_addr: Option<SocketAddr>,
    /// Actual live local `IpAddr` observed on an unproxied HTTP/2 socket
    /// (`None` for WSL, proxied, wildcard, synthetic, or custom carriers; `#1289`).
    local_ip: Option<std::net::IpAddr>,
    /// Highest accepted `CustomCarrierPaths` observation sequence and cached
    /// coherent paths, used to reject delayed/out-of-order path updates (`#1279`).
    last_observed: StdMutex<Option<crate::CustomCarrierPaths>>,
    /// Last observed primary `(path_id, kind, this_device_carrier)` so relay
    /// carrier switches (`UDP <-> WebSocket`) or path changes reset the QUIC
    /// loss window and display RTT cleanly (`#1252`, `#1282`).
    last_primary_continuity: StdMutex<
        Option<(
            String,
            shaman_protocol::ServingPathKind,
            Option<shaman_protocol::RelayLegCarrier>,
        )>,
    >,
    on_change: StdMutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    history_observer: StdMutex<Option<ConnectivityObserver>>,
    established_recorded: AtomicBool,
    closure_recorded: AtomicBool,
}

impl CarrierObservation {
    pub fn new_http2(kind: CarrierKind) -> Arc<Self> {
        Self::new_http2_with_metadata(kind, None, None, None)
    }

    pub fn new_http2_with_metadata(
        kind: CarrierKind,
        remote_addr: Option<SocketAddr>,
        local_ip: Option<std::net::IpAddr>,
        correlation_id: Option<String>,
    ) -> Arc<Self> {
        let (remote_addr, local_ip) = if kind == CarrierKind::Http2Wsl {
            (None, None)
        } else {
            (remote_addr, local_ip.filter(|ip| !ip.is_unspecified()))
        };
        Arc::new(Self {
            connection_id: NEXT_OUTGOING_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
            correlation_id,
            base_path_id: NEXT_OUTGOING_PATH_ID.fetch_add(1, Ordering::Relaxed),
            initial_kind: kind,
            draining: AtomicBool::new(false),
            driver_closed: AtomicBool::new(false),
            active_bodies: std::sync::atomic::AtomicUsize::new(0),
            subscriptions: StdMutex::new(Vec::new()),
            last_response_at: StdMutex::new(Some(std::time::Instant::now())),
            invalidated_at: StdMutex::new(None),
            custom: None,
            remote_addr,
            local_ip,
            last_observed: StdMutex::new(None),
            last_primary_continuity: StdMutex::new(None),
            on_change: StdMutex::new(None),
            history_observer: StdMutex::new(None),
            established_recorded: AtomicBool::new(false),
            closure_recorded: AtomicBool::new(false),
        })
    }

    pub fn new_custom(custom: &Arc<dyn CustomCarrier>) -> Arc<Self> {
        let initial_response = custom
            .primary_last_response_at()
            .or_else(|| Some(std::time::Instant::now()));
        Arc::new(Self {
            connection_id: NEXT_OUTGOING_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
            correlation_id: custom.correlation_id(),
            base_path_id: NEXT_OUTGOING_PATH_ID.fetch_add(1, Ordering::Relaxed),
            initial_kind: custom.kind(),
            draining: AtomicBool::new(false),
            driver_closed: AtomicBool::new(false),
            active_bodies: std::sync::atomic::AtomicUsize::new(0),
            subscriptions: StdMutex::new(Vec::new()),
            last_response_at: StdMutex::new(initial_response),
            invalidated_at: StdMutex::new(None),
            custom: Some(Arc::downgrade(custom)),
            remote_addr: None,
            local_ip: None,
            last_observed: StdMutex::new(None),
            last_primary_continuity: StdMutex::new(None),
            on_change: StdMutex::new(None),
            history_observer: StdMutex::new(None),
            established_recorded: AtomicBool::new(false),
            closure_recorded: AtomicBool::new(false),
        })
    }

    /// Returns the actual live remote `SocketAddr` for the current primary
    /// path, or `None` when closed, WSL, proxied, synthetic, or unknown
    /// (`#1288`).
    pub fn primary_remote_addr(&self) -> Option<SocketAddr> {
        if self.is_closed() || self.initial_kind == CarrierKind::Http2Wsl {
            return None;
        }
        if let Some(custom) = self.custom.as_ref().and_then(Weak::upgrade) {
            return custom.primary_remote_addr();
        }
        self.remote_addr
    }

    /// Returns the actual live local `IpAddr` for the current primary path, or
    /// `None` when closed, WSL, proxied, wildcard, synthetic, or unknown
    /// (`#1289`).
    pub fn primary_local_ip(&self) -> Option<std::net::IpAddr> {
        if self.is_closed() || self.initial_kind == CarrierKind::Http2Wsl {
            return None;
        }
        if let Some(custom) = self.custom.as_ref().and_then(Weak::upgrade) {
            return custom.primary_local_ip();
        }
        self.local_ip
    }

    /// Records an actual transport response (HTTP response headers/frame or
    /// transport ACK) at `now`. Never call on probe send or delivery heartbeat.
    pub fn note_primary_response_at(&self, now: std::time::Instant) {
        let mut slot = self
            .last_response_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_none_or(|prev| now >= prev) {
            *slot = Some(now);
        }
    }

    pub fn note_primary_response_now(&self) {
        self.note_primary_response_at(std::time::Instant::now());
    }

    /// Records a wake or roam invalidation timestamp so pre-wake/pre-roam
    /// backup readiness loses ready status until independently confirmed after
    /// `now` (`#1280`).
    pub fn invalidate_evidence_at(&self, now: std::time::Instant) {
        {
            let mut slot = self
                .invalidated_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_none_or(|prev| now >= prev) {
                *slot = Some(now);
            }
        }
        if let Some(custom) = self.custom.as_ref().and_then(Weak::upgrade) {
            custom.reset_measurements();
        }
        self.notify();
    }

    pub fn connection_id_num(&self) -> u64 {
        self.connection_id
    }

    pub fn connection_id(&self) -> String {
        format!("conn-out-{}", self.connection_id)
    }

    pub(crate) fn custom_carrier(&self) -> Option<Arc<dyn CustomCarrier>> {
        self.custom.as_ref().and_then(Weak::upgrade)
    }

    pub fn attach_change_notifier(&self, notifier: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap_or_else(|e| e.into_inner()) = Some(notifier);
    }

    pub fn attach_history_observer(&self, observer: ConnectivityObserver) {
        *self
            .history_observer
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    fn emit_history(&self, event: shaman_protocol::ConnectivityHistoryEvent) {
        let observer = self
            .history_observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observer) = observer {
            observer(event);
        }
    }

    fn relay_carrier_for(
        kind: shaman_protocol::ServingPathKind,
        local_relay_udp: Option<bool>,
    ) -> Option<shaman_protocol::RelayLegCarrier> {
        match kind {
            shaman_protocol::ServingPathKind::RelayHttp2WebSocket => {
                Some(shaman_protocol::RelayLegCarrier::WebSocket)
            }
            shaman_protocol::ServingPathKind::RelayQuic => local_relay_udp.map(|udp| {
                if udp {
                    shaman_protocol::RelayLegCarrier::Udp
                } else {
                    shaman_protocol::RelayLegCarrier::WebSocket
                }
            }),
            _ => None,
        }
    }

    /// Seeds initial path observation state and records the connection's
    /// establishment event once (`#1281`).
    pub fn record_established(&self) {
        if self.established_recorded.swap(true, Ordering::AcqRel) {
            return;
        }
        let (path_kind, carrier) = if let Some(custom) = self.custom_carrier() {
            if let Some(obs) = custom.observed_paths() {
                let kind = obs.primary_kind.to_serving_path_kind();
                let carrier = Self::relay_carrier_for(kind, obs.primary_local_relay_udp);
                let mut guard = self.last_observed.lock().unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = Some(obs);
                }
                (kind, carrier)
            } else {
                let kind = custom.kind().to_serving_path_kind();
                let carrier = Self::relay_carrier_for(kind, custom.local_relay_udp());
                (kind, carrier)
            }
        } else {
            let kind = self.initial_kind.to_serving_path_kind();
            let carrier = Self::relay_carrier_for(kind, None);
            (kind, carrier)
        };
        self.emit_history(
            shaman_protocol::ConnectivityHistoryEvent::outgoing(
                shaman_protocol::ConnectivityTransitionKind::Connected,
            )
            .with_connection_id(self.connection_id())
            .with_path(Some(path_kind))
            .with_carrier(carrier),
        );
    }

    /// Diffs the underlying carrier's current atomic path observation and
    /// closure state against the last observed state, recording only
    /// significant transitions (`PathChanged`, `CarrierChanged`, `BackupReady`,
    /// `BackupLost`, `Disconnected`) while skipping identical or stale
    /// observations (`#1281`).
    pub fn sync_observed_paths(&self) {
        use shaman_protocol::{ConnectivityHistoryEvent, ConnectivityTransitionKind};

        let mut events: Vec<ConnectivityHistoryEvent> = Vec::new();
        let conn_id = self.connection_id();
        let mut last_known_path = self.initial_kind.to_serving_path_kind();

        if let Some(custom) = self.custom_carrier()
            && let Some(obs) = custom.observed_paths()
        {
            let mut guard = self.last_observed.lock().unwrap_or_else(|e| e.into_inner());
            let prev = guard.clone();
            match prev {
                Some(ref prev) if obs.observation_seq < prev.observation_seq => {
                    last_known_path = prev.primary_kind.to_serving_path_kind();
                }
                Some(ref prev) => {
                    last_known_path = obs.primary_kind.to_serving_path_kind();
                    let prev_kind = prev.primary_kind.to_serving_path_kind();
                    let next_kind = obs.primary_kind.to_serving_path_kind();
                    let prev_carrier =
                        Self::relay_carrier_for(prev_kind, prev.primary_local_relay_udp);
                    let next_carrier =
                        Self::relay_carrier_for(next_kind, obs.primary_local_relay_udp);

                    let primary_changed =
                        prev_kind != next_kind || prev.primary_route_id != obs.primary_route_id;
                    if primary_changed {
                        events.push(
                            ConnectivityHistoryEvent::outgoing(
                                ConnectivityTransitionKind::PathChanged,
                            )
                            .with_connection_id(conn_id.clone())
                            .with_previous_path(Some(prev_kind))
                            .with_path(Some(next_kind))
                            .with_carrier(next_carrier),
                        );
                    } else if prev_carrier != next_carrier && next_carrier.is_some() {
                        events.push(
                            ConnectivityHistoryEvent::outgoing(
                                ConnectivityTransitionKind::CarrierChanged,
                            )
                            .with_connection_id(conn_id.clone())
                            .with_path(Some(next_kind))
                            .with_carrier(next_carrier),
                        );
                    }

                    // Compare validated backups (excluding each snapshot's own primary).
                    let prev_backups: Vec<_> = prev
                        .validated_backups
                        .iter()
                        .filter(|b| Some(b.route_id) != prev.primary_route_id)
                        .collect();
                    let next_backups: Vec<_> = obs
                        .validated_backups
                        .iter()
                        .filter(|b| Some(b.route_id) != obs.primary_route_id)
                        .collect();

                    for b in &next_backups {
                        if !prev_backups.iter().any(|p| p.route_id == b.route_id) {
                            let b_kind = b.kind.to_serving_path_kind();
                            let b_carrier = Self::relay_carrier_for(b_kind, b.local_relay_udp);
                            events.push(
                                ConnectivityHistoryEvent::outgoing(
                                    ConnectivityTransitionKind::BackupReady,
                                )
                                .with_connection_id(conn_id.clone())
                                .with_path(Some(b_kind))
                                .with_carrier(b_carrier),
                            );
                        }
                    }
                    for p in &prev_backups {
                        let promoted = Some(p.route_id) == obs.primary_route_id;
                        if !promoted && !next_backups.iter().any(|b| b.route_id == p.route_id) {
                            let b_kind = p.kind.to_serving_path_kind();
                            let b_carrier = Self::relay_carrier_for(b_kind, p.local_relay_udp);
                            events.push(
                                ConnectivityHistoryEvent::outgoing(
                                    ConnectivityTransitionKind::BackupLost,
                                )
                                .with_connection_id(conn_id.clone())
                                .with_path(Some(b_kind))
                                .with_carrier(b_carrier),
                            );
                        }
                    }

                    *guard = Some(obs);
                }
                None => {
                    last_known_path = obs.primary_kind.to_serving_path_kind();
                    *guard = Some(obs);
                }
            }
        } else if let Some(prev) = self
            .last_observed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            last_known_path = prev.primary_kind.to_serving_path_kind();
        }

        for event in events {
            self.emit_history(event);
        }

        if self.is_closed() && !self.closure_recorded.swap(true, Ordering::AcqRel) {
            self.emit_history(
                ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Disconnected)
                    .with_connection_id(conn_id)
                    .with_path(Some(last_known_path)),
            );
        }
    }

    fn record_closure_if_needed(&self) {
        if self.established_recorded.load(Ordering::Acquire)
            && !self.closure_recorded.swap(true, Ordering::AcqRel)
        {
            let last_known_path = self
                .last_observed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|obs| obs.primary_kind.to_serving_path_kind())
                .unwrap_or_else(|| self.initial_kind.to_serving_path_kind());
            self.emit_history(
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    shaman_protocol::ConnectivityTransitionKind::Disconnected,
                )
                .with_connection_id(self.connection_id())
                .with_path(Some(last_known_path)),
            );
        }
    }

    fn notify(&self) {
        let notifier = self
            .on_change
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(notifier) = notifier {
            notifier();
        }
    }

    pub fn acquire_body(&self) {
        self.active_bodies.fetch_add(1, Ordering::AcqRel);
    }

    pub fn release_body(&self) {
        let prev = self.active_bodies.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 && self.driver_closed.load(Ordering::Acquire) {
            self.sync_observed_paths();
            self.notify();
        }
    }

    pub fn mark_draining(&self) {
        if !self.draining.swap(true, Ordering::AcqRel) {
            self.notify();
        }
    }

    pub fn mark_driver_closed(&self) {
        if !self.driver_closed.swap(true, Ordering::AcqRel) {
            self.sync_observed_paths();
            self.notify();
        }
    }

    pub fn is_closed(&self) -> bool {
        if let Some(weak) = &self.custom {
            return weak.upgrade().is_none_or(|c| c.is_closed());
        }
        self.driver_closed.load(Ordering::Acquire)
            && self.active_bodies.load(Ordering::Acquire) == 0
    }

    /// Binds one actual subscription to this connection until the returned
    /// guard is dropped.
    pub fn bind_subscription(
        self: &Arc<Self>,
        kind: shaman_protocol::SubscriptionKind,
        session_id: Option<String>,
    ) -> SubscriptionGuard {
        let sub_num = NEXT_OUTGOING_SUBSCRIPTION_ID.fetch_add(1, Ordering::Relaxed);
        let subscription_id = format!("sub-out-{sub_num}");
        self.subscriptions
            .lock()
            .expect("carrier subscriptions lock is not poisoned")
            .push(shaman_protocol::BoundSubscription {
                subscription_id: subscription_id.clone(),
                kind,
                session_id,
            });
        self.notify();
        SubscriptionGuard {
            observation: Arc::clone(self),
            subscription_id,
        }
    }

    pub fn snapshot(
        &self,
        peer_fingerprint: &str,
        remote_alias: &str,
    ) -> Option<shaman_protocol::LiveConnectionRecord> {
        self.snapshot_at(peer_fingerprint, remote_alias, std::time::Instant::now())
    }

    pub fn snapshot_at(
        &self,
        peer_fingerprint: &str,
        remote_alias: &str,
        now: std::time::Instant,
    ) -> Option<shaman_protocol::LiveConnectionRecord> {
        use shaman_protocol::{
            BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
            ConnectionWorkState, LiveConnectionRecord, MissingConnectionEvidence, PathInstance,
            PathLatencyReading, PathLossReading, RelayLegCarrier, ServingPathKind,
        };
        let resolve_latency = |path_kind: ServingPathKind,
                               smoothed_rtt: Option<(std::time::Duration, std::time::Instant)>,
                               invalidated_at: Option<std::time::Instant>|
         -> PathLatencyReading {
            if !matches!(
                path_kind,
                ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
            ) {
                return PathLatencyReading::Unavailable;
            }
            match smoothed_rtt {
                Some((rtt, sample_at)) if invalidated_at.is_none_or(|inv| sample_at >= inv) => {
                    PathLatencyReading::Measured {
                        smoothed_ms: rtt.as_millis().min(u128::from(u64::MAX)) as u64,
                        sample_age_ms: now
                            .saturating_duration_since(sample_at)
                            .as_millis()
                            .min(u128::from(u64::MAX))
                            as u64,
                    }
                }
                _ => PathLatencyReading::AwaitingMeasurement,
            }
        };
        self.sync_observed_paths();
        if self.is_closed() {
            return None;
        }
        let custom = self.custom.as_ref().and_then(Weak::upgrade);
        let invalidated_at = *self
            .invalidated_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut missing_evidence = Vec::new();
        let (kind, primary_route_id, primary_local_udp, backups, backup_evidence) =
            if let Some(custom) = &custom {
                let raw_obs = custom.backup_observations();
                let mut obs_by_route: std::collections::HashMap<
                    u64,
                    crate::CustomBackupObservation,
                > = raw_obs.iter().map(|b| (b.route_id, b.clone())).collect();
                if let Some(obs) = custom.observed_paths() {
                    // Reject delayed/out-of-order path updates with a lower observation_seq.
                    let effective = {
                        let mut guard =
                            self.last_observed.lock().unwrap_or_else(|e| e.into_inner());
                        match guard.as_ref() {
                            Some(prev) if obs.observation_seq < prev.observation_seq => {
                                prev.clone()
                            }
                            _ => {
                                *guard = Some(obs.clone());
                                obs
                            }
                        }
                    };
                    let mut backups = Vec::with_capacity(effective.validated_backups.len());
                    for backup in &effective.validated_backups {
                        // Never report the current primary path as a standby backup.
                        if Some(backup.route_id) == effective.primary_route_id {
                            continue;
                        }
                        let b_kind = backup.kind.to_serving_path_kind();
                        let b_local = match b_kind {
                            ServingPathKind::RelayHttp2WebSocket => {
                                Some(RelayLegCarrier::WebSocket)
                            }
                            ServingPathKind::RelayQuic => backup.local_relay_udp.map(|udp| {
                                if udp {
                                    RelayLegCarrier::Udp
                                } else {
                                    RelayLegCarrier::WebSocket
                                }
                            }),
                            _ => None,
                        };
                        let detail = obs_by_route.remove(&backup.route_id);
                        let last_val = detail.as_ref().and_then(|d| d.last_validation_at);
                        let smoothed_rtt = detail.as_ref().and_then(|d| d.smoothed_rtt);
                        let invalidated =
                            invalidated_at.is_some_and(|inv| last_val.is_none_or(|at| at < inv));
                        let (state, last_validation_age_ms) = if invalidated {
                            (BackupPathState::AwaitingValidation, None)
                        } else {
                            let age_ms = last_val.map(|at| {
                                now.saturating_duration_since(at)
                                    .as_millis()
                                    .min(u128::from(u64::MAX))
                                    as u64
                            });
                            (BackupPathState::Ready, age_ms)
                        };
                        let latency = if invalidated {
                            resolve_latency(b_kind, None, invalidated_at)
                        } else {
                            resolve_latency(b_kind, smoothed_rtt, invalidated_at)
                        };
                        backups.push(BackupPathObservation {
                            path_id: format!("path-out-{}-r{}", self.base_path_id, backup.route_id),
                            kind: b_kind,
                            this_device_carrier: b_local,
                            remote_carrier: None,
                            state,
                            last_validation_age_ms,
                            latency,
                        });
                    }
                    // Include any remaining non-primary observed backups (e.g. AwaitingValidation).
                    for extra in raw_obs {
                        if Some(extra.route_id) == effective.primary_route_id
                            || !obs_by_route.contains_key(&extra.route_id)
                        {
                            continue;
                        }
                        let b_kind = extra.kind.to_serving_path_kind();
                        let b_local = match b_kind {
                            ServingPathKind::RelayHttp2WebSocket => {
                                Some(RelayLegCarrier::WebSocket)
                            }
                            ServingPathKind::RelayQuic => extra.local_relay_udp.map(|udp| {
                                if udp {
                                    RelayLegCarrier::Udp
                                } else {
                                    RelayLegCarrier::WebSocket
                                }
                            }),
                            _ => None,
                        };
                        let invalidated = invalidated_at
                            .is_some_and(|inv| extra.last_validation_at.is_none_or(|at| at < inv));
                        let (state, last_validation_age_ms) = if invalidated {
                            (
                                match extra.state {
                                    BackupPathState::Ready
                                    | BackupPathState::AwaitingValidation => {
                                        BackupPathState::AwaitingValidation
                                    }
                                    BackupPathState::Unavailable => BackupPathState::Unavailable,
                                },
                                None,
                            )
                        } else {
                            let age_ms = extra.last_validation_at.map(|at| {
                                now.saturating_duration_since(at)
                                    .as_millis()
                                    .min(u128::from(u64::MAX))
                                    as u64
                            });
                            (extra.state, age_ms)
                        };
                        let latency = if invalidated {
                            resolve_latency(b_kind, None, invalidated_at)
                        } else {
                            resolve_latency(b_kind, extra.smoothed_rtt, invalidated_at)
                        };
                        backups.push(BackupPathObservation {
                            path_id: format!("path-out-{}-r{}", self.base_path_id, extra.route_id),
                            kind: b_kind,
                            this_device_carrier: b_local,
                            remote_carrier: None,
                            state,
                            last_validation_age_ms,
                            latency,
                        });
                    }
                    let evidence = if effective.backup_evidence_complete {
                        BackupEvidence::Complete
                    } else {
                        missing_evidence.push(MissingConnectionEvidence::Backups);
                        BackupEvidence::Incomplete
                    };
                    (
                        effective.primary_kind.to_serving_path_kind(),
                        effective.primary_route_id,
                        effective.primary_local_relay_udp,
                        backups,
                        evidence,
                    )
                } else {
                    let backups: Vec<BackupPathObservation> = raw_obs
                        .into_iter()
                        .map(|b| {
                            let b_kind = b.kind.to_serving_path_kind();
                            let b_local = match b_kind {
                                ServingPathKind::RelayHttp2WebSocket => {
                                    Some(RelayLegCarrier::WebSocket)
                                }
                                ServingPathKind::RelayQuic => b.local_relay_udp.map(|udp| {
                                    if udp {
                                        RelayLegCarrier::Udp
                                    } else {
                                        RelayLegCarrier::WebSocket
                                    }
                                }),
                                _ => None,
                            };
                            let invalidated = invalidated_at
                                .is_some_and(|inv| b.last_validation_at.is_none_or(|at| at < inv));
                            let (state, last_validation_age_ms) = if invalidated {
                                (
                                    match b.state {
                                        BackupPathState::Ready
                                        | BackupPathState::AwaitingValidation => {
                                            BackupPathState::AwaitingValidation
                                        }
                                        BackupPathState::Unavailable => {
                                            BackupPathState::Unavailable
                                        }
                                    },
                                    None,
                                )
                            } else {
                                let age_ms = b.last_validation_at.map(|at| {
                                    now.saturating_duration_since(at)
                                        .as_millis()
                                        .min(u128::from(u64::MAX))
                                        as u64
                                });
                                (b.state, age_ms)
                            };
                            let latency = if invalidated {
                                resolve_latency(b_kind, None, invalidated_at)
                            } else {
                                resolve_latency(b_kind, b.smoothed_rtt, invalidated_at)
                            };
                            BackupPathObservation {
                                path_id: format!("path-out-{}-r{}", self.base_path_id, b.route_id),
                                kind: b_kind,
                                this_device_carrier: b_local,
                                remote_carrier: None,
                                state,
                                last_validation_age_ms,
                                latency,
                            }
                        })
                        .collect();
                    if backups.is_empty() {
                        missing_evidence.push(MissingConnectionEvidence::Backups);
                    }
                    (
                        custom.kind().to_serving_path_kind(),
                        custom.primary_path_instance_id(),
                        custom.local_relay_udp(),
                        backups,
                        BackupEvidence::Incomplete,
                    )
                }
            } else {
                // HTTP/2 carriers have no multipath standby mechanism; absence
                // of backups is backed by complete evidence.
                (
                    self.initial_kind.to_serving_path_kind(),
                    None,
                    None,
                    Vec::new(),
                    BackupEvidence::Complete,
                )
            };
        let path_id = match primary_route_id {
            Some(route_id) => format!("path-out-{}-r{route_id}", self.base_path_id),
            None => format!("path-out-{}", self.base_path_id),
        };
        let this_device_carrier = match kind {
            ServingPathKind::RelayHttp2WebSocket => Some(RelayLegCarrier::WebSocket),
            ServingPathKind::RelayQuic => match primary_local_udp {
                Some(true) => Some(RelayLegCarrier::Udp),
                Some(false) => Some(RelayLegCarrier::WebSocket),
                None => {
                    missing_evidence.push(MissingConnectionEvidence::ThisDeviceRelayCarrier);
                    None
                }
            },
            _ => None,
        };
        if kind.is_relay() {
            missing_evidence.push(MissingConnectionEvidence::RemoteRelayCarrier);
        }
        // Take the freshest actual response timestamp across transport-level
        // progress (e.g. multipath ACKs or H3 response headers) and body-frame
        // stream activity so active streaming connections on non-multipath
        // direct QUIC never look silent (#1280).
        let transport_last_response = custom.as_ref().and_then(|c| c.primary_last_response_at());
        let body_last_response = *self
            .last_response_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let primary_last_response = match (transport_last_response, body_last_response) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let last_response_age_ms = primary_last_response.map(|at| {
            now.saturating_duration_since(at)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64
        });
        let carrier_changed = {
            let next_key = (path_id.clone(), kind, this_device_carrier);
            let mut prev = self
                .last_primary_continuity
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let changed = prev.as_ref().is_some_and(|old| {
                old.0 == next_key.0 && old.1 == next_key.1 && old.2 != next_key.2
            });
            *prev = Some(next_key);
            changed
        };
        if carrier_changed && let Some(custom) = &custom {
            custom.reset_primary_measurements();
        }
        let primary_perf = custom.as_ref().and_then(|c| c.primary_performance());
        let primary_invalidated = carrier_changed
            || invalidated_at.is_some_and(|inv| primary_last_response.is_none_or(|at| at < inv));
        let primary_latency = if primary_invalidated {
            resolve_latency(kind, None, invalidated_at)
        } else {
            resolve_latency(
                kind,
                primary_perf.and_then(|p| p.smoothed_rtt),
                invalidated_at,
            )
        };
        let primary_loss = if !matches!(
            kind,
            ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
        ) || primary_invalidated
        {
            PathLossReading::Unavailable
        } else if let Some((sent, lost)) = primary_perf.and_then(|p| p.loss_window) {
            PathLossReading::from_quic_window(sent, lost)
        } else {
            PathLossReading::Unavailable
        };
        let primary_traffic_counters = if primary_invalidated {
            None
        } else {
            primary_perf.and_then(|p| p.traffic_counters)
        };
        let primary = if kind == ServingPathKind::Unknown {
            missing_evidence.push(MissingConnectionEvidence::PrimaryPath);
            None
        } else {
            Some(PathInstance {
                path_id,
                kind,
                this_device_carrier,
                remote_carrier: None,
                last_response_age_ms,
                latency: primary_latency,
                loss: primary_loss,
                traffic_counters: primary_traffic_counters,
                tailscale_match: None,
            })
        };
        let subscriptions = self
            .subscriptions
            .lock()
            .expect("carrier subscriptions lock is not poisoned")
            .clone();
        let work_state = if self.draining.load(Ordering::Acquire) {
            ConnectionWorkState::Draining
        } else if !subscriptions.is_empty() {
            ConnectionWorkState::CarryingWork
        } else {
            ConnectionWorkState::Idle
        };
        Some(LiveConnectionRecord {
            connection_id: self.connection_id(),
            correlation_id: self.correlation_id.clone(),
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: peer_fingerprint.to_owned(),
            remote_alias: Some(remote_alias.to_owned()),
            peer_id: None,
            primary,
            backups,
            backup_evidence,
            work_state,
            subscriptions,
            missing_evidence,
        })
    }
}

impl Drop for CarrierObservation {
    fn drop(&mut self) {
        self.record_closure_if_needed();
    }
}

/// Drops one bound subscription from its [`CarrierObservation`] when the
/// underlying HTTP response stream closes or is dropped.
pub struct SubscriptionGuard {
    observation: Arc<CarrierObservation>,
    subscription_id: String,
}

impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        let mut subs = self
            .observation
            .subscriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = subs.len();
        subs.retain(|s| s.subscription_id != self.subscription_id);
        let changed = subs.len() != before;
        drop(subs);
        if changed {
            self.observation.notify();
        }
    }
}

/// Underlying multiplexed HTTP sender carried by [`Carrier`].
#[derive(Clone)]
pub enum CarrierSender {
    Http2(http2::SendRequest<RequestBody>),
    Custom(Arc<dyn CustomCarrier>),
}

/// What carries one request to a Serving Server: the connection one of its
/// ways answered by, carrying this request beside whatever else it carries,
/// together with the verified Serving Server identity proven by that very
/// connection's handshake.
#[derive(Clone)]
pub struct Carrier {
    pub sender: CarrierSender,
    /// Transport protocol backing this connection (`Http2Tcp`, `Http2Wsl`,
    /// `Http2Relay`, or `Http3DirectQuic`).
    pub kind: CarrierKind,
    /// One for each of [`STREAMS_AT_ONCE`], each held by what is asked over
    /// the connection until its answer is read or let go, and closed as the
    /// connection ends. The stream the Relays are told over takes none, so
    /// the one place more the Serving Server allows is always free for it.
    pub places: Arc<tokio::sync::Semaphore>,
    /// Whether the connection stood already, from an earlier request, as
    /// this one came to be asked over it.
    pub standing: bool,
    /// What watches the connection's transport, by which it is given up
    /// where it is found no longer to answer; none where nothing does.
    pub liveness: Option<Arc<Liveness<PairedConnection>>>,
    /// The verified Serving Server identity proven on this connection's fresh
    /// PQ mTLS 1.3 handshake.
    pub server: AuthenticatedServerConnection,
    /// Compatible authenticated [`PairingHealth`] verified on this exact
    /// connection before ordinary requests used it, when health verification
    /// ran on establishment.
    pub verified_health: Option<Arc<PairingHealth>>,
    /// Process-local passive observation record for this connection's lifetime.
    pub observation: Arc<CarrierObservation>,
}

impl Carrier {
    /// Wraps an authenticated transport-agnostic [`CustomCarrier`] (such as an
    /// HTTP/3 direct QUIC carrier) in a [`Carrier`].
    pub fn from_custom(
        custom: Arc<dyn CustomCarrier>,
        server: AuthenticatedServerConnection,
    ) -> Self {
        let kind = custom.kind();
        let observation = CarrierObservation::new_custom(&custom);
        Self {
            sender: CarrierSender::Custom(custom),
            kind,
            places: Arc::new(tokio::sync::Semaphore::new(STREAMS_AT_ONCE as usize)),
            standing: false,
            liveness: None,
            server,
            verified_health: None,
            observation,
        }
    }

    /// Transport protocol backing this carrier.
    pub fn kind(&self) -> CarrierKind {
        match &self.sender {
            CarrierSender::Custom(custom) => custom.kind(),
            CarrierSender::Http2(_) => self.kind,
        }
    }

    /// Whether the underlying HTTP/2 or custom transport connection has closed.
    pub fn is_closed(&self) -> bool {
        match &self.sender {
            CarrierSender::Http2(sender) => sender.is_closed(),
            CarrierSender::Custom(custom) => custom.is_closed(),
        }
    }

    /// Signals the underlying connection liveness watcher or custom carrier to
    /// close this carrier immediately.
    pub fn give_up(&self) {
        if let Some(liveness) = &self.liveness {
            liveness.give_up();
        }
        if let CarrierSender::Custom(custom) = &self.sender {
            custom.give_up();
        }
    }

    /// Asks `request`, whose target is a path on the Serving Server.
    pub async fn send(
        self,
        mut request: Request<RequestBody>,
    ) -> std::result::Result<Answer, Unanswered> {
        let Self {
            sender,
            places,
            standing,
            observation,
            ..
        } = self;
        let path_and_query = request
            .uri()
            .path_and_query()
            .cloned()
            .unwrap_or_else(|| PathAndQuery::from_static("/"));
        let subscription_spec = shaman_protocol::classify_subscription_path(
            request.method() == http::Method::GET,
            path_and_query.path(),
        );
        // The stream PairingUpdates are told over takes the place kept for it;
        // anything else waits its turn for one of the rest, and is never asked
        // once the connection has ended.
        let place = if path_and_query.path() == PAIRING_UPDATES_PATH {
            None
        } else {
            let Ok(place) = places.acquire_owned().await else {
                return Err(Unanswered {
                    delivered: false,
                    stale: false,
                });
            };
            Some(place)
        };
        *request.uri_mut() = Uri::builder()
            .scheme("https")
            .authority(SERVING_IDENTITY_NAME)
            .path_and_query(path_and_query)
            .build()
            .expect("a path on the Serving Server is a target");
        match sender {
            CarrierSender::Http2(mut sender) => match sender.try_send_request(request).await {
                Ok(response) => {
                    observation.note_primary_response_now();
                    observation.acquire_body();
                    let subscription = if response.status().is_success() {
                        subscription_spec.map(|(sub_kind, session_id)| {
                            observation.bind_subscription(sub_kind, session_id)
                        })
                    } else {
                        None
                    };
                    Ok(response.map(|body| AnswerBody {
                        inner: AnswerBodyInner::Http2(body),
                        _place: place,
                        observation: Some(observation),
                        subscription,
                    }))
                }
                Err(mut error) => {
                    let delivered = error.take_message().is_none();
                    Err(Unanswered {
                        delivered,
                        // Only a connection that has ended is asked past, so what
                        // is asked again never finds the same one standing.
                        stale: standing && !delivered && sender.is_closed(),
                    })
                }
            },
            CarrierSender::Custom(custom) => match custom.send(request).await {
                Ok(response) => {
                    observation.note_primary_response_now();
                    observation.acquire_body();
                    let subscription = if response.status().is_success() {
                        subscription_spec.map(|(sub_kind, session_id)| {
                            observation.bind_subscription(sub_kind, session_id)
                        })
                    } else {
                        None
                    };
                    Ok(response.map(|body| AnswerBody {
                        inner: AnswerBodyInner::Custom(body),
                        _place: place,
                        observation: Some(observation),
                        subscription,
                    }))
                }
                Err(err) => Err(Unanswered {
                    delivered: err.delivered,
                    stale: standing && !err.delivered && (err.stale || custom.is_closed()),
                }),
            },
        }
    }
}

/// Why something asked of a Serving Server over a connection got no answer.
pub struct Unanswered {
    /// Whether it may have reached the Serving Server.
    pub delivered: bool,
    /// Whether it went over a connection standing from an earlier request
    /// that had ended meanwhile, never reaching the Serving Server: asked
    /// over another, it may well be answered.
    pub stale: bool,
}

/// The one HTTP/2 connection to a Serving Server over one of its ways — a
/// direct way's, dialled to it, or a Relay way's joined stream — which
/// everything asked by that way travels over together, so a Remote in view
/// costs one connection, and its Relay one join, however many requests and
/// streams are open to it. Whatever is asked while the connection is being
/// made waits on that making, sharing whatever becomes of it, and another is
/// made only once the one it carried has ended. A connection is made only
/// for as long as something waits on it, and one made that has carried
/// nothing is let go once nothing does — as when another way answered first.
pub struct SharedConnection {
    pub connector: WayConnector,
    /// The connection made, or being made, for whatever is asked next.
    pub current: StdMutex<Option<CurrentConnection>>,
    /// How many connections have been begun, so each is told apart from the
    /// next.
    pub made: AtomicU64,
}

/// Attempt-scoped classification of why one connection attempt to a way
/// failed, kept local to that attempt rather than inferred from shared
/// verifier counters.
#[derive(Clone, Debug)]
pub enum AttemptFailure {
    /// The endpoint presented a valid identity whose full 32-byte pin differed
    /// from the pinned Serving Server.
    WrongPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
    /// The endpoint presented a well-formed identity using an unrecognized
    /// newer format, strategy, or algorithm.
    UnsupportedStrategy(DecodeError),
    /// The endpoint presented a damaged leaf or failed cryptographic proof
    /// (`CertificateVerify` or post-handshake invariant check).
    FailedProof,
    /// The Relay refused the join for a user-actionable reason.
    RelayRefused(RelayRefusal),
    /// Transport, proxy, timeout, cancellation, ALPN, or HTTP/2 startup
    /// failure.
    ConnectionFailed,
}

/// A failed attempt to establish a paired HTTP/2 connection over one way.
#[derive(Clone, Debug)]
pub struct ConnectFailure {
    pub kind: AttemptFailure,
    pub io: Arc<std::io::Error>,
}

impl std::fmt::Display for AttemptFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongPin { expected, actual } => {
                write!(f, "wrong server pin: expected {expected}, got {actual}")
            }
            Self::UnsupportedStrategy(err) => write!(f, "unsupported server identity: {err}"),
            Self::FailedProof => f.write_str("server identity proof failed"),
            Self::RelayRefused(refusal) => write!(f, "relay refused join: {refusal}"),
            Self::ConnectionFailed => f.write_str("connection failed"),
        }
    }
}

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.io)
    }
}

impl std::error::Error for ConnectFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.io.as_ref())
    }
}

impl From<PeerAuthFailure> for AttemptFailure {
    fn from(failure: PeerAuthFailure) -> Self {
        match failure {
            PeerAuthFailure::WrongPin { expected, actual } => Self::WrongPin { expected, actual },
            PeerAuthFailure::Unsupported(decode) => Self::UnsupportedStrategy(decode),
            PeerAuthFailure::Damaged(_)
            | PeerAuthFailure::FailedProof(_)
            | PeerAuthFailure::NotEligible => Self::FailedProof,
        }
    }
}

impl ConnectFailure {
    pub fn connection_failed(io: std::io::Error) -> Self {
        Self {
            kind: AttemptFailure::ConnectionFailed,
            io: Arc::new(io),
        }
    }

    pub fn from_open_error(io: std::io::Error) -> Self {
        let kind = match relay_refusal(&io).cloned() {
            Some(refusal) => AttemptFailure::RelayRefused(refusal),
            None => AttemptFailure::ConnectionFailed,
        };
        Self {
            kind,
            io: Arc::new(io),
        }
    }

    pub fn from_peer_auth(failure: Option<PeerAuthFailure>, io: std::io::Error) -> Self {
        Self {
            kind: failure.map_or(AttemptFailure::ConnectionFailed, AttemptFailure::from),
            io: Arc::new(io),
        }
    }

    pub fn from_connection_auth(
        verifier_failure: Option<PeerAuthFailure>,
        err: ConnectionAuthError,
    ) -> Self {
        let kind = verifier_failure
            .map(AttemptFailure::from)
            .unwrap_or_else(|| match &err {
                ConnectionAuthError::WrongServerPin { expected, actual } => {
                    AttemptFailure::WrongPin {
                        expected: *expected,
                        actual: *actual,
                    }
                }
                ConnectionAuthError::InvalidPeerLeaf(LeafError::UnsupportedIdentity(decode)) => {
                    AttemptFailure::UnsupportedStrategy(*decode)
                }
                _ => AttemptFailure::FailedProof,
            });
        Self {
            kind,
            io: Arc::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                err,
            )),
        }
    }

    pub fn io_kind(&self) -> std::io::ErrorKind {
        self.io.kind()
    }
}

/// A way's connection as it comes to be made or not, shared by everything
/// waiting on it.
pub type MakingConnection =
    Shared<BoxFuture<'static, std::result::Result<Carrier, ConnectFailure>>>;

/// The connection a way is asked over, made or being made.
pub struct CurrentConnection {
    /// Which of the way's connections it is.
    pub number: u64,
    pub connection: MakingConnection,
    /// Held by each thing waiting on the connection as it is made, which is
    /// given up — asking nothing more of its way, or of a Relay — once
    /// nothing holds it.
    pub waiting: Weak<watch::Sender<()>>,
    /// Whether anything has been asked over it.
    pub carried: bool,
    /// What abandons its making, where it is being made by a task of its
    /// own.
    pub making: Option<tokio::task::AbortHandle>,
}

/// What checking one way's connection found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckedConnection {
    /// It answered, or came to stand within the check, and is kept.
    Answered,
    /// It stood and did not answer, and was given up.
    GivenUp,
    /// It was still being made, and did not come to stand within the
    /// check: its making was abandoned, failing whatever waited on it.
    Abandoned,
    /// None stands, nor is any being made.
    NoneStanding,
}

impl SharedConnection {
    /// The connection standing, where one is, to carry a request at once.
    pub fn peek_standing_kind(&self) -> Option<CarrierKind> {
        self.peek_standing().map(|carrier| carrier.kind())
    }

    fn peek_standing(&self) -> Option<Carrier> {
        let current = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned");
        let made = current.as_ref()?;
        match made.connection.peek() {
            Some(Ok(carrier)) if !carrier.is_closed() => Some(carrier.clone()),
            _ => None,
        }
    }

    pub fn standing(&self) -> Option<Carrier> {
        let mut current = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned");
        let made = current.as_mut()?;
        let carrier = match made.connection.peek() {
            Some(Ok(carrier)) if !carrier.is_closed() => carrier.clone(),
            _ => return None,
        };
        made.carried = true;
        Some(Carrier {
            standing: true,
            ..carrier
        })
    }

    /// Installs an already-verified [`Carrier`] (for example from
    /// [`crate::dial_staged_input_with_permits`] + authenticated `GET /health`)
    /// as the standing connection for this way so subsequent requests reuse it
    /// immediately.
    pub fn install_standing(&self, carrier: Carrier) {
        self.install_standing_replacing(carrier);
    }

    /// Replaces the currently standing connection with an already-verified
    /// [`Carrier`], aborting any superseded in-flight dial without cutting
    /// already in-flight requests on an earlier established connection.
    pub fn install_standing_replacing(&self, carrier: Carrier) {
        let number = self.made.fetch_add(1, Ordering::Relaxed) + 1;
        let connection: MakingConnection =
            futures_util::future::ready(Ok(carrier)).boxed().shared();
        // Poll once synchronously so `connection.peek()` immediately yields
        // `Some(Ok(carrier))` for `standing()`.
        let _ = connection.clone().now_or_never();
        let previous = {
            let mut current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            current.replace(CurrentConnection {
                number,
                connection,
                waiting: Weak::new(),
                carried: true,
                making: None,
            })
        };
        if let Some(prev) = previous {
            if let Some(making) = prev.making {
                making.abort();
            }
            if let Some(Ok(old_carrier)) = prev.connection.peek() {
                old_carrier.observation.mark_draining();
            }
        }
    }

    /// Retires the currently standing connection so no new requests pick it,
    /// while allowing already in-flight requests on it to finish where they
    /// started (aborts any still-pending dial).
    pub fn retire_standing(&self) {
        let taken = {
            let mut current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            current.take()
        };
        if let Some(made) = taken {
            if let Some(making) = made.making {
                making.abort();
            }
            if let Some(Ok(old_carrier)) = made.connection.peek() {
                old_carrier.observation.mark_draining();
            }
        }
    }

    /// Releases the currently standing connection, if any, without affecting
    /// other ways on the client.
    pub fn give_up_standing(&self) {
        let taken = {
            let mut current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            current.take()
        };
        if let Some(made) = taken {
            if let Some(making) = made.making {
                making.abort();
            }
            if let Some(Ok(carrier)) = made.connection.peek() {
                carrier.give_up();
            }
        }
    }

    /// Returns `true` while a connection attempt is currently in progress.
    pub fn is_making(&self) -> bool {
        let current = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned");
        current
            .as_ref()
            .is_some_and(|made| made.connection.peek().is_none())
    }

    /// Validates any standing connection on this way with authenticated
    /// `GET /health` within `deadline` (ADR-0123).
    pub(crate) async fn check_health(
        &self,
        protocol: PairingProtocol,
        deadline: tokio::time::Duration,
    ) -> CheckedHealth {
        let (number, connection, making) = {
            let current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            let Some(made) = current.as_ref() else {
                return CheckedHealth::NoneStanding;
            };
            (made.number, made.connection.clone(), made.making.clone())
        };
        let let_go = || {
            let mut current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            if current.as_ref().is_some_and(|made| made.number == number) {
                *current = None;
            }
        };
        match connection.peek().cloned() {
            Some(Ok(carrier)) if !carrier.is_closed() => {
                let server = carrier.server.clone();
                match verify_connection_health(&carrier, protocol, deadline).await {
                    ConnectionHealthResult::Compatible(health) => CheckedHealth::Healthy(health),
                    other => {
                        let_go();
                        carrier.give_up();
                        match other {
                            ConnectionHealthResult::Revoked => CheckedHealth::Revoked(server),
                            ConnectionHealthResult::Incompatible(behind) => {
                                CheckedHealth::Incompatible(behind)
                            }
                            ConnectionHealthResult::Failed => CheckedHealth::GivenUp,
                            ConnectionHealthResult::Compatible(_) => unreachable!(),
                        }
                    }
                }
            }
            Some(_) => CheckedHealth::NoneStanding,
            None => match tokio::time::timeout(deadline, connection).await {
                Ok(Ok(carrier)) => match carrier.verified_health {
                    Some(health) => CheckedHealth::Healthy(Box::new((*health).clone())),
                    None => CheckedHealth::AnsweredNoHealth,
                },
                Ok(Err(_)) => CheckedHealth::NoneStanding,
                Err(_) => {
                    let_go();
                    if let Some(making) = making {
                        making.abort();
                    }
                    CheckedHealth::Abandoned
                }
            },
        }
    }

    /// Asks the connection standing, where one does, whether the Serving
    /// Server still answers over it, by asking it `request` within
    /// `deadline`: one that answers anything is kept, and one that does not
    /// is given up, so what rode it ends and what is asked next makes a
    /// connection afresh. One still being made is given as long to stand,
    /// and abandoned where it does not, so what waits on it is asked again
    /// over one made afresh rather than waiting on a dial begun over a
    /// network that may have gone.
    pub async fn check(
        &self,
        request: Request<RequestBody>,
        deadline: tokio::time::Duration,
    ) -> CheckedConnection {
        let (number, connection, making) = {
            let current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            let Some(made) = current.as_ref() else {
                return CheckedConnection::NoneStanding;
            };
            (made.number, made.connection.clone(), made.making.clone())
        };
        // Let go before it is given up or abandoned, so nothing asked
        // meanwhile finds it standing and goes over it.
        let let_go = || {
            let mut current = self
                .current
                .lock()
                .expect("shared connection lock is not poisoned");
            if current.as_ref().is_some_and(|made| made.number == number) {
                *current = None;
            }
        };
        match connection.peek().cloned() {
            Some(Ok(carrier)) if !carrier.is_closed() => {
                let to_give_up = carrier.clone();
                if matches!(
                    tokio::time::timeout(deadline, carrier.send(request)).await,
                    Ok(Ok(_))
                ) {
                    return CheckedConnection::Answered;
                }
                let_go();
                to_give_up.give_up();
                CheckedConnection::GivenUp
            }
            Some(_) => CheckedConnection::NoneStanding,
            None => match tokio::time::timeout(deadline, connection).await {
                Ok(Ok(_)) => CheckedConnection::Answered,
                Ok(Err(_)) => CheckedConnection::NoneStanding,
                Err(_) => {
                    let_go();
                    if let Some(making) = making {
                        making.abort();
                    }
                    CheckedConnection::Abandoned
                }
            },
        }
    }

    /// What carries a request over this way, once its connection stands: the
    /// connection standing, or the one being made, or one made afresh.
    pub async fn carrier(self: &Arc<Self>) -> std::result::Result<Carrier, ConnectFailure> {
        let (number, connection, waiting) = self.wait_on();
        let _waiting = WaitingOnConnection {
            shared: self.clone(),
            number,
            waiting,
        };
        let carrier = connection.await?;
        self.carry(number);
        Ok(carrier)
    }

    /// The connection the next request goes over, its number, and what to
    /// hold while it is made: the one standing, or the one being made, and
    /// otherwise one made afresh.
    pub fn wait_on(&self) -> (u64, MakingConnection, Option<Arc<watch::Sender<()>>>) {
        let mut current = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned");
        if let Some(made) = current.as_ref() {
            match made.connection.peek() {
                Some(Ok(carrier)) if !carrier.is_closed() => {
                    return (made.number, made.connection.clone(), None);
                }
                None => {
                    if let Some(waiting) = made.waiting.upgrade() {
                        return (made.number, made.connection.clone(), Some(waiting));
                    }
                }
                Some(_) => {}
            }
        }
        // Made on its own, so it goes on being made for whatever waits on it
        // though whatever first asked has gone; given up, and asking nothing
        // more of its way, once nothing does.
        let waiting = Arc::new(watch::Sender::new(()));
        let connector = WayConnector {
            interest: waiting.subscribe(),
            ..self.connector.clone()
        };
        let making = tokio::spawn(make_connection(connector));
        let abandon = making.abort_handle();
        let connection = async move {
            making.await.unwrap_or_else(|error| {
                Err(ConnectFailure::connection_failed(std::io::Error::other(
                    error,
                )))
            })
        }
        .boxed()
        .shared();
        let number = self.made.fetch_add(1, Ordering::AcqRel);
        *current = Some(CurrentConnection {
            number,
            connection: connection.clone(),
            waiting: Arc::downgrade(&waiting),
            carried: false,
            making: Some(abandon),
        });
        (number, connection, Some(waiting))
    }

    /// Notes that the connection numbered `number` carries something, so it
    /// stands for whatever is asked next.
    pub fn carry(&self, number: u64) {
        if let Some(made) = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned")
            .as_mut()
            .filter(|made| made.number == number)
        {
            made.carried = true;
        }
    }

    /// Lets the connection numbered `number` go where it has carried nothing
    /// and nothing waits on it any longer: given up as it is made, or
    /// dropped once made.
    pub fn release(&self, number: u64) {
        let mut current = self
            .current
            .lock()
            .expect("shared connection lock is not poisoned");
        if current.as_ref().is_some_and(|made| {
            made.number == number && !made.carried && made.waiting.strong_count() == 0
        }) {
            *current = None;
        }
    }
}

/// Something waiting on a way's connection, which lets the connection go as
/// it stops waiting, where nothing else holds it and it carries nothing.
pub struct WaitingOnConnection {
    pub shared: Arc<SharedConnection>,
    pub number: u64,
    pub waiting: Option<Arc<watch::Sender<()>>>,
}

impl Drop for WaitingOnConnection {
    fn drop(&mut self) {
        drop(self.waiting.take());
        self.shared.release(self.number);
    }
}

/// Runs fresh attempt-scoped pinned PQ mTLS 1.3 and HTTP/2 startup over an
/// already-opened `connection`, cancelling immediately if `interest` ends.
///
/// Shared by both the active [`WayConnector`] path and the staged hostname/direct
/// dialler so both enforce the exact same fresh verifier, pin verification,
/// ALPN, liveness, and HTTP/2 setup.
pub(crate) async fn upgrade_stream_to_carrier(
    connection: Box<dyn ByteStream>,
    tls: &PinnedTls,
    dialer: &WayDialer,
    mut interest: watch::Receiver<()>,
    kind: CarrierKind,
) -> std::result::Result<Carrier, ConnectFailure> {
    let upgrading = async {
        let paired = finish_pinned_tls(connection, tls, dialer.handshake_timeout).await?;
        start_h2_carrier(
            paired,
            dialer.keepalive,
            dialer.handshake_timeout,
            dialer.keepalive_pause.clone(),
            kind,
        )
        .await
    };
    tokio::select! {
        biased;
        () = async { while interest.changed().await.is_ok() {} } => {
            Err(ConnectFailure::connection_failed(no_longer_wanted()))
        }
        carrier = upgrading => carrier,
    }
}

/// Extracts the actual live remote `SocketAddr` ONLY from an unproxied
/// [`crate::ObservedSocketStream`] wrapper. Bare `TcpStream` instances (such as
/// HTTP proxy tunnels) and synthetic/WSL streams intentionally return `None` so
/// a proxy address is never misattributed as a Tailscale peer match (`#1288`).
fn observed_remote_addr(connection: &dyn ByteStream) -> Option<SocketAddr> {
    (connection as &dyn std::any::Any)
        .downcast_ref::<crate::ObservedSocketStream<tokio::net::TcpStream>>()
        .map(crate::ObservedSocketStream::remote_addr)
}

fn observed_local_ip(connection: &dyn ByteStream) -> Option<std::net::IpAddr> {
    (connection as &dyn std::any::Any)
        .downcast_ref::<crate::ObservedSocketStream<tokio::net::TcpStream>>()
        .and_then(crate::ObservedSocketStream::local_ip)
}

async fn finish_pinned_tls(
    connection: Box<dyn ByteStream>,
    tls: &PinnedTls,
    handshake_timeout: tokio::time::Duration,
) -> std::result::Result<PairedConnection, ConnectFailure> {
    let remote_addr = observed_remote_addr(&*connection);
    let local_ip = observed_local_ip(&*connection);
    let attempt_tls = tls
        .for_attempt()
        .map_err(|err| ConnectFailure::connection_failed(std::io::Error::other(err)))?;
    let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)
        .expect("the Serving identity's name is a TLS server name");
    let sign_ctx = SignContext::local().with_budget(handshake_timeout);
    let paired = tokio::time::timeout(
        handshake_timeout,
        pq_tls_connect_with_context(&attempt_tls.tls, server_name, connection, sign_ctx),
    )
    .await
    .map_err(|_| {
        ConnectFailure::connection_failed(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the Pairing's TLS handshake did not finish in time",
        ))
    })?
    .map_err(|err| ConnectFailure::from_peer_auth(attempt_tls.verifier.last_failure(), err))?;
    let server = AuthenticatedServerConnection::from_client_connection(
        paired.get_ref().1,
        &tls.expected_pin(),
    )
    .map_err(|err| {
        ConnectFailure::from_connection_auth(attempt_tls.verifier.last_failure(), err)
    })?;
    Ok(PairedConnection {
        stream: paired,
        server,
        remote_addr,
        local_ip,
    })
}

/// Hyper timer that pauses HTTP/2 keepalive PING sleeps while the app is
/// backgrounded, then resets to a fresh interval on foreground return so
/// backgrounded clients emit zero keepalive PING frames without closing
/// surviving primary connections (ADR-0123).
#[derive(Clone)]
struct PausableTimer {
    pause: Arc<crate::KeepalivePause>,
}

impl PausableTimer {
    fn new(pause: Arc<crate::KeepalivePause>) -> Self {
        Self { pause }
    }
}

struct PausableSleep {
    pause: Arc<crate::KeepalivePause>,
    sleep: Pin<Box<tokio::time::Sleep>>,
    duration: tokio::time::Duration,
    waiting_change: Option<Pin<Box<tokio::sync::futures::OwnedNotified>>>,
    was_paused: bool,
}

impl Future for PausableSleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        loop {
            if self.pause.is_paused() {
                self.was_paused = true;
                if self.waiting_change.is_none() {
                    let mut n = Box::pin(self.pause.notified_owned());
                    n.as_mut().enable();
                    self.waiting_change = Some(n);
                    if !self.pause.is_paused() {
                        self.waiting_change = None;
                        continue;
                    }
                }
                match self
                    .waiting_change
                    .as_mut()
                    .expect("waiting_change set")
                    .as_mut()
                    .poll(cx)
                {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(()) => {
                        self.waiting_change = None;
                        continue;
                    }
                }
            }

            self.waiting_change = None;
            if self.was_paused {
                self.was_paused = false;
                let next = tokio::time::Instant::now() + self.duration;
                self.sleep.as_mut().reset(next);
            }

            let mut n = Box::pin(self.pause.notified_owned());
            n.as_mut().enable();
            if self.pause.is_paused() {
                continue;
            }
            if n.as_mut().poll(cx).is_ready() {
                continue;
            }
            self.waiting_change = Some(n);

            match self.sleep.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    if self.pause.is_paused() {
                        continue;
                    }
                    self.waiting_change = None;
                    return Poll::Ready(());
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl hyper::rt::Sleep for PausableSleep {}

impl hyper::rt::Timer for PausableTimer {
    fn sleep(&self, duration: std::time::Duration) -> Pin<Box<dyn hyper::rt::Sleep>> {
        let was_paused = self.pause.is_paused();
        Box::pin(PausableSleep {
            pause: Arc::clone(&self.pause),
            sleep: Box::pin(tokio::time::sleep(duration)),
            duration,
            waiting_change: None,
            was_paused,
        })
    }

    fn sleep_until(&self, deadline: std::time::Instant) -> Pin<Box<dyn hyper::rt::Sleep>> {
        let now = std::time::Instant::now();
        let duration = deadline.saturating_duration_since(now);
        let was_paused = self.pause.is_paused();
        Box::pin(PausableSleep {
            pause: Arc::clone(&self.pause),
            sleep: Box::pin(tokio::time::sleep_until(tokio::time::Instant::from_std(
                deadline,
            ))),
            duration,
            waiting_change: None,
            was_paused,
        })
    }
}

async fn start_h2_carrier(
    paired: PairedConnection,
    keepalive: Keepalive,
    startup: tokio::time::Duration,
    keepalive_pause: Option<Arc<crate::KeepalivePause>>,
    kind: CarrierKind,
) -> std::result::Result<Carrier, ConnectFailure> {
    if paired.stream.get_ref().1.alpn_protocol() != Some(MULTIPLEXED) {
        return Err(ConnectFailure::connection_failed(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the Serving Server would not carry what is asked of it together",
        )));
    }
    let correlation_id = paired
        .stream
        .get_ref()
        .1
        .export_keying_material(
            [0u8; 16],
            shaman_protocol::CONNECTION_CORRELATION_EXPORTER_LABEL,
            Some(b""),
        )
        .ok()
        .map(|bytes| shaman_protocol::format_correlation_id(&bytes));
    let server = paired.server.clone();
    let remote_addr = paired.remote_addr;
    let local_ip = paired.local_ip;
    let (transport, liveness) = Liveness::watch(paired, Preface::of_server());
    // Given up, whatever it holds, unless it comes to stand.
    let unless_standing = GivenUpUnlessKept(Some(liveness.clone()));
    let mut client = http2::Builder::new(TokioExecutor::new());
    if let Some(pause) = keepalive_pause.clone() {
        client.timer(PausableTimer::new(pause));
    } else {
        client.timer(TokioTimer::new());
    }
    client
        .keep_alive_interval(keepalive.interval)
        .keep_alive_timeout(keepalive.timeout)
        .keep_alive_while_idle(true)
        .initial_stream_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .max_send_buf_size(STREAM_WINDOW as usize);
    let (sender, connection) =
        tokio::time::timeout(startup, client.handshake(TokioIo::new(transport)))
            .await
            .map_err(|_| {
                ConnectFailure::connection_failed(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "HTTP/2 over the connection did not begin in time",
                ))
            })?
            .map_err(|err| ConnectFailure::connection_failed(std::io::Error::other(err)))?;
    // The connection ends once nothing can ask over it any longer and
    // what it carries has ended, or as it fails, and its places close
    // with it, so nothing waits on one any longer.
    let places = Arc::new(tokio::sync::Semaphore::new(STREAMS_AT_ONCE as usize));
    let observation =
        CarrierObservation::new_http2_with_metadata(kind, remote_addr, local_ip, correlation_id);
    let closing = places.clone();
    let obs_close = observation.clone();
    tokio::spawn(async move {
        let _ = connection.await;
        closing.close();
        obs_close.mark_driver_closed();
    });
    // It stands once the Serving Server has begun HTTP/2 over it too, and
    // from then on is let go once the Serving Server is judged gone.
    liveness
        .begun_within(startup)
        .await
        .map_err(ConnectFailure::connection_failed)?;
    unless_standing.keep();
    let watched = liveness.clone();
    tokio::spawn(async move {
        watched
            .lost_pausable(startup, keepalive, keepalive_pause)
            .await
    });
    Ok(Carrier {
        sender: CarrierSender::Http2(sender),
        kind,
        places,
        standing: false,
        liveness: Some(liveness),
        server,
        verified_health: None,
        observation,
    })
}

/// Makes a way's connection as `connector` connects — dialled to a direct
/// way, or joined at a Relay way's Relay, with the pinned-key TLS run over
/// it — and has it carry HTTP/2, as the Serving Server agreed in that
/// handshake.
pub async fn make_connection(
    connector: WayConnector,
) -> std::result::Result<Carrier, ConnectFailure> {
    let mut interest = connector.interest.clone();
    let kind = match &connector.way {
        Way::Wsl { .. } => CarrierKind::Http2Wsl,
        Way::Relay(_) => CarrierKind::Http2Relay,
        Way::Direct(_) | Way::Hostname { .. } | Way::Unknown => CarrierKind::Http2Tcp,
    };
    let making = async {
        let paired = connector.connect().await?;
        start_h2_carrier(
            paired,
            connector.dialer.keepalive,
            connector.dialer.handshake_timeout,
            connector.dialer.keepalive_pause.clone(),
            kind,
        )
        .await
    };
    tokio::select! {
        biased;
        () = async { while interest.changed().await.is_ok() {} } => {
            Err(ConnectFailure::connection_failed(no_longer_wanted()))
        }
        made = making => made,
    }
}

/// How a connection to a Serving Server is made by one way: obtained from
/// the way, with the pinned-key PQ mTLS 1.3 run over it.
#[derive(Clone)]
pub struct WayConnector {
    pub way: Way,
    pub tls: PinnedTls,
    pub dialer: WayDialer,
    /// Ends once nothing wants the connection any longer.
    pub interest: watch::Receiver<()>,
}

impl WayConnector {
    /// A connection to the Serving Server by the way, the fresh pinned-key PQ
    /// mTLS 1.3 handshake done over it, made only for as long as it is wanted.
    ///
    /// Builds a dedicated [`PqPinnedServerVerifier`] for this single attempt
    /// so pin mismatch, unsupported strategy, and proof failures stay strictly
    /// local to this attempt and never leak through shared counters.
    pub async fn connect(&self) -> std::result::Result<PairedConnection, ConnectFailure> {
        let mut interest = self.interest.clone();
        let connecting = async {
            let connection =
                open_connection(&self.way, &self.dialer, Wanted(self.interest.clone()))
                    .await
                    .map_err(ConnectFailure::from_open_error)?;
            finish_pinned_tls(connection, &self.tls, self.dialer.handshake_timeout).await
        };
        // Letting go is heard first, so a connection whose interest has gone
        // makes no more progress, however much is ready to be made.
        tokio::select! {
            biased;
            () = async { while interest.changed().await.is_ok() {} } => {
                Err(ConnectFailure::connection_failed(no_longer_wanted()))
            }
            connected = connecting => connected,
        }
    }
}

/// What dials a Serving Server's ways: a direct way through the proxy named
/// for its address, where one is, and a Relay way through this Server's
/// Relays, to the Serving Server whose full 32-byte identity pin is `server`.
#[derive(Clone)]
pub struct WayDialer {
    pub proxies: DirectProxies,
    pub relays: GivenRelays,
    /// Host-only Hyper-V / vsock transport used for `Way::Wsl` connections.
    pub wsl: Arc<dyn WslTransport>,
    pub server: Fingerprint,
    /// How long the Pairing's TLS handshake over a connection a way gave may
    /// take before the way is given up, so a Serving Server — or a Relay
    /// carrying a join — that never finishes it holds nothing up.
    pub handshake_timeout: tokio::time::Duration,
    /// How long each new dial tries the direct ways alone before starting
    /// the Relay ways beside them.
    pub direct_head_start: tokio::time::Duration,
    /// How long, at least, requests riding a joined stream go between tries
    /// of the direct ways in the background.
    pub direct_retry_interval: tokio::time::Duration,
    /// How a way's connection makes sure the Serving Server still answers.
    pub keepalive: Keepalive,
    /// Eligibility policy enforced for direct `SocketAddr` ways.
    pub direct_address_policy: DirectAddressPolicy,
    /// Optional foreground/background pause gate for HTTP/2 idle PING
    /// keepalives and [`Liveness`] stall expiry (ADR-0123).
    pub keepalive_pause: Option<Arc<crate::KeepalivePause>>,
    /// Optional direct QUIC / HTTP/3 dialer, shared per-network/destination
    /// UDP suppression table, and network generation fence.
    pub direct_quic: DirectQuicConfig,
}

impl WayDialer {
    /// Whether a Remote's `way` is dialled: an eligible direct way under
    /// `direct_address_policy`, a WSL way only on Windows or inside WSL2 Linux,
    /// and a Relay way only at a Relay this Server's user has chosen by adding
    /// or pinning it. A Relay way at any other — one the Remote told of, say —
    /// is listed with the Remote, and nothing is asked of that Relay. Nor is it
    /// of one at an address no Relay is reached at, which a Pairing an earlier
    /// Shaman stored may hold a way through: the Pairing keeps the way, and its
    /// others are dialled.
    pub fn dials(&self, way: &Way) -> bool {
        match way {
            Way::Direct(address) => self.direct_address_policy.is_eligible_socket_addr(*address),
            Way::Hostname { host, port } => *port != 0 && DirectHostname::parse(host).is_ok(),
            Way::Wsl { .. } => self.wsl.can_dial(),
            Way::Relay(relay) => {
                canonical_relay(relay)
                    && self.relays.get().is_some_and(|relays| relays.chosen(relay))
            }
            Way::Unknown => false,
        }
    }
}

/// A connection to a Serving Server over which the pinned-key TLS has been
/// established, carrying the verified server identity proven by its handshake.
pub struct PairedConnection {
    pub stream: tokio_rustls::client::TlsStream<Box<dyn ByteStream>>,
    pub server: AuthenticatedServerConnection,
    /// Actual connected remote `SocketAddr` observed on an unproxied live
    /// socket, if known (`#1288`).
    pub remote_addr: Option<SocketAddr>,
    pub local_ip: Option<std::net::IpAddr>,
}

impl AsyncRead for PairedConnection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for PairedConnection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, buffer)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffers: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(context, buffers)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// How what was asked of a Serving Server over one way went.
pub enum WayAttempt<T> {
    Answered(T),
    TryNext,
    Rejected(PairingFailure),
}

/// Attempt-scoped failure facts collected across the ways tried for a single
/// [`first_answer`] call (or coalesced dial).
#[derive(Clone, Debug, Default)]
pub struct AttemptFailures {
    /// At least one attempt saw a valid identity with a different full pin.
    pub wrong_pin: bool,
    /// At least one `Way::Wsl` attempt saw a valid identity with a different
    /// full pin (scoped to WSL so a stale non-WSL direct address never trips
    /// WSL key-mismatch detection).
    pub wrong_pin_on_wsl: bool,
    /// At least one attempt saw a well-formed identity with an unsupported
    /// format, strategy, or algorithm.
    pub unsupported_strategy: bool,
    /// At least one attempt saw a damaged leaf or failed cryptographic proof.
    pub failed_proof: bool,
    /// Highest-precedence user-actionable Relay refusal seen across attempts.
    pub refused: Option<RelayRefusal>,
}

/// The primary failure cause when no way reached the Serving Server.
#[derive(Clone, Debug)]
pub enum PrimaryUnreached {
    /// A Relay refused the join for a user-actionable reason.
    RelayRefused(RelayRefusal),
    /// An endpoint presented an unrecognized newer identity format, strategy,
    /// or algorithm.
    UnsupportedStrategy,
    /// An endpoint presented a valid identity with a different full 32-byte pin.
    WrongPin,
    /// An endpoint presented a damaged leaf or failed cryptographic proof.
    FailedProof,
    /// Only generic transport/connection failures occurred.
    ConnectionFailed,
}

impl AttemptFailures {
    /// Records one failed connection attempt's classification for `way`.
    pub fn record(&mut self, way: &Way, kind: &AttemptFailure) {
        self.record_failure(matches!(way, Way::Wsl { .. }), kind);
    }

    /// Records one failed connection attempt's classification, marking
    /// `wrong_pin_on_wsl` only when the failing attempt ran over WSL.
    pub fn record_failure(&mut self, is_wsl: bool, kind: &AttemptFailure) {
        match kind {
            AttemptFailure::WrongPin { .. } => {
                self.wrong_pin = true;
                if is_wsl {
                    self.wrong_pin_on_wsl = true;
                }
            }
            AttemptFailure::UnsupportedStrategy(_) => self.unsupported_strategy = true,
            AttemptFailure::FailedProof => self.failed_proof = true,
            AttemptFailure::RelayRefused(refusal) => self.refused_also(Some(refusal.clone())),
            AttemptFailure::ConnectionFailed => {}
        }
    }

    /// Merges attempt-scoped failure facts from a coalesced dial into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.wrong_pin |= other.wrong_pin;
        self.wrong_pin_on_wsl |= other.wrong_pin_on_wsl;
        self.unsupported_strategy |= other.unsupported_strategy;
        self.failed_proof |= other.failed_proof;
        self.refused_also(other.refused.clone());
    }

    /// Selects the primary failure cause across all failed attempts, preferring
    /// an actionable Relay refusal over attempt-local identity failures so a
    /// stale direct address presenting another key does not hide a Relay remedy.
    pub fn primary(&self) -> PrimaryUnreached {
        if let Some(refusal) = self.actionable_relay_refusal() {
            PrimaryUnreached::RelayRefused(refusal.clone())
        } else if self.unsupported_strategy {
            PrimaryUnreached::UnsupportedStrategy
        } else if self.wrong_pin {
            PrimaryUnreached::WrongPin
        } else if self.failed_proof {
            PrimaryUnreached::FailedProof
        } else if let Some(refusal) = &self.refused {
            PrimaryUnreached::RelayRefused(refusal.clone())
        } else {
            PrimaryUnreached::ConnectionFailed
        }
    }

    fn actionable_relay_refusal(&self) -> Option<&RelayRefusal> {
        self.refused.as_ref().filter(|refusal| {
            matches!(
                refusal.code,
                SessionErrorCode::RelayLoginNeeded
                    | SessionErrorCode::RelayDifferentAccounts
                    | SessionErrorCode::RelayCapReached
            )
        })
    }

    /// Holds `refused` as why a Relay way was refused where nothing is held
    /// yet — or where it is more for the user to do themselves than what is
    /// held: a login, then logging in under one Account, before a cap the
    /// Relay's operator alone can lift — so that is what is said of a
    /// Serving Server no way reached, whichever way was dialled first.
    pub fn refused_also(&mut self, refused: Option<RelayRefusal>) {
        let Some(refused) = refused else {
            return;
        };
        let precedence = |refusal: &RelayRefusal| match refusal.code {
            SessionErrorCode::RelayLoginNeeded => 0,
            SessionErrorCode::RelayDifferentAccounts => 1,
            _ => 2,
        };
        if self
            .refused
            .as_ref()
            .is_none_or(|held| precedence(&refused) < precedence(held))
        {
            self.refused = Some(refused);
        }
    }
}

/// What has become of asking a Serving Server by its ways so far: the ways
/// that have failed it, not to be dialled again, and the attempt-scoped
/// failure facts observed across those ways.
#[derive(Default)]
pub struct Asked {
    pub failed: Vec<Way>,
    pub failures: AttemptFailures,
}

/// What a Serving Server answered over one proven connection.
pub struct Answered<T> {
    pub way: Way,
    /// Persistent direct endpoint key when `way` was a saved direct IP or
    /// hostname (never set for ephemeral LAN discovery matches, WSL, or Relay).
    pub direct_key: Option<DirectEndpointKey>,
    pub server: AuthenticatedServerConnection,
    pub observation: u64,
    pub value: T,
}

/// How asking a Serving Server by its ways came to nothing.
pub enum NoAnswer {
    /// The pinned Serving Server itself answered with a refusal over a proven
    /// connection.
    Refused(PairingFailure),
    /// Fresh-connection compatible authenticated `GET /health` on the exact
    /// connection returned authenticated 401 Unauthorized from the pinned
    /// Serving Server.
    Revoked {
        way: Way,
        server: AuthenticatedServerConnection,
        observation: u64,
    },
    /// Fresh-connection compatible authenticated `GET /health` on the exact
    /// connection returned an incompatible protocol version or 409 `Behind`.
    Incompatible {
        way: Way,
        behind: Behind,
        observation: u64,
    },
    /// A non-repeatable (`DeliveryPolicy::AtMostOnce`) request may have
    /// reached the serving server and its response was lost, so no other way
    /// was tried.
    Uncertain,
    /// No way reached the pinned Serving Server.
    Unreached(AttemptFailures),
}

/// Asks the Serving Server `client` reaches what `asking` makes, carried as
/// [`PairingHttpClient::carrier`] chooses from `ways`, judging each answer as
/// `judging` does, until a way answers or refuses: the winning way, its proven
/// [`AuthenticatedServerConnection`], its observation sequence number, and
/// what came of it. A way whose answer is judged one to try past is not
/// dialled again, and what went over a connection standing from before that
/// had ended meanwhile is asked again over another.
pub async fn first_answer<T, F, Fut>(
    client: &PairingHttpClient,
    ways: &[Way],
    asking: impl FnMut() -> Request<RequestBody>,
    judging: F,
) -> std::result::Result<Answered<T>, NoAnswer>
where
    F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
    Fut: Future<Output = WayAttempt<T>>,
{
    first_answer_with_policy(client, ways, DeliveryPolicy::Repeatable, asking, judging).await
}

/// Connects to one proven carrier from `ways` via [`PairingHttpClient::carrier`]
/// (racing eligible connections within budget without sending competing
/// requests), then delivers what `asking` builds on that single carrier under
/// `policy`.
///
/// Under [`DeliveryPolicy::AtMostOnce`], fallback to another way is permitted
/// only when delivery provably did not reach the wire (`!unanswered.delivered`).
/// Once the request may have reached the wire or any response header has
/// arrived, this function never falls back to another way and returns
/// [`NoAnswer::Uncertain`] instead of retrying.
pub async fn first_answer_with_policy<T, F, Fut>(
    client: &PairingHttpClient,
    ways: &[Way],
    policy: DeliveryPolicy,
    mut asking: impl FnMut() -> Request<RequestBody>,
    mut judging: F,
) -> std::result::Result<Answered<T>, NoAnswer>
where
    F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
    Fut: Future<Output = WayAttempt<T>>,
{
    let mut asked = Asked::default();
    while let Some((way, carrier)) = client.carrier(ways, &mut asked).await {
        let server = carrier.server.clone();
        let observation = client.next_observation();
        let answer = carrier.send(asking()).await;
        match &answer {
            Err(unanswered) if unanswered.stale => {
                debug_assert!(!unanswered.delivered);
                continue;
            }
            Err(unanswered)
                if policy.on_unanswered(unanswered.delivered)
                    == DeliveryDecision::OutcomeUncertain =>
            {
                return Err(NoAnswer::Uncertain);
            }
            _ => {}
        }
        let reached_server = answer.is_ok();
        match judging(answer).await {
            WayAttempt::Answered(value) => {
                return Ok(Answered {
                    way,
                    direct_key: None,
                    server,
                    observation,
                    value,
                });
            }
            WayAttempt::TryNext => {
                if reached_server && policy.on_lost_response() == DeliveryDecision::OutcomeUncertain
                {
                    return Err(NoAnswer::Uncertain);
                }
                asked.failed.push(way);
            }
            WayAttempt::Rejected(failure) => return Err(NoAnswer::Refused(failure)),
        }
    }
    Err(NoAnswer::Unreached(asked.failures))
}

/// Extracts the logical [`Way`] and persistent [`DirectEndpointKey`] (if any)
/// for a [`StagedDialWinner`].
pub fn staged_winner_identity(winner: &StagedDialWinner) -> (Way, Option<DirectEndpointKey>) {
    if let Some(lan_key) = winner.lan_candidate {
        return (Way::Direct(lan_key.tcp_socket_addr()), None);
    }
    match &winner.way {
        StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
            (Way::Direct(ip.tcp_socket_addr()), Some(ip.direct_key()))
        }
        StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
            let key = host.key();
            (
                Way::Hostname {
                    host: key.canonical_ascii,
                    port: key.ports.tcp.get(),
                },
                Some(host.direct_key()),
            )
        }
        StagedWay::Wsl { port } => (Way::Wsl { port: *port }, None),
        StagedWay::Relay(relay) => (Way::Relay(relay.clone()), None),
    }
}

/// Like [`first_answer_with_policy`], choosing carriers via
/// [`PairingHttpClient::carrier_staged`] so direct IPs, per-dial OS hostnames,
/// fresh interface-confined LAN matches, WSL, and Relays all use the shared
/// direct-dial scheduler.
#[allow(clippy::too_many_arguments)]
pub async fn first_answer_staged_with_policy<T, F, Fut>(
    client: &Arc<PairingHttpClient>,
    input: &StagedDialInput,
    resolver: &Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    policy: DeliveryPolicy,
    on_upgraded: Option<&ConnectionUpgradedHook>,
    asking: impl FnMut() -> Request<RequestBody>,
    judging: F,
) -> std::result::Result<Answered<T>, NoAnswer>
where
    F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
    Fut: Future<Output = WayAttempt<T>>,
{
    first_answer_staged_inner(
        client,
        input,
        resolver,
        limits,
        policy,
        true,
        on_upgraded,
        asking,
        judging,
        |_| None,
    )
    .await
}

/// Like [`first_answer_staged_with_policy`], for a `GET /health` probe itself:
/// a freshly dialed connection carries the caller's `GET /health` directly
/// without duplicating the probe, and is installed as standing only if
/// `keep_standing` returns the verified compatible [`PairingHealth`].
#[allow(clippy::too_many_arguments)]
pub async fn first_answer_staged_for_health<T, F, Fut>(
    client: &Arc<PairingHttpClient>,
    input: &StagedDialInput,
    resolver: &Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    asking: impl FnMut() -> Request<RequestBody>,
    judging: F,
    keep_standing: impl Fn(&T) -> Option<PairingHealth>,
) -> std::result::Result<Answered<T>, NoAnswer>
where
    F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
    Fut: Future<Output = WayAttempt<T>>,
{
    first_answer_staged_inner(
        client,
        input,
        resolver,
        limits,
        DeliveryPolicy::Repeatable,
        false,
        None,
        asking,
        judging,
        keep_standing,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn first_answer_staged_inner<T, F, Fut>(
    client: &Arc<PairingHttpClient>,
    input: &StagedDialInput,
    resolver: &Arc<dyn HostResolver>,
    limits: DirectDialLimits,
    policy: DeliveryPolicy,
    require_health: bool,
    on_upgraded: Option<&ConnectionUpgradedHook>,
    mut asking: impl FnMut() -> Request<RequestBody>,
    mut judging: F,
    keep_standing: impl Fn(&T) -> Option<PairingHealth>,
) -> std::result::Result<Answered<T>, NoAnswer>
where
    F: FnMut(std::result::Result<Answer, Unanswered>) -> Fut,
    Fut: Future<Output = WayAttempt<T>>,
{
    let mut asked = Asked::default();
    loop {
        let picked = match client
            .carrier_staged(
                input,
                resolver,
                limits,
                &mut asked,
                require_health,
                on_upgraded,
            )
            .await
        {
            Ok(Some(picked)) => picked,
            Ok(None) => return Err(NoAnswer::Unreached(asked.failures)),
            Err(CarrierHealthRejection::Revoked {
                way,
                server,
                observation,
            }) => {
                return Err(NoAnswer::Revoked {
                    way,
                    server,
                    observation,
                });
            }
            Err(CarrierHealthRejection::Incompatible {
                way,
                behind,
                observation,
            }) => {
                return Err(NoAnswer::Incompatible {
                    way,
                    behind,
                    observation,
                });
            }
        };
        let (way, direct_key, carrier, pending_install) = picked;
        let server = carrier.server.clone();
        let observation = client.next_observation();
        let answer = carrier.send(asking()).await;
        match &answer {
            Err(unanswered) if unanswered.stale => {
                debug_assert!(!unanswered.delivered);
                if let Some(winner) = pending_install {
                    winner.carrier.give_up();
                }
                continue;
            }
            Err(unanswered)
                if policy.on_unanswered(unanswered.delivered)
                    == DeliveryDecision::OutcomeUncertain =>
            {
                if let Some(winner) = pending_install {
                    winner.carrier.give_up();
                }
                return Err(NoAnswer::Uncertain);
            }
            _ => {}
        }
        let reached_server = answer.is_ok();
        match judging(answer).await {
            WayAttempt::Answered(value) => {
                if let Some(mut winner) = pending_install {
                    if let Some(health) = keep_standing(&value) {
                        winner.carrier.verified_health = Some(Arc::new(health));
                        let _ = client.install_staged_winner(winner);
                    } else {
                        winner.carrier.give_up();
                    }
                }
                return Ok(Answered {
                    way,
                    direct_key,
                    server,
                    observation,
                    value,
                });
            }
            WayAttempt::TryNext => {
                if let Some(winner) = pending_install {
                    winner.carrier.give_up();
                }
                if reached_server && policy.on_lost_response() == DeliveryDecision::OutcomeUncertain
                {
                    return Err(NoAnswer::Uncertain);
                }
                asked.failed.push(way);
            }
            WayAttempt::Rejected(failure) => {
                if let Some(winner) = pending_install {
                    winner.carrier.give_up();
                }
                return Err(NoAnswer::Refused(failure));
            }
        }
    }
}

fn filter_staged_input_for_asked(input: &StagedDialInput, failed: &[Way]) -> StagedDialInput {
    if failed.is_empty() {
        return input.clone();
    }
    let keep_direct = |direct: &StagedDirectWay| match direct {
        StagedDirectWay::Ip(ip) => !failed.contains(&Way::Direct(ip.tcp_socket_addr())),
        StagedDirectWay::Hostname(host) => !failed.iter().any(|way| {
            matches!(
                way,
                Way::Hostname { host: failed_host, port }
                    if *port == host.ports.tcp.get()
                        && failed_host.eq_ignore_ascii_case(host.host.canonical_ascii())
            )
        }),
    };
    StagedDialInput {
        wsl_ports: input
            .wsl_ports
            .iter()
            .copied()
            .filter(|port| !failed.contains(&Way::Wsl { port: *port }))
            .collect(),
        recent_direct: input
            .recent_direct
            .iter()
            .filter(|direct| keep_direct(direct))
            .cloned()
            .collect(),
        lan_candidates: input
            .lan_candidates
            .iter()
            .filter(|cand| !failed.contains(&Way::Direct(cand.tcp_socket_addr())))
            .cloned()
            .collect(),
        unproven_direct: input
            .unproven_direct
            .iter()
            .filter(|direct| keep_direct(direct))
            .cloned()
            .collect(),
        relays: input
            .relays
            .iter()
            .filter(|relay| !failed.contains(&Way::Relay((*relay).clone())))
            .cloned()
            .collect(),
        allow_unchosen_relays: input.allow_unchosen_relays,
    }
}

pub fn paired_http_client(
    server_pin: Fingerprint,
    identity: &IdentityMaterial,
    enrollment_token: Option<&InviteToken>,
    dialer: WayDialer,
) -> Result<PairingHttpClient> {
    Ok(PairingHttpClient::asking_over(
        PinnedTls::new(server_pin, identity, enrollment_token)?,
        dialer,
    ))
}

/// One connection attempt's private TLS connector and pinned server verifier.
pub struct AttemptTls {
    pub tls: TlsConnector,
    pub verifier: Arc<PqPinnedServerVerifier>,
}

/// The pinned-key PQ mTLS 1.3 factory a Serving Server is asked through,
/// presenting an RFC 9925 unsigned leaf. Each connection attempt builds a
/// fresh `TlsConnector` with its own [`PqPinnedServerVerifier`] and signs
/// anew: no TLS resumption, no tickets, and no shared verifier counters across
/// attempts (ADR-0108, ADR-0115).
#[derive(Clone)]
pub struct PinnedTls {
    expected_pin: Fingerprint,
    identity: IdentityMaterial,
    enrollment_token: Option<InviteToken>,
    client_cert: Arc<dyn ResolvesClientCert>,
}

impl PinnedTls {
    /// The PQ mTLS 1.3 factory pinning `server_pin`, proving `identity`,
    /// carrying `enrollment_token` in the unsigned client leaf CN when enrolling.
    pub fn new(
        server_pin: Fingerprint,
        identity: &IdentityMaterial,
        enrollment_token: Option<&InviteToken>,
    ) -> Result<Self> {
        let client_cert: Arc<dyn ResolvesClientCert> = Arc::new(SingleCertAndKey::from(
            certified_client_leaf(&identity.signer, enrollment_token),
        ));
        let tls = Self {
            expected_pin: server_pin,
            identity: identity.clone(),
            enrollment_token: enrollment_token.cloned(),
            client_cert,
        };
        let _ = tls.for_attempt()?;
        Ok(tls)
    }

    /// The full 32-byte Serving Server identity pin enforced by every attempt.
    pub const fn expected_pin(&self) -> Fingerprint {
        self.expected_pin
    }

    /// Local client identity material used for fresh mutual TLS 1.3 proof.
    pub fn identity(&self) -> &IdentityMaterial {
        &self.identity
    }

    /// Single-use enrolment token carried in the client leaf CN when enrolling.
    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.enrollment_token.as_ref()
    }

    /// Builds a fresh `TlsConnector` paired with a private, attempt-scoped
    /// [`PqPinnedServerVerifier`] for one connection attempt.
    pub fn for_attempt(&self) -> Result<AttemptTls> {
        let pq = pq_client_config_with_resolver(
            self.expected_pin,
            self.client_cert.clone(),
            vec![MULTIPLEXED.to_vec()],
        )?;
        Ok(AttemptTls {
            tls: TlsConnector::from(pq.config),
            verifier: pq.verifier,
        })
    }
}

impl PairingHttpClient {
    /// The client asking over `tls`, dialling as `dialer` does.
    pub fn asking_over(tls: PinnedTls, dialer: WayDialer) -> Self {
        Self {
            tls,
            dialer,
            health_protocol: None,
            over_ways: StdMutex::default(),
            standing_direct_hostname: Arc::default(),
            standing_direct_lan: Arc::default(),
            suspended_lan_probe: Arc::default(),
            direct_attempt_permits: StdMutex::new((
                MAX_CONCURRENT_DIRECT_ATTEMPTS,
                Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_DIRECT_ATTEMPTS)),
            )),
            in_flight_dial: Arc::default(),
            in_flight_staged_dial: Arc::default(),
            remote_dials_started: AtomicU64::default(),
            remote_dials_coalesced: AtomicU64::default(),
            interest: watch::Sender::new(()),
            direct_retry: Arc::default(),
            direct_quic_upgrade: Arc::default(),
            demand_allows_upgrades: Arc::new(AtomicBool::new(true)),
            carrier_installed: watch::Sender::new(()),
            relay_upgrade: StdMutex::default(),
            changed_offer_retry: Arc::default(),
            late_upgrade: Arc::default(),
            direct_retries_started: AtomicU64::default(),
            direct_retries_coalesced: AtomicU64::default(),
            following: watch::Sender::new(Following::Unfollowed),
            pairing_feed: StdMutex::default(),
            answers: AtomicU64::default(),
            observations: Arc::new(AtomicU64::new(0)),
            generation: 0,
            low_data_mode: Arc::default(),
            backgrounded: Arc::default(),
            active_work_path: StdMutex::new(None),
            connectivity_observer: None,
            tracked_connections: StdMutex::default(),
            connection_change_notifier: None,
        }
    }
}

pub(crate) enum CheckedHealth {
    Healthy(Box<PairingHealth>),
    AnsweredNoHealth,
    Revoked(AuthenticatedServerConnection),
    Incompatible(Behind),
    GivenUp,
    Abandoned,
    NoneStanding,
}

async fn decode_enrollment_response(response: Answer, policy: DeliveryPolicy) -> PairingFailure {
    let status = response.status();
    match small_answer::<SessionError>(response).await {
        Some(error) => PairingFailure::said_by_the_other(error.code, error.message),
        None => match policy.on_lost_response() {
            DeliveryDecision::OutcomeUncertain => enrollment_outcome_unknown(),
            DeliveryDecision::FallbackAllowed => PairingFailure::said_by_the_other(
                SessionErrorCode::PairingConnectionFailed,
                format!("Serving server refused enrollment with HTTP {status}"),
            ),
        },
    }
}

/// Deterministic real PQ mTLS 1.3 + HTTP/2 enrolment server fixture for
/// regression tests across `shaman-pairing` and `shaman-thin-client`.
///
/// Tracks connections, `Prepare`, `Commit`, and `/health` calls independently,
/// verifies the token exclusively from the authenticated client RFC 9925 leaf
/// CommonName, spends tokens atomically on `Commit`, and supports injecting a
/// lost reply immediately after atomic spend.
#[cfg(any(test, feature = "test-support"))]
pub mod test_enrollment_stand_in {
    use std::{
        collections::HashSet,
        net::SocketAddr,
        sync::{
            Arc, Mutex as StdMutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
    };

    use bytes::Bytes;
    use http::{Request, StatusCode, header};
    use http_body_util::{BodyExt as _, Full};
    use hyper::body::Incoming;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use shaman_identity::{CanonicalIdentity, Fingerprint};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use crate::{
        EnrollmentPhase, EnrollmentRequest, EnrollmentResponse, IdentityMaterial, MULTIPLEXED,
        PairingHealth, PairingProtocol,
        invite_v2::{InviteToken, InviteV2},
        pq::{AuthenticatedPeerConnection, ClientEligibility, pq_server_config},
        protocol::{PeerGrantPreset, SessionError, SessionErrorCode, Way},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum TokenStatus {
        Outstanding,
        Spent,
        Superseded,
        Expired,
    }

    struct IssuedInvite {
        token: InviteToken,
        status: TokenStatus,
    }

    #[derive(Default)]
    struct LedgerState {
        invites: Vec<IssuedInvite>,
        enrolled_peers: HashSet<Fingerprint>,
    }

    struct SharedState {
        hostname: String,
        protocol: PairingProtocol,
        discovery_secret: crate::discovery::DiscoverySecret,
        ledger: StdMutex<LedgerState>,
        drop_reply_after_spend: AtomicBool,
        connections: AtomicU64,
        prepares: AtomicU64,
        commits: AtomicU64,
        health_checks: AtomicU64,
    }

    struct StandInEligibility(Arc<SharedState>);

    impl std::fmt::Debug for StandInEligibility {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StandInEligibility").finish_non_exhaustive()
        }
    }

    impl ClientEligibility for StandInEligibility {
        fn is_eligible(
            &self,
            identity: &CanonicalIdentity,
            enrollment_token: Option<&InviteToken>,
        ) -> bool {
            let ledger = self
                .0
                .ledger
                .lock()
                .expect("stand-in ledger lock is not poisoned");
            if ledger.enrolled_peers.contains(&identity.fingerprint()) {
                return true;
            }
            enrollment_token
                .is_some_and(|token| ledger.invites.iter().any(|issued| issued.token == *token))
        }
    }

    /// Running real PQ mTLS 1.3 + HTTP/2 stand-in server with two loopback
    /// listener addresses sharing one authoritative invite ledger.
    pub struct EnrollmentStandIn {
        identity: IdentityMaterial,
        primary_addr: SocketAddr,
        backup_addr: SocketAddr,
        state: Arc<SharedState>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    impl EnrollmentStandIn {
        /// Starts a stand-in serving server on two loopback addresses sharing
        /// one invite ledger and identity key.
        pub async fn start(hostname: impl Into<String>) -> Self {
            let identity = IdentityMaterial::fresh();
            let state = Arc::new(SharedState {
                hostname: hostname.into(),
                protocol: PairingProtocol::CURRENT,
                discovery_secret: crate::discovery::DiscoverySecret::generate()
                    .expect("generate stand-in discovery secret"),
                ledger: StdMutex::default(),
                drop_reply_after_spend: AtomicBool::new(false),
                connections: AtomicU64::new(0),
                prepares: AtomicU64::new(0),
                commits: AtomicU64::new(0),
                health_checks: AtomicU64::new(0),
            });
            let pq = pq_server_config(
                &identity.signer,
                Arc::new(StandInEligibility(Arc::clone(&state))),
                vec![MULTIPLEXED.to_vec()],
                false,
            )
            .expect("build stand-in PQ server config");
            let acceptor = TlsAcceptor::from(pq.config);
            let (primary_addr, primary_task) =
                spawn_listener(acceptor.clone(), Arc::clone(&state)).await;
            let (backup_addr, backup_task) = spawn_listener(acceptor, Arc::clone(&state)).await;
            Self {
                identity,
                primary_addr,
                backup_addr,
                state,
                tasks: vec![primary_task, backup_task],
            }
        }

        pub fn primary_addr(&self) -> SocketAddr {
            self.primary_addr
        }

        pub fn backup_addr(&self) -> SocketAddr {
            self.backup_addr
        }

        pub fn pin(&self) -> Fingerprint {
            self.identity.fingerprint()
        }

        pub fn identity(&self) -> &IdentityMaterial {
            &self.identity
        }

        /// Issues a fresh v2 invite offering `ways`, superseding any previously
        /// outstanding invite.
        pub fn issue_invite(&self, ways: Vec<Way>) -> (crate::ParsedInvite, String) {
            let token = crate::new_token();
            {
                let mut ledger = self
                    .state
                    .ledger
                    .lock()
                    .expect("stand-in ledger lock is not poisoned");
                for issued in &mut ledger.invites {
                    if issued.status == TokenStatus::Outstanding {
                        issued.status = TokenStatus::Superseded;
                    }
                }
                ledger.invites.push(IssuedInvite {
                    token: token.clone(),
                    status: TokenStatus::Outstanding,
                });
            }
            let v2 = InviteV2 {
                serving_pin: self.identity.fingerprint(),
                token: token.clone(),
                hostname: self.state.hostname.clone(),
                ways: ways.clone(),
            };
            let encoded = crate::invite_v2::encode_invite_v2_with_policy(
                &v2,
                crate::DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .expect("encode stand-in invite")
            .0;
            let parsed = crate::ParsedInvite {
                staged_ways: ways
                    .iter()
                    .filter_map(crate::way_to_default_staged_way)
                    .collect(),
                ways,
                server_pin: self.identity.fingerprint(),
                token,
                hostname: self.state.hostname.clone(),
            };
            (parsed, encoded)
        }

        /// Marks `token` as expired in the ledger.
        pub fn expire_token(&self, token: &InviteToken) {
            let mut ledger = self
                .state
                .ledger
                .lock()
                .expect("stand-in ledger lock is not poisoned");
            if let Some(issued) = ledger.invites.iter_mut().find(|i| i.token == *token) {
                issued.status = TokenStatus::Expired;
            }
        }

        /// Controls whether `Commit` drops the HTTP/2 connection immediately
        /// after atomically spending the token and enrolling the peer.
        pub fn set_drop_reply_after_spend(&self, drop_reply: bool) {
            self.state
                .drop_reply_after_spend
                .store(drop_reply, Ordering::Release);
        }

        pub fn connections(&self) -> u64 {
            self.state.connections.load(Ordering::Acquire)
        }

        pub fn prepares(&self) -> u64 {
            self.state.prepares.load(Ordering::Acquire)
        }

        pub fn commits(&self) -> u64 {
            self.state.commits.load(Ordering::Acquire)
        }

        pub fn health_checks(&self) -> u64 {
            self.state.health_checks.load(Ordering::Acquire)
        }

        pub fn reset_counters(&self) {
            self.state.connections.store(0, Ordering::Release);
            self.state.prepares.store(0, Ordering::Release);
            self.state.commits.store(0, Ordering::Release);
            self.state.health_checks.store(0, Ordering::Release);
        }

        pub fn is_token_spent(&self, token: &InviteToken) -> bool {
            self.state
                .ledger
                .lock()
                .expect("stand-in ledger lock is not poisoned")
                .invites
                .iter()
                .any(|i| i.token == *token && i.status == TokenStatus::Spent)
        }

        pub fn enrolled_peer_count(&self) -> usize {
            self.state
                .ledger
                .lock()
                .expect("stand-in ledger lock is not poisoned")
                .enrolled_peers
                .len()
        }
    }

    impl Drop for EnrollmentStandIn {
        fn drop(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }
    }

    async fn spawn_listener(
        acceptor: TlsAcceptor,
        state: Arc<SharedState>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind stand-in listener");
        let addr = listener.local_addr().expect("read stand-in addr");
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let Ok(stream) = acceptor.accept(socket).await else {
                        return;
                    };
                    let Ok(conn) = AuthenticatedPeerConnection::from_server_connection(
                        stream.get_ref().1,
                        false,
                    ) else {
                        return;
                    };
                    state.connections.fetch_add(1, Ordering::AcqRel);
                    let drop_now = Arc::new(tokio::sync::Notify::new());
                    let drop_signal = Arc::clone(&drop_now);
                    let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                        let state = Arc::clone(&state);
                        let conn = conn.clone();
                        let drop_signal = Arc::clone(&drop_signal);
                        async move {
                            let path = req.uri().path().to_owned();
                            let body = req
                                .into_body()
                                .collect()
                                .await
                                .map(|c| c.to_bytes())
                                .unwrap_or_default();
                            if path == "/health" {
                                state.health_checks.fetch_add(1, Ordering::AcqRel);
                                let enrolled = state
                                    .ledger
                                    .lock()
                                    .expect("stand-in ledger lock")
                                    .enrolled_peers
                                    .contains(&conn.fingerprint());
                                if !enrolled {
                                    return Ok::<_, std::convert::Infallible>(
                                        http::Response::builder()
                                            .status(StatusCode::UNAUTHORIZED)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    );
                                }
                                let health = PairingHealth {
                                    protocol_version: state.protocol.version,
                                    host: None,
                                    grant: PeerGrantPreset::Full.grant().into(),
                                    transport_support: crate::TransportSupport::empty(),
                                };
                                return Ok(json_response(StatusCode::OK, &health));
                            }
                            if path != "/v1/pairing/enroll" {
                                return Ok(http::Response::builder()
                                    .status(StatusCode::NOT_FOUND)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap());
                            }
                            let Ok(enroll) = serde_json::from_slice::<EnrollmentRequest>(&body)
                            else {
                                return Ok(error_response(
                                    StatusCode::BAD_REQUEST,
                                    SessionErrorCode::InvalidInvite,
                                    "malformed enrollment request",
                                ));
                            };
                            let Some(token) = conn.enrollment_token() else {
                                return Ok(error_response(
                                    StatusCode::UNAUTHORIZED,
                                    SessionErrorCode::InviteSpent,
                                    "Invite token is missing from client authentication",
                                ));
                            };
                            match enroll.phase {
                                EnrollmentPhase::Prepare => {
                                    state.prepares.fetch_add(1, Ordering::AcqRel);
                                }
                                EnrollmentPhase::Commit => {
                                    state.commits.fetch_add(1, Ordering::AcqRel);
                                }
                            }
                            let outcome = {
                                let mut ledger = state.ledger.lock().expect("stand-in ledger lock");
                                let Some(issued) =
                                    ledger.invites.iter_mut().find(|i| i.token == *token)
                                else {
                                    return Ok(error_response(
                                        StatusCode::GONE,
                                        SessionErrorCode::InviteSpent,
                                        "Invite token is unknown or already discarded",
                                    ));
                                };
                                match issued.status {
                                    TokenStatus::Superseded => {
                                        return Ok(error_response(
                                            StatusCode::GONE,
                                            SessionErrorCode::InviteSuperseded,
                                            "Invite was superseded by a newer Invite",
                                        ));
                                    }
                                    TokenStatus::Spent => {
                                        return Ok(error_response(
                                            StatusCode::GONE,
                                            SessionErrorCode::InviteSpent,
                                            "Invite has already been spent",
                                        ));
                                    }
                                    TokenStatus::Expired => {
                                        return Ok(error_response(
                                            StatusCode::GONE,
                                            SessionErrorCode::InviteExpired,
                                            "Invite has expired",
                                        ));
                                    }
                                    TokenStatus::Outstanding => {}
                                }
                                if matches!(enroll.phase, EnrollmentPhase::Commit) {
                                    issued.status = TokenStatus::Spent;
                                    ledger.enrolled_peers.insert(conn.fingerprint());
                                    true
                                } else {
                                    false
                                }
                            };
                            if outcome && state.drop_reply_after_spend.load(Ordering::Acquire) {
                                drop_signal.notify_one();
                                std::future::pending::<()>().await;
                            }
                            let resp = if matches!(enroll.phase, EnrollmentPhase::Commit) {
                                EnrollmentResponse::commit(
                                    state.hostname.clone(),
                                    state.protocol.version,
                                    PeerGrantPreset::Full.grant().into(),
                                    Some(state.discovery_secret.clone()),
                                )
                            } else {
                                EnrollmentResponse::prepare(
                                    state.hostname.clone(),
                                    state.protocol.version,
                                    PeerGrantPreset::Full.grant().into(),
                                )
                            };
                            Ok(json_response(StatusCode::OK, &resp))
                        }
                    });
                    let serving = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service);
                    tokio::select! {
                        _ = serving => {}
                        () = drop_now.notified() => {}
                    }
                });
            }
        });
        (addr, task)
    }

    fn json_response(
        status: StatusCode,
        value: &impl serde::Serialize,
    ) -> http::Response<Full<Bytes>> {
        let body = serde_json::to_vec(value).expect("encode JSON response");
        http::Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    }

    fn error_response(
        status: StatusCode,
        code: SessionErrorCode,
        message: &str,
    ) -> http::Response<Full<Bytes>> {
        json_response(status, &SessionError::new(code, message))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use http_body_util::BodyExt;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::{
        super::{RelayJoin, RelayWays, redeemer::judge_carried},
        *,
    };

    /// Relays that count the joins asked of them and make each at once, its
    /// far end held, so a join asked is a join made.
    #[derive(Default)]
    struct CountingRelays {
        asked: AtomicU64,
        far_ends: StdMutex<Vec<tokio::io::DuplexStream>>,
    }

    impl RelayWays for CountingRelays {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
            self.asked.fetch_add(1, Ordering::AcqRel);
            let (near, far) = tokio::io::duplex(64 * 1024);
            self.far_ends.lock().unwrap().push(far);
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// A connection begun for interest since let go asks nothing of its way,
    /// though the way would answer at once: letting go wins over whatever
    /// progress is ready to be made. Each attempt is a fresh chance for the
    /// two to be taken in either order.
    #[tokio::test]
    async fn no_join_is_asked_for_interest_let_go_though_the_relay_would_join_at_once() {
        let identity = IdentityMaterial::fresh();
        let relays = Arc::new(CountingRelays::default());
        let given = GivenRelays::default();
        let _ = given.set(relays.clone());
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: identity.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(60),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: Keepalive {
                interval: tokio::time::Duration::from_secs(15),
                timeout: tokio::time::Duration::from_secs(30),
            },
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let interest = client.interest.subscribe();
        let way = Way::Relay("https://relay.invalid".to_owned());
        let connector = WayConnector {
            way,
            tls: client.tls.clone(),
            dialer: client.dialer.clone(),
            interest,
        };
        drop(client);

        for _ in 0..64 {
            let connected = connector.connect().await;
            assert_eq!(
                connected.err().map(|error| error.io_kind()),
                Some(std::io::ErrorKind::Interrupted)
            );
            let joined = make_connection(connector.clone()).await;
            assert_eq!(
                joined.err().map(|error| error.io_kind()),
                Some(std::io::ErrorKind::Interrupted),
                "a joined stream begun for interest let go asks nothing either"
            );
        }
        assert_eq!(
            relays.asked.load(Ordering::Acquire),
            0,
            "no join is asked once nothing is asked of the Serving Server"
        );
    }

    #[derive(Debug)]
    struct AllowAnyClient;

    impl crate::pq::ClientEligibility for AllowAnyClient {
        fn is_eligible(
            &self,
            _identity: &CanonicalIdentity,
            _enrollment_token: Option<&InviteToken>,
        ) -> bool {
            true
        }
    }

    /// What accepts the pinned-key PQ mTLS 1.3 a stand-in Serving Server
    /// holding `identity` runs, agreeing HTTP/2 with whoever asks for it.
    fn standing_in(identity: &IdentityMaterial) -> TlsAcceptor {
        let pq = crate::pq::pq_server_config(
            &identity.signer,
            Arc::new(AllowAnyClient),
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        TlsAcceptor::from(pq.config)
    }

    /// A relay fixture whose serving server completes pinned TLS without
    /// sending an HTTP/2 preface. It can stay silent or signal EOF immediately.
    struct SilentServing {
        tls: TlsAcceptor,
        hangs_up: bool,
    }

    impl RelayWays for SilentServing {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
            let (near, far) = tokio::io::duplex(64 * 1024);
            let (tls, hangs_up) = (self.tls.clone(), self.hangs_up);
            tokio::spawn(async move {
                let mut accepted = tls.accept(far).await.expect("accept paired TLS");
                if hangs_up {
                    // Keep the read side open so the client's preface write
                    // cannot race a dropped duplex stream and fail with BrokenPipe.
                    tokio::io::AsyncWriteExt::shutdown(&mut accepted)
                        .await
                        .expect("close the server's sending side");
                }
                std::future::pending::<()>().await;
            });
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// What dials the Serving Server whose identity is `identity` through
    /// `relays`, each handshake given `handshake_timeout`.
    fn dialling(
        identity: &IdentityMaterial,
        relays: Arc<dyn RelayWays>,
        handshake_timeout: tokio::time::Duration,
    ) -> WayDialer {
        let given = GivenRelays::default();
        let _ = given.set(relays);
        WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: identity.fingerprint(),
            handshake_timeout,
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: Keepalive {
                interval: tokio::time::Duration::from_secs(15),
                timeout: tokio::time::Duration::from_secs(30),
            },
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        }
    }

    /// A joined stream whose Serving Server finishes the pinned-key TLS
    /// handshake and then never begins HTTP/2 is given up within the
    /// handshake timeout, rather than stood on until its keepalive gives up.
    #[tokio::test]
    async fn a_joined_stream_whose_serving_server_never_begins_http2_is_given_up_in_time() {
        let identity = IdentityMaterial::fresh();
        let relays = Arc::new(SilentServing {
            tls: standing_in(&identity),
            hangs_up: false,
        });
        let dialer = dialling(&identity, relays, tokio::time::Duration::from_millis(100));
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let connector = client.connector(&Way::Relay("https://relay.invalid".to_owned()));

        let joined = tokio::time::timeout(
            tokio::time::Duration::from_secs(5),
            make_connection(connector),
        )
        .await
        .expect("the joined stream is settled long before its keepalive would give it up");
        assert_eq!(
            joined.err().map(|error| error.io_kind()),
            Some(std::io::ErrorKind::TimedOut),
            "a joined stream over which HTTP/2 never begins does not stand"
        );
    }

    /// A connection that ends once the pinned-key TLS is done and before
    /// HTTP/2 begins, as one to a Serving Server stopping just then does, is
    /// given up as it ends: whatever else is asked by its way waits on it, and
    /// would otherwise wait out the handshake timeout though the Serving
    /// Server were long back.
    #[tokio::test]
    async fn a_connection_that_ends_before_http2_begins_over_it_holds_nothing_up() {
        let identity = IdentityMaterial::fresh();
        let relays = Arc::new(SilentServing {
            tls: standing_in(&identity),
            hangs_up: true,
        });
        let dialer = dialling(&identity, relays, tokio::time::Duration::from_secs(3600));
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let connector = client.connector(&Way::Relay("https://relay.invalid".to_owned()));

        let joined = tokio::time::timeout(
            tokio::time::Duration::from_secs(5),
            make_connection(connector),
        )
        .await
        .expect("it is settled as it ends, and not by any timeout");
        let error = joined.err();
        assert_eq!(
            error.as_ref().map(ConnectFailure::io_kind),
            Some(std::io::ErrorKind::ConnectionAborted),
            "the connection should have ended before HTTP/2 began, got {error:?}"
        );
    }

    /// A transport that, once shut, takes nothing in and gives nothing out,
    /// though it stays open — as a Relay or a proxy that stops reading while
    /// its own end goes on answering, its window closed, would.
    struct Valve<S> {
        inner: S,
        shut: Arc<AtomicBool>,
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Valve<S> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_read(context, buffer)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Valve<S> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_write(context, buffer)
        }

        fn poll_flush(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_flush(context)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.shut.load(Ordering::Acquire) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_shutdown(context)
        }
    }

    /// How the two Servers on a connection make sure of each other in a test.
    const TEST_KEEPALIVE: Keepalive = Keepalive {
        interval: tokio::time::Duration::from_millis(50),
        timeout: tokio::time::Duration::from_millis(200),
    };

    /// A transport that says when it has been let go.
    struct Noticed<S> {
        inner: S,
        let_go: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl<S> Drop for Noticed<S> {
        fn drop(&mut self) {
            if let Some(let_go) = self.let_go.take() {
                let _ = let_go.send(());
            }
        }
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Noticed<S> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_read(context, buffer)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Noticed<S> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(context, buffer)
        }

        fn poll_flush(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(context)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            context: &mut TaskContext<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(context)
        }
    }

    /// Relays that join this Server, once, to a stand-in Serving Server that
    /// begins HTTP/2 as `tls` accepts it and then answers nothing, behind a
    /// valve the test shuts; the join says when it is let go.
    struct ValvedServing {
        tls: TlsAcceptor,
        shut: Arc<AtomicBool>,
        let_go: StdMutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl RelayWays for ValvedServing {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
            let (near, far) = tokio::io::duplex(64 * 1024);
            let (tls, far) = (
                self.tls.clone(),
                Valve {
                    inner: far,
                    shut: self.shut.clone(),
                },
            );
            tokio::spawn(async move {
                let Ok(accepted) = tls.accept(far).await else {
                    return;
                };
                let answering = hyper::service::service_fn(|_: Request<Incoming>| {
                    std::future::pending::<
                        std::result::Result<http::Response<RequestBody>, std::convert::Infallible>,
                    >()
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(accepted), answering)
                    .await;
            });
            let near = Noticed {
                inner: near,
                let_go: self.let_go.lock().unwrap().take(),
            };
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// The redeeming side of a joined stream lets its transport go once the
    /// Serving Server has fallen silent, though what it was sending — an
    /// upload, filling everything on the way — can never be flushed, as the
    /// Serving side does.
    #[tokio::test]
    async fn a_joined_stream_the_redeeming_side_cannot_flush_is_let_go_once_judged_gone() {
        let identity = IdentityMaterial::fresh();
        let shut = Arc::new(AtomicBool::new(false));
        let (let_go, transport_let_go) = tokio::sync::oneshot::channel();
        let relays = Arc::new(ValvedServing {
            tls: standing_in(&identity),
            shut: shut.clone(),
            let_go: StdMutex::new(Some(let_go)),
        });
        let mut dialer = dialling(&identity, relays, tokio::time::Duration::from_secs(5));
        dialer.keepalive = TEST_KEEPALIVE;
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let connector = client.connector(&Way::Relay("https://relay.invalid".to_owned()));
        let Carrier { sender, .. } = make_connection(connector)
            .await
            .expect("the joined stream stands");
        let CarrierSender::Http2(mut sender) = sender else {
            panic!("expected HTTP/2 carrier for relay stream");
        };

        shut.store(true, Ordering::Release);
        let _uploading = tokio::spawn(
            sender.send_request(
                Request::post("https://shaman-server/v1/attachments")
                    .body(RequestBody::from(vec![7_u8; 8 * 1024 * 1024]))
                    .unwrap(),
            ),
        );
        let let_go =
            tokio::time::timeout(tokio::time::Duration::from_secs(5), transport_let_go).await;
        assert!(
            let_go.is_ok(),
            "the redeeming side lets go of a joined stream it can neither hear nor flush"
        );
    }

    /// Relays that join this Server, each time, to a stand-in Serving Server
    /// that answers whatever is asked, behind a valve the test shuts, counting
    /// the joins made.
    struct ValvedAnswering {
        tls: TlsAcceptor,
        shut: Arc<AtomicBool>,
        joined: AtomicU64,
    }

    impl RelayWays for ValvedAnswering {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
            self.joined.fetch_add(1, Ordering::AcqRel);
            let (near, far) = tokio::io::duplex(64 * 1024);
            let (tls, far) = (
                self.tls.clone(),
                Valve {
                    inner: far,
                    shut: self.shut.clone(),
                },
            );
            tokio::spawn(async move {
                let Ok(accepted) = tls.accept(far).await else {
                    return;
                };
                let answering = hyper::service::service_fn(|_: Request<Incoming>| async {
                    Ok::<_, std::convert::Infallible>(hyper::Response::new(RequestBody::from("ok")))
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(accepted), answering)
                    .await;
            });
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// A check of a connection standing keeps one that answers, and gives up
    /// one that has gone silent though it looks alive, within the check's
    /// deadline rather than its keepalive's, so the next request is carried
    /// over a connection made afresh.
    #[tokio::test]
    async fn a_check_keeps_a_connection_that_answers_and_gives_up_one_gone_silent() {
        let identity = IdentityMaterial::fresh();
        let shut = Arc::new(AtomicBool::new(false));
        let relays = Arc::new(ValvedAnswering {
            tls: standing_in(&identity),
            shut: shut.clone(),
            joined: AtomicU64::new(0),
        });
        let mut dialer = dialling(
            &identity,
            relays.clone(),
            tokio::time::Duration::from_secs(5),
        );
        // Long enough that only the check can find the silence in time.
        dialer.keepalive = Keepalive {
            interval: tokio::time::Duration::from_secs(60),
            timeout: tokio::time::Duration::from_secs(60),
        };
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let way = Way::Relay("https://relay.invalid".to_owned());
        let health = || {
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap()
        };
        let deadline = tokio::time::Duration::from_millis(100);

        assert_eq!(
            client.over(&way).check(health(), deadline).await,
            CheckedConnection::NoneStanding,
            "nothing stands to be checked before anything is asked"
        );
        client.over(&way).carrier().await.expect("the join stands");
        assert_eq!(
            client.over(&way).check(health(), deadline).await,
            CheckedConnection::Answered
        );
        assert!(client.over(&way).standing().is_some(), "and it is kept");

        shut.store(true, Ordering::Release);
        let checked = tokio::time::timeout(
            tokio::time::Duration::from_secs(5),
            client.over(&way).check(health(), deadline),
        )
        .await
        .expect("the check ends by its deadline");
        assert_eq!(checked, CheckedConnection::GivenUp);
        assert!(client.over(&way).standing().is_none(), "and it is given up");

        shut.store(false, Ordering::Release);
        client
            .over(&way)
            .carrier()
            .await
            .expect("a join made afresh stands");
        assert_eq!(relays.joined.load(Ordering::Acquire), 2);
    }

    /// How a stand-in Serving Server at a direct way treats the requests it
    /// takes in.
    #[derive(Clone, Copy)]
    enum Treating {
        /// Answers each.
        Answering,
        /// Takes each in whole and drops its connection unanswered.
        Swallowing,
    }

    /// A stand-in Serving Server at a direct way, holding the identity it is
    /// given, which speaks HTTP/2 and treats requests as it is told, counting
    /// the connections dialled to it and the requests taken in.
    struct DirectStandIn {
        address: SocketAddr,
        dialled: Arc<AtomicU64>,
        asked: Arc<AtomicU64>,
    }

    impl DirectStandIn {
        async fn start(identity: &IdentityMaterial, treating: Treating) -> Self {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let tls = standing_in(identity);
            let (dialled, asked) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let (counting_dials, counting_asks) = (dialled.clone(), asked.clone());
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    counting_dials.fetch_add(1, Ordering::AcqRel);
                    let (tls, asked) = (tls.clone(), counting_asks.clone());
                    tokio::spawn(async move {
                        let Ok(stream) = tls.accept(socket).await else {
                            return;
                        };
                        // Told once a request has been taken in whole and is
                        // to go unanswered, its connection dropped with it.
                        let swallowed = Arc::new(tokio::sync::Notify::new());
                        let swallowing = swallowed.clone();
                        let answering =
                            hyper::service::service_fn(move |request: Request<Incoming>| {
                                let (asked, swallowing) = (asked.clone(), swallowing.clone());
                                async move {
                                    let _ = request.into_body().collect().await;
                                    asked.fetch_add(1, Ordering::AcqRel);
                                    if matches!(treating, Treating::Swallowing) {
                                        swallowing.notify_one();
                                        std::future::pending::<()>().await;
                                    }
                                    Ok::<_, std::convert::Infallible>(hyper::Response::new(
                                        RequestBody::from("ok"),
                                    ))
                                }
                            });
                        let serving =
                            hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                                .serve_connection(TokioIo::new(stream), answering);
                        tokio::select! {
                            _ = serving => {}
                            () = swallowed.notified() => {}
                        }
                    });
                }
            });
            Self {
                address,
                dialled,
                asked,
            }
        }

        fn counts(&self) -> (u64, u64) {
            (
                self.dialled.load(Ordering::Acquire),
                self.asked.load(Ordering::Acquire),
            )
        }
    }

    /// What asks the Serving Server whose identity is `identity` by direct
    /// ways alone.
    fn asking_directly(identity: &IdentityMaterial) -> Arc<PairingHttpClient> {
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: identity.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        Arc::new(paired_http_client(identity.fingerprint(), identity, None, dialer).unwrap())
    }

    /// Judges an answer as answered where it says it succeeded, reading it
    /// whole, and as one to try past otherwise.
    async fn answered_if_successful(
        answer: std::result::Result<Answer, Unanswered>,
    ) -> WayAttempt<()> {
        match answer {
            Ok(response) if response.status().is_success() => {
                let _ = response.into_body().collect().await;
                WayAttempt::Answered(())
            }
            Ok(_) | Err(_) => WayAttempt::TryNext,
        }
    }

    /// A request handed to a connection standing from an earlier one, whose
    /// driver has gone with the request still queued — so nothing of it
    /// began to reach the Serving Server — is asked again over a fresh
    /// connection by the same way, which is not given up for it.
    #[tokio::test]
    async fn a_request_on_a_standing_connection_since_gone_is_asked_again_over_a_fresh_one() {
        let identity = IdentityMaterial::fresh();
        let stand_in = DirectStandIn::start(&identity, Treating::Answering).await;
        let client = asking_directly(&identity);
        let way = [Way::Direct(stand_in.address)];
        // A connection standing from before, ready for the next request,
        // whose driver is driven here by hand and goes before taking that
        // request up.
        let (_far, near) = tokio::io::duplex(64 * 1024);
        let (sender, driving) = http2::Builder::new(TokioExecutor::new())
            .handshake::<_, RequestBody>(TokioIo::new(near))
            .await
            .unwrap();
        let mut driving = Box::pin(driving);
        assert!(futures_util::poll!(driving.as_mut()).is_pending());
        assert!(
            !sender.is_closed(),
            "the standing connection is open to a request"
        );
        let standing = Carrier {
            sender: CarrierSender::Http2(sender),
            kind: CarrierKind::Http2Tcp,
            places: Arc::new(tokio::sync::Semaphore::new(STREAMS_AT_ONCE as usize)),
            standing: false,
            liveness: None,
            server: AuthenticatedServerConnection::for_test(identity.identity().clone()),
            verified_health: None,
            observation: CarrierObservation::new_http2(CarrierKind::Http2Tcp),
        };
        let connection = async move { Ok(standing) }.boxed().shared();
        connection.clone().await.unwrap();
        *client.over(&way[0]).current.lock().unwrap() = Some(CurrentConnection {
            number: u64::MAX,
            connection,
            waiting: Weak::new(),
            carried: true,
            making: None,
        });

        let asking = || {
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap()
        };
        let (asked, ()) = tokio::join!(
            first_answer(&client, &way, asking, answered_if_successful),
            async move {
                tokio::task::yield_now().await;
                drop(driving);
            },
        );
        assert!(
            asked.is_ok(),
            "the request is asked again over a fresh connection by the same way"
        );
        assert_eq!(
            stand_in.counts(),
            (1, 1),
            "one connection dialled afresh, and the request taken in once over it"
        );
    }

    /// Everything asked by a direct way travels over the one connection
    /// dialled to it, however much is asked at once.
    #[tokio::test]
    async fn everything_asked_by_a_direct_way_travels_over_one_connection() {
        let identity = IdentityMaterial::fresh();
        let stand_in = DirectStandIn::start(&identity, Treating::Answering).await;
        let client = asking_directly(&identity);
        let way = [Way::Direct(stand_in.address)];
        let asking = || {
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap()
        };

        let asked = futures_util::future::join_all(
            (0..8).map(|_| first_answer(&client, &way, asking, answered_if_successful)),
        )
        .await;
        assert!(asked.iter().all(Result::is_ok), "each is answered");
        assert!(
            first_answer(&client, &way, asking, answered_if_successful)
                .await
                .is_ok()
        );
        assert_eq!(
            stand_in.counts(),
            (1, 9),
            "one connection dialled, and every request taken in over it"
        );
    }

    /// A request that may have reached the Serving Server — sent whole, its
    /// answer lost as the connection dropped — is asked by another way only
    /// where asking it twice changes nothing: a POST is refused as one whose
    /// outcome is unknown, taken in once, while a GET is asked by the next
    /// way.
    #[tokio::test]
    async fn a_request_that_may_have_been_delivered_is_asked_again_only_where_that_changes_nothing()
    {
        let identity = IdentityMaterial::fresh();
        let first = DirectStandIn::start(&identity, Treating::Swallowing).await;
        let second = DirectStandIn::start(&identity, Treating::Swallowing).await;
        let client = asking_directly(&identity);
        let ways = [Way::Direct(first.address), Way::Direct(second.address)];
        let judging = |policy| {
            let client = client.clone();
            move |answer| {
                let client = client.clone();
                async move { judge_carried(answer, policy, client) }
            }
        };

        let posting = || {
            Request::post("/v1/sessions")
                .body(RequestBody::from("{}"))
                .unwrap()
        };
        let posted =
            first_answer(&client, &ways, posting, judging(DeliveryPolicy::AtMostOnce)).await;
        assert!(
            matches!(
                posted,
                Err(NoAnswer::Refused(PairingFailure {
                    code: SessionErrorCode::PairingOutcomeUnknown,
                    ..
                }))
            ),
            "a POST that may have been delivered is refused as such"
        );
        assert_eq!(
            (first.counts(), second.counts()),
            ((1, 1), (0, 0)),
            "and is not asked again by any way"
        );

        let getting = || {
            Request::get("/v1/sessions")
                .body(RequestBody::default())
                .unwrap()
        };
        let got = first_answer(&client, &ways, getting, judging(DeliveryPolicy::Repeatable)).await;
        assert!(matches!(got, Err(NoAnswer::Unreached(_))));
        assert_eq!(
            (first.counts(), second.counts()),
            ((2, 2), (1, 1)),
            "a GET is asked by the next way"
        );
    }

    /// A socket dialled to a direct way is set up as HTTP clients set theirs
    /// up: it sends without delay, is probed while idle, and — where the
    /// platform has it — is given up on once what it sends goes
    /// unacknowledged for long.
    #[tokio::test]
    async fn a_direct_way_is_dialled_as_http_clients_dial() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind a listener to dial");
        let target = format!(
            "https://{}",
            listener.local_addr().expect("read the listener's address")
        )
        .parse::<Uri>()
        .expect("a socket address is a target");
        let socket = connected(direct_dialer(), target)
            .await
            .expect("dial the listener")
            .into_inner();
        let socket = socket2::SockRef::from(&socket);
        assert!(socket.tcp_nodelay().expect("read TCP_NODELAY"));
        assert!(socket.keepalive().expect("read SO_KEEPALIVE"));
        #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
        assert_eq!(
            socket.tcp_user_timeout().expect("read TCP_USER_TIMEOUT"),
            Some(tokio::time::Duration::from_secs(30))
        );
    }

    /// A proxy the environment names is never sent a loopback address, which
    /// a proxy elsewhere could reach only its own of; one a test gives is.
    #[test]
    fn no_proxy_the_environment_names_is_sent_a_loopback_address() {
        let rules = Arc::new(
            Matcher::builder()
                .https("http://proxy.invalid:3128")
                .build(),
        );
        let from_environment = DirectProxies {
            rules: rules.clone(),
            loopback: false,
        };
        for loopback in [
            "127.0.0.1:7443",
            "127.8.9.10:7443",
            "[::1]:7443",
            "[::ffff:127.0.0.1]:7443",
        ] {
            let address = loopback.parse().expect("a loopback address");
            assert!(
                from_environment.for_address(address).is_none(),
                "{loopback}"
            );
        }
        for elsewhere in ["192.0.2.24:7443", "[2001:db8::24]:7443"] {
            let address = elsewhere.parse().expect("an address elsewhere");
            assert!(
                from_environment.for_address(address).is_some(),
                "{elsewhere}"
            );
        }
        let given = DirectProxies {
            rules,
            loopback: true,
        };
        assert!(
            given
                .for_address(SocketAddr::from(([127, 0, 0, 1], 7443)))
                .is_some()
        );
    }

    /// A proxy of any kind but plain `http` is refused before anything is
    /// dialled: the way fails, naming the proxy's scheme and never the
    /// credentials its URL carried.
    #[tokio::test]
    async fn a_direct_way_is_never_dialled_through_a_proxy_but_an_http_one() {
        let stand_in = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the proxy's stand-in");
        let proxy = stand_in.local_addr().expect("read the stand-in's address");
        let received = Arc::new(StdMutex::new(Vec::new()));
        let noted = received.clone();
        let standing_in = tokio::spawn(async move {
            while let Ok((mut connection, _)) = stand_in.accept().await {
                let mut read = vec![0_u8; 4096];
                let length = tokio::io::AsyncReadExt::read(&mut connection, &mut read)
                    .await
                    .unwrap_or(0);
                noted
                    .lock()
                    .expect("received bytes lock is not poisoned")
                    .push(read[..length].to_vec());
            }
        });
        let way = Way::Direct(SocketAddr::from(([127, 0, 0, 1], 9)));
        for scheme in ["https", "socks4", "socks4a", "socks5", "socks5h"] {
            let dialer = WayDialer {
                proxies: DirectProxies::given(
                    &format!("{scheme}://shaman:proxy-secret@{proxy}"),
                    "",
                ),
                relays: GivenRelays::default(),
                wsl: Arc::new(crate::UnsupportedWslTransport),
                server: Fingerprint::from_bytes([0u8; 32]),
                handshake_timeout: tokio::time::Duration::from_secs(10),
                direct_head_start: tokio::time::Duration::from_millis(250),
                direct_retry_interval: tokio::time::Duration::from_secs(5),
                keepalive: Keepalive {
                    interval: tokio::time::Duration::from_secs(15),
                    timeout: tokio::time::Duration::from_secs(30),
                },
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                keepalive_pause: None,
                direct_quic: DirectQuicConfig::default(),
            };
            let interest = watch::Sender::new(());
            let refusal = open_connection(&way, &dialer, Wanted(interest.subscribe()))
                .await
                .err()
                .unwrap_or_else(|| panic!("a `{scheme}` proxy is not dialled through"));
            assert_eq!(
                refusal.kind(),
                std::io::ErrorKind::Unsupported,
                "{scheme}: {refusal}"
            );
            let said = refusal.to_string();
            assert!(said.contains(&format!("`{scheme}`")), "{said}");
            assert!(
                !said.contains("proxy-secret") && !said.contains("shaman:"),
                "{said}"
            );
        }
        standing_in.abort();
        assert!(
            received
                .lock()
                .expect("received bytes lock is not poisoned")
                .is_empty(),
            "nothing reached the proxy"
        );
    }

    /// A Relay way is dialled at a Relay its user has chosen, and at none at
    /// an address no Relay is reached at, however it was chosen (ADR-0105).
    #[test]
    fn a_relay_way_at_a_plain_address_elsewhere_is_never_dialled() {
        /// Relays every one of which its user has chosen.
        struct EveryRelay;

        impl RelayWays for EveryRelay {
            fn served_through(&self, _relay: &str) -> Option<String> {
                None
            }

            fn chosen(&self, _relay: &str) -> bool {
                true
            }

            fn join(&self, _: String, _: Fingerprint, _: Wanted) -> crate::RelayJoin {
                unreachable!("nothing is dialled")
            }
        }

        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: IdentityMaterial::fresh().fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        assert!(dialer.relays.set(Arc::new(EveryRelay)).is_ok());
        for (relay, dialled) in [
            ("https://relay.example.com", true),
            ("http://127.0.0.1:8080", true),
            ("http://relay.example.com", false),
            ("http://10.0.0.8:8080", false),
        ] {
            assert_eq!(
                dialer.dials(&Way::Relay(relay.to_owned())),
                dialled,
                "{relay}"
            );
        }
    }

    #[test]
    fn way_dialer_dials_wsl_only_when_transport_supports_it() {
        let identity = IdentityMaterial::fresh();
        let wsl_way = Way::Wsl { port: 0x5348_0001 };

        let unsupported = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: identity.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        assert!(!unsupported.dials(&wsl_way));

        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let supported = WayDialer {
            wsl: bus.windows_transport(),
            ..unsupported
        };
        assert!(supported.dials(&wsl_way));
    }

    /// `Way::Wsl` is classified as a local direct way and tried ahead of
    /// Relays, even when listed after a Relay way.
    #[tokio::test]
    async fn wsl_way_is_tried_ahead_of_relays() {
        let identity = IdentityMaterial::fresh();
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_0099;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let tls = standing_in(&identity);
        let server_task = tokio::spawn(async move {
            let stream = wsl_listener.accept().await.unwrap();
            let tls_stream = tls.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let relays = Arc::new(CountingRelays::default());
        let given = GivenRelays::default();
        let _ = given.set(relays.clone());
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: bus.windows_transport(),
            server: identity.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            // Large head start ensures the Relay is never asked if WSL answers promptly.
            direct_head_start: tokio::time::Duration::from_secs(5),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client = paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap();
        let ways = [
            Way::Relay("https://relay.invalid".to_owned()),
            Way::Wsl { port: wsl_port },
        ];
        let answered = first_answer(
            &client,
            &ways,
            || {
                Request::get("/health")
                    .body(RequestBody::default())
                    .unwrap()
            },
            answered_if_successful,
        )
        .await
        .ok()
        .expect("WSL way answered");
        assert_eq!(answered.way, Way::Wsl { port: wsl_port });
        assert_eq!(answered.server.fingerprint(), identity.fingerprint());
        assert_eq!(
            relays.asked.load(Ordering::Acquire),
            0,
            "Relay must not be dialled when Way::Wsl answers within direct head start"
        );
        server_task.abort();
    }

    /// Concurrent callers asking for the same Remote coalesce onto one single
    /// remote-wide way-race dial without duplicating direct or relay dials.
    #[tokio::test]
    async fn concurrent_callers_for_same_remote_coalesce_preserving_way_race() {
        let identity = IdentityMaterial::fresh();
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_00A1;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let tls = standing_in(&identity);
        let server_accepts = Arc::new(AtomicU64::new(0));
        let accepts_c = Arc::clone(&server_accepts);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok(stream) = wsl_listener.accept().await else {
                    break;
                };
                accepts_c.fetch_add(1, Ordering::AcqRel);
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) = tls.accept(stream).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(|_req| async {
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(
                            http_body_util::Full::new(Bytes::from_static(b"ok")),
                        ))
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls_stream), service)
                        .await;
                });
            }
        });

        let relays = Arc::new(CountingRelays::default());
        let given = GivenRelays::default();
        let _ = given.set(relays.clone());
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: bus.windows_transport(),
            server: identity.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_secs(5),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client =
            Arc::new(paired_http_client(identity.fingerprint(), &identity, None, dialer).unwrap());
        let ways = vec![
            Way::Wsl { port: wsl_port },
            Way::Relay("https://relay.invalid".to_owned()),
        ];

        let mut tasks = Vec::new();
        for _ in 0..6 {
            let c = Arc::clone(&client);
            let w = ways.clone();
            tasks.push(tokio::spawn(async move {
                let mut asked = Asked::default();
                c.carrier(&w, &mut asked).await.is_some()
            }));
        }
        for res in futures_util::future::join_all(tasks).await {
            assert!(res.unwrap(), "every coalesced caller gets a usable carrier");
        }
        assert_eq!(
            client.remote_dials_started.load(Ordering::Acquire),
            1,
            "6 concurrent callers for the same remote launch exactly 1 remote way race"
        );
        assert!(
            client.remote_dials_coalesced.load(Ordering::Acquire) >= 1,
            "concurrent callers coalesced onto the in-flight remote dial"
        );
        assert_eq!(server_accepts.load(Ordering::Acquire), 1);
        assert_eq!(relays.asked.load(Ordering::Acquire), 0);
        server_task.abort();
    }

    /// A concurrent unrelated call hitting a wrong-pin server on the same
    /// `PairingHttpClient` must not bleed into another call whose own ways
    /// failed only with connection errors.
    #[tokio::test]
    async fn concurrent_wrong_pin_on_another_way_does_not_poison_an_unrelated_call() {
        let pinned = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let wrong_pin_server = DirectStandIn::start(&impostor, Treating::Answering).await;
        // A TCP listener that accepts and holds sockets silent so the unrelated
        // call times out while the wrong-pin call runs concurrently on the same client.
        let silent_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let silent_addr = silent_listener.local_addr().unwrap();
        let silent_accepted = Arc::new(tokio::sync::Notify::new());
        let accepted_notify = Arc::clone(&silent_accepted);
        let silent_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = silent_listener.accept().await {
                accepted_notify.notify_one();
                held.push(socket);
            }
        });

        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_millis(80),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client =
            Arc::new(paired_http_client(pinned.fingerprint(), &pinned, None, dialer).unwrap());
        let asking = || {
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap()
        };

        let unrelated_way = [Way::Direct(silent_addr)];
        let wrong_pin_way = [Way::Direct(wrong_pin_server.address)];

        let unrelated_client = Arc::clone(&client);
        let unrelated = tokio::spawn(async move {
            first_answer(
                &unrelated_client,
                &unrelated_way,
                asking,
                answered_if_successful,
            )
            .await
        });

        // Wait until the unrelated call is mid-handshake on the silent way,
        // then run a separate call on the wrong-pin way over the SAME client.
        silent_accepted.notified().await;
        let wrong_result =
            first_answer(&client, &wrong_pin_way, asking, answered_if_successful).await;
        assert!(matches!(
            wrong_result,
            Err(NoAnswer::Unreached(AttemptFailures {
                wrong_pin: true,
                unsupported_strategy: false,
                failed_proof: false,
                ..
            }))
        ));

        let unrelated_result = unrelated.await.unwrap();
        assert!(
            matches!(
                unrelated_result,
                Err(NoAnswer::Unreached(AttemptFailures {
                    wrong_pin: false,
                    unsupported_strategy: false,
                    failed_proof: false,
                    ..
                }))
            ),
            "unrelated call must not inherit wrong_pin from a concurrent call on another way"
        );
        silent_task.abort();
    }

    /// Starts a direct TCP stand-in serving `tls` that answers every HTTP/2
    /// request with `body`.
    async fn start_custom_tls_stand_in(
        tls: TlsAcceptor,
        body: &'static str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(stream) = tls.accept(socket).await else {
                        return;
                    };
                    let answering =
                        hyper::service::service_fn(move |_req: Request<Incoming>| async move {
                            Ok::<_, std::convert::Infallible>(hyper::Response::new(
                                RequestBody::from(body),
                            ))
                        });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), answering)
                        .await;
                });
            }
        });
        (address, task)
    }

    /// A wrong-pin way racing a valid direct way or valid relay way fails only
    /// its own attempt; the valid route wins and attaches its proven
    /// [`AuthenticatedServerConnection`] to the winning carrier and enrollment.
    #[tokio::test]
    async fn wrong_pin_racing_valid_direct_and_relay_routes_attaches_winning_identity() {
        let pinned = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();

        let wrong = DirectStandIn::start(&impostor, Treating::Answering).await;
        let valid = DirectStandIn::start(&pinned, Treating::Answering).await;

        // 1. Direct wrong pin ahead of valid direct way.
        let client = asking_directly(&pinned);
        let ways = [Way::Direct(wrong.address), Way::Direct(valid.address)];
        let answered = first_answer(
            &client,
            &ways,
            || {
                Request::get("/health")
                    .body(RequestBody::default())
                    .unwrap()
            },
            answered_if_successful,
        )
        .await
        .ok()
        .expect("valid direct way wins past wrong pin");
        assert_eq!(answered.way, Way::Direct(valid.address));
        assert_eq!(answered.server.identity(), pinned.identity());
        assert_eq!(answered.server.fingerprint(), pinned.fingerprint());

        // 2. Direct wrong pin racing a valid Relay way.
        let shut = Arc::new(AtomicBool::new(false));
        let relays = Arc::new(ValvedAnswering {
            tls: standing_in(&pinned),
            shut,
            joined: AtomicU64::new(0),
        });
        let dialer = dialling(&pinned, relays, tokio::time::Duration::from_secs(5));
        let relay_client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();
        let relay_way = Way::Relay("https://relay.invalid".to_owned());
        let raced = first_answer(
            &relay_client,
            &[Way::Direct(wrong.address), relay_way.clone()],
            || {
                Request::get("/health")
                    .body(RequestBody::default())
                    .unwrap()
            },
            answered_if_successful,
        )
        .await
        .ok()
        .expect("valid relay way wins past wrong-pin direct way");
        assert_eq!(raced.way, relay_way);
        assert_eq!(raced.server.identity(), pinned.identity());

        // 3. Enrolment with wrong-pin way ahead of valid way returns the
        //    winning connection's proven CanonicalIdentity.
        let (enroll_addr, enroll_task) = start_custom_tls_stand_in(
            standing_in(&pinned),
            r#"{"hostname":"desk","protocol_version":147}"#,
        )
        .await;
        let enroll_dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x42; InviteToken::LEN]);
        let (enrolled, proven_identity) = dial_enrollment(
            &[Way::Direct(wrong.address), Way::Direct(enroll_addr)],
            pinned.fingerprint(),
            &token,
            &peer,
            enroll_dialer,
            crate::PairingProtocol::CURRENT,
            &EnrollmentRequest {
                protocol_version: crate::PairingProtocol::CURRENT.version,
                phase: crate::EnrollmentPhase::Prepare,
                hostname: None,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            },
        )
        .await
        .ok()
        .expect("enrolment succeeds over the valid way past a wrong-pin way");
        assert_eq!(enrolled.hostname, "desk");
        assert_eq!(proven_identity, *pinned.identity());
        enroll_task.abort();
    }

    /// When every offered way presents a wrong pin, attempt-scoped facts carry
    /// the exact pin mismatch without shared counters and enrolment refuses it.
    #[tokio::test]
    async fn all_wrong_pins_reports_attempt_scoped_mismatch() {
        let pinned = IdentityMaterial::fresh();
        let impostor_a = IdentityMaterial::fresh();
        let impostor_b = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();

        let wrong_a = DirectStandIn::start(&impostor_a, Treating::Answering).await;
        let wrong_b = DirectStandIn::start(&impostor_b, Treating::Answering).await;

        let client = asking_directly(&pinned);
        let connect_err = client
            .connector(&Way::Direct(wrong_a.address))
            .connect()
            .await
            .err()
            .expect("wrong pin fails connection attempt");
        assert!(matches!(
            connect_err.kind,
            AttemptFailure::WrongPin { expected, actual }
                if expected == pinned.fingerprint() && actual == impostor_a.fingerprint()
        ));

        let all_wrong = first_answer(
            &client,
            &[Way::Direct(wrong_a.address), Way::Direct(wrong_b.address)],
            || {
                Request::get("/health")
                    .body(RequestBody::default())
                    .unwrap()
            },
            answered_if_successful,
        )
        .await;
        assert!(matches!(
            all_wrong,
            Err(NoAnswer::Unreached(AttemptFailures {
                wrong_pin: true,
                wrong_pin_on_wsl: false,
                unsupported_strategy: false,
                failed_proof: false,
                refused: None,
            }))
        ));

        let enroll_dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x55; InviteToken::LEN]);
        let refused = dial_enrollment(
            &[Way::Direct(wrong_a.address), Way::Direct(wrong_b.address)],
            pinned.fingerprint(),
            &token,
            &peer,
            enroll_dialer,
            crate::PairingProtocol::CURRENT,
            &EnrollmentRequest {
                protocol_version: crate::PairingProtocol::CURRENT.version,
                phase: crate::EnrollmentPhase::Prepare,
                hostname: None,
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            },
        )
        .await
        .expect_err("enrolment against all wrong pins is refused");
        assert_eq!(refused.code, SessionErrorCode::PairingAuthenticationFailed);
    }

    /// Unsupported identity strategies and failed cryptographic proofs are
    /// classified per attempt, do not stop other eligible ways from winning,
    /// and do not leak into concurrent unrelated calls on the same client.
    #[tokio::test]
    async fn unsupported_strategy_and_failed_proof_stay_attempt_scoped() {
        let pinned = IdentityMaterial::fresh();
        let valid = DirectStandIn::start(&pinned, Treating::Answering).await;
        let (unsupported_addr, unsupported_task) = start_custom_tls_stand_in(
            crate::pq::tls::test_acceptors::unsupported_strategy(&pinned),
            "ok",
        )
        .await;
        let (bad_proof_addr, bad_proof_task) =
            start_custom_tls_stand_in(crate::pq::tls::test_acceptors::corrupt_proof(&pinned), "ok")
                .await;

        let silent_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let silent_addr = silent_listener.local_addr().unwrap();
        let silent_accepted = Arc::new(tokio::sync::Notify::new());
        let accepted_notify = Arc::clone(&silent_accepted);
        let silent_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = silent_listener.accept().await {
                accepted_notify.notify_one();
                held.push(socket);
            }
        });

        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_millis(120),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client =
            Arc::new(paired_http_client(pinned.fingerprint(), &pinned, None, dialer).unwrap());
        let asking = || {
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap()
        };

        // Direct attempt classification.
        let unsupported_err = client
            .connector(&Way::Direct(unsupported_addr))
            .connect()
            .await
            .err()
            .expect("unsupported strategy fails connection attempt");
        assert!(matches!(
            unsupported_err.kind,
            AttemptFailure::UnsupportedStrategy(DecodeError::UnsupportedStrategy(0x04))
        ));

        let bad_proof_err = client
            .connector(&Way::Direct(bad_proof_addr))
            .connect()
            .await
            .err()
            .expect("corrupt signature fails connection attempt");
        assert!(matches!(bad_proof_err.kind, AttemptFailure::FailedProof));

        // Racing unsupported strategy + failed proof ahead of a valid way still wins.
        let raced = first_answer(
            &client,
            &[
                Way::Direct(unsupported_addr),
                Way::Direct(bad_proof_addr),
                Way::Direct(valid.address),
            ],
            asking,
            answered_if_successful,
        )
        .await
        .ok()
        .expect("valid way succeeds past unsupported strategy and failed proof");
        assert_eq!(raced.way, Way::Direct(valid.address));
        assert_eq!(raced.server.identity(), pinned.identity());

        // Concurrent unsupported-strategy call must not leak into an unrelated silent call.
        let unrelated_client = Arc::clone(&client);
        let unrelated = tokio::spawn(async move {
            first_answer(
                &unrelated_client,
                &[Way::Direct(silent_addr)],
                asking,
                answered_if_successful,
            )
            .await
        });
        silent_accepted.notified().await;
        let unsupported_only = first_answer(
            &client,
            &[Way::Direct(unsupported_addr)],
            asking,
            answered_if_successful,
        )
        .await;
        assert!(matches!(
            unsupported_only,
            Err(NoAnswer::Unreached(AttemptFailures {
                unsupported_strategy: true,
                wrong_pin: false,
                failed_proof: false,
                ..
            }))
        ));
        let bad_proof_only = first_answer(
            &client,
            &[Way::Direct(bad_proof_addr)],
            asking,
            answered_if_successful,
        )
        .await;
        assert!(matches!(
            bad_proof_only,
            Err(NoAnswer::Unreached(AttemptFailures {
                failed_proof: true,
                wrong_pin: false,
                unsupported_strategy: false,
                ..
            }))
        ));

        let unrelated_result = unrelated.await.unwrap();
        assert!(
            matches!(
                unrelated_result,
                Err(NoAnswer::Unreached(AttemptFailures {
                    wrong_pin: false,
                    unsupported_strategy: false,
                    failed_proof: false,
                    ..
                }))
            ),
            "unrelated call must not inherit unsupported_strategy or failed_proof"
        );

        unsupported_task.abort();
        bad_proof_task.abort();
        silent_task.abort();
    }

    /// An enrolment Commit whose reply is lost after reaching the serving
    /// server must never be retried on another way (direct, byte-join relay, or
    /// WSL): it submits at most once across all ways and surfaces
    /// `PairingOutcomeUnknown`.
    #[tokio::test]
    async fn commit_with_lost_reply_never_retries_another_way() {
        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let first = DirectStandIn::start(&pinned, Treating::Swallowing).await;
        let second = DirectStandIn::start(&pinned, Treating::Swallowing).await;
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x61; InviteToken::LEN]);
        let commit = EnrollmentRequest {
            protocol_version: crate::PairingProtocol::CURRENT.version,
            phase: crate::EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };

        let err = dial_enrollment(
            &[Way::Direct(first.address), Way::Direct(second.address)],
            pinned.fingerprint(),
            &token,
            &peer,
            dialer,
            crate::PairingProtocol::CURRENT,
            &commit,
        )
        .await
        .expect_err("lost reply after Commit delivery must fail");

        assert_eq!(
            err.code,
            SessionErrorCode::PairingOutcomeUnknown,
            "lost reply after Commit must report uncertain outcome, got: {} ({:?})",
            err.message,
            err.code
        );
        assert_eq!(
            (first.counts(), second.counts()),
            ((1, 1), (0, 0)),
            "Commit must be submitted exactly once across all ways"
        );
    }

    #[test]
    fn delivery_policy_decisions_cover_prepare_commit_and_lost_response() {
        let prepare = DeliveryPolicy::for_enrollment(crate::EnrollmentPhase::Prepare);
        let commit = DeliveryPolicy::for_enrollment(crate::EnrollmentPhase::Commit);
        assert_eq!(prepare, DeliveryPolicy::Repeatable);
        assert_eq!(commit, DeliveryPolicy::AtMostOnce);

        assert_eq!(
            prepare.on_unanswered(false),
            DeliveryDecision::FallbackAllowed
        );
        assert_eq!(
            prepare.on_unanswered(true),
            DeliveryDecision::FallbackAllowed
        );
        assert_eq!(
            prepare.on_lost_response(),
            DeliveryDecision::FallbackAllowed
        );

        assert_eq!(
            commit.on_unanswered(false),
            DeliveryDecision::FallbackAllowed
        );
        assert_eq!(
            commit.on_unanswered(true),
            DeliveryDecision::OutcomeUncertain
        );
        assert_eq!(
            commit.on_lost_response(),
            DeliveryDecision::OutcomeUncertain
        );
    }

    /// An in-memory stand-in `RelayWays` speaking real PQ mTLS 1.3 + HTTP/2
    /// over duplex byte joins, counting joins and requests taken in.
    struct StandInRelay {
        tls: TlsAcceptor,
        treating: Treating,
        body: &'static str,
        joined: AtomicU64,
        asked: Arc<AtomicU64>,
    }

    impl RelayWays for StandInRelay {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
            self.joined.fetch_add(1, Ordering::AcqRel);
            let (near, far) = tokio::io::duplex(64 * 1024);
            let (tls, treating, body, asked) = (
                self.tls.clone(),
                self.treating,
                self.body,
                Arc::clone(&self.asked),
            );
            tokio::spawn(async move {
                let Ok(stream) = tls.accept(far).await else {
                    return;
                };
                let swallowed = Arc::new(tokio::sync::Notify::new());
                let swallowing = Arc::clone(&swallowed);
                let answering = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let (asked, swallowing) = (Arc::clone(&asked), Arc::clone(&swallowing));
                    async move {
                        let _ = request.into_body().collect().await;
                        asked.fetch_add(1, Ordering::AcqRel);
                        if matches!(treating, Treating::Swallowing) {
                            swallowing.notify_one();
                            std::future::pending::<()>().await;
                        }
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(RequestBody::from(
                            body,
                        )))
                    }
                });
                let serving = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), answering);
                tokio::select! {
                    _ = serving => {}
                    () = swallowed.notified() => {}
                }
            });
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// An in-memory stand-in `WslTransport` speaking real PQ mTLS 1.3 + HTTP/2
    /// over duplex streams, counting dials and requests taken in.
    struct StandInWsl {
        tls: TlsAcceptor,
        treating: Treating,
        body: &'static str,
        dialled: AtomicU64,
        asked: Arc<AtomicU64>,
    }

    impl crate::WslTransport for StandInWsl {
        fn can_dial(&self) -> bool {
            true
        }

        fn bind(
            &self,
            _vm_id: Option<crate::VmId>,
            _port: u32,
        ) -> std::io::Result<Box<dyn crate::WslListener>> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "not needed in dial test",
            ))
        }

        fn dial(&self, _vm_id: Option<crate::VmId>, _port: u32, _wanted: Wanted) -> crate::WslDial {
            self.dialled.fetch_add(1, Ordering::AcqRel);
            let (near, far) = tokio::io::duplex(64 * 1024);
            let (tls, treating, body, asked) = (
                self.tls.clone(),
                self.treating,
                self.body,
                Arc::clone(&self.asked),
            );
            tokio::spawn(async move {
                let Ok(stream) = tls.accept(far).await else {
                    return;
                };
                let swallowed = Arc::new(tokio::sync::Notify::new());
                let swallowing = Arc::clone(&swallowed);
                let answering = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let (asked, swallowing) = (Arc::clone(&asked), Arc::clone(&swallowing));
                    async move {
                        let _ = request.into_body().collect().await;
                        asked.fetch_add(1, Ordering::AcqRel);
                        if matches!(treating, Treating::Swallowing) {
                            swallowing.notify_one();
                            std::future::pending::<()>().await;
                        }
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(RequestBody::from(
                            body,
                        )))
                    }
                });
                let serving = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), answering);
                tokio::select! {
                    _ = serving => {}
                    () = swallowed.notified() => {}
                }
            });
            Box::pin(async move { Ok(Box::new(near) as Box<dyn ByteStream>) })
        }
    }

    /// Enrolment Commit with a lost reply after reaching the server submits
    /// exactly once across WSL, direct TCP, and Relay byte-join carriers,
    /// returning `PairingOutcomeUnknown` without falling back to any other way.
    #[tokio::test]
    async fn commit_with_lost_reply_never_retries_across_wsl_direct_and_relay() {
        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let direct = DirectStandIn::start(&pinned, Treating::Answering).await;
        let relay = Arc::new(StandInRelay {
            tls: standing_in(&pinned),
            treating: Treating::Answering,
            body: r#"{"hostname":"desk","protocol_version":147}"#,
            joined: AtomicU64::new(0),
            asked: Arc::new(AtomicU64::new(0)),
        });
        let wsl = Arc::new(StandInWsl {
            tls: standing_in(&pinned),
            treating: Treating::Swallowing,
            body: r#"{"hostname":"desk","protocol_version":147}"#,
            dialled: AtomicU64::new(0),
            asked: Arc::new(AtomicU64::new(0)),
        });
        let given = GivenRelays::default();
        let _ = given.set(relay.clone());
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: wsl.clone(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x62; InviteToken::LEN]);
        let commit = EnrollmentRequest {
            protocol_version: crate::PairingProtocol::CURRENT.version,
            phase: crate::EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };

        let err = dial_enrollment(
            &[
                Way::Wsl { port: 4096 },
                Way::Direct(direct.address),
                Way::Relay("https://relay.invalid".to_owned()),
            ],
            pinned.fingerprint(),
            &token,
            &peer,
            dialer,
            crate::PairingProtocol::CURRENT,
            &commit,
        )
        .await
        .expect_err("lost reply over WSL must fail as uncertain");

        assert_eq!(err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(wsl.asked.load(Ordering::Acquire), 1, "WSL saw one Commit");
        assert_eq!(direct.counts(), (0, 0), "direct way was never dialled");
        assert_eq!(
            relay.asked.load(Ordering::Acquire),
            0,
            "relay byte join never received Commit"
        );
    }

    /// When connecting races a silent direct way against a working Relay byte
    /// join, only the winning connection delivers Commit (zero competing
    /// Commits). When a way fails before connecting (wrong pin), Commit falls
    /// back safely and delivers once.
    #[tokio::test]
    async fn commit_races_connections_without_competing_commits_and_falls_back_before_wire() {
        let pinned = IdentityMaterial::fresh();
        let impostor = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();

        let wrong = DirectStandIn::start(&impostor, Treating::Answering).await;
        let silent = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let silent_addr = silent.local_addr().unwrap();
        let silent_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = silent.accept().await {
                held.push(socket);
            }
        });
        let relay = Arc::new(StandInRelay {
            tls: standing_in(&pinned),
            treating: Treating::Answering,
            body: r#"{"hostname":"desk","protocol_version":147}"#,
            joined: AtomicU64::new(0),
            asked: Arc::new(AtomicU64::new(0)),
        });
        let given = GivenRelays::default();
        let _ = given.set(relay.clone());
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x63; InviteToken::LEN]);
        let commit = EnrollmentRequest {
            protocol_version: crate::PairingProtocol::CURRENT.version,
            phase: crate::EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };

        let (enrolled, proven) = dial_enrollment(
            &[
                Way::Direct(wrong.address),
                Way::Direct(silent_addr),
                Way::Relay("https://relay.invalid".to_owned()),
            ],
            pinned.fingerprint(),
            &token,
            &peer,
            dialer,
            crate::PairingProtocol::CURRENT,
            &commit,
        )
        .await
        .ok()
        .expect("Commit succeeds over relay when direct ways fail to connect");

        assert_eq!(enrolled.hostname, "desk");
        assert_eq!(proven, *pinned.identity());
        assert_eq!(
            wrong.counts().1,
            0,
            "wrong-pin server never saw Commit or client leaf"
        );
        assert_eq!(
            relay.asked.load(Ordering::Acquire),
            1,
            "winning relay connection delivered Commit exactly once"
        );
        silent_task.abort();
    }

    /// Under `DeliveryPolicy::AtMostOnce`, fallback to a second way is allowed
    /// ONLY when the first carrier proves the request never reached the wire
    /// (`delivered == false`). Once response headers arrive, even a judging
    /// closure returning `TryNext` cannot trigger a retry on another way.
    #[tokio::test]
    async fn at_most_once_allows_fallback_only_when_provably_unsent() {
        let pinned = IdentityMaterial::fresh();
        let second = DirectStandIn::start(&pinned, Treating::Answering).await;
        let client = asking_directly(&pinned);
        let dead_way = Way::Direct("127.0.0.1:1".parse().unwrap());
        let live_way = Way::Direct(second.address);

        // Pre-seed `dead_way` with a closed Carrier (closed semaphore ->
        // `Unanswered { delivered: false, stale: false }`).
        let (_far, near) = tokio::io::duplex(64 * 1024);
        let (sender, _driving) = http2::Builder::new(TokioExecutor::new())
            .handshake::<_, RequestBody>(TokioIo::new(near))
            .await
            .unwrap();
        let closed_places = Arc::new(tokio::sync::Semaphore::new(1));
        closed_places.close();
        let dead_carrier = Carrier {
            sender: CarrierSender::Http2(sender),
            kind: CarrierKind::Http2Tcp,
            places: closed_places,
            standing: false,
            liveness: None,
            server: AuthenticatedServerConnection::for_test(pinned.identity().clone()),
            verified_health: None,
            observation: CarrierObservation::new_http2(CarrierKind::Http2Tcp),
        };
        let connection = async move { Ok(dead_carrier) }.boxed().shared();
        connection.clone().await.unwrap();
        *client.over(&dead_way).current.lock().unwrap() = Some(CurrentConnection {
            number: 1,
            connection,
            waiting: Weak::new(),
            carried: true,
            making: None,
        });

        // 1. Provably unsent on `dead_way` -> falls back to `live_way` and succeeds once.
        let answered = first_answer_with_policy(
            &client,
            &[dead_way, live_way.clone()],
            DeliveryPolicy::AtMostOnce,
            || {
                Request::post("/v1/pairing/enroll")
                    .body(RequestBody::from("{}"))
                    .unwrap()
            },
            |answer| async move {
                match answer {
                    Ok(response) if response.status().is_success() => {
                        let _ = response.into_body().collect().await;
                        WayAttempt::Answered(())
                    }
                    Ok(_) | Err(_) => WayAttempt::TryNext,
                }
            },
        )
        .await;
        assert!(
            answered.is_ok(),
            "provably unsent request falls back to live way"
        );
        assert_eq!(second.counts(), (1, 1), "delivered once on live way");

        // 2. Once response headers arrive (`Ok(response)`), even `WayAttempt::TryNext`
        //    under `AtMostOnce` returns `NoAnswer::Uncertain` and never tries another way.
        let third = DirectStandIn::start(&pinned, Treating::Answering).await;
        let uncertain = first_answer_with_policy(
            &client,
            &[live_way, Way::Direct(third.address)],
            DeliveryPolicy::AtMostOnce,
            || {
                Request::post("/v1/pairing/enroll")
                    .body(RequestBody::from("{}"))
                    .unwrap()
            },
            |_answer| async { WayAttempt::<()>::TryNext },
        )
        .await;
        assert!(
            matches!(uncertain, Err(NoAnswer::Uncertain)),
            "AtMostOnce must never fall back after response headers arrived"
        );
        assert_eq!(third.counts(), (0, 0), "second way was never dialled");
    }

    /// A Commit that receives HTTP 200 OK headers whose body is then lost or
    /// unreadable returns `PairingOutcomeUnknown` (not `PairingConnectionFailed`)
    /// and never retries another way.
    #[tokio::test]
    async fn commit_with_truncated_200_body_returns_uncertain_without_retry() {
        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let (truncated_addr, truncated_task) =
            start_custom_tls_stand_in(standing_in(&pinned), "{truncated").await;
        let backup = DirectStandIn::start(&pinned, Treating::Answering).await;
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(250),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x64; InviteToken::LEN]);
        let commit = EnrollmentRequest {
            protocol_version: crate::PairingProtocol::CURRENT.version,
            phase: crate::EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };

        let err = dial_enrollment(
            &[Way::Direct(truncated_addr), Way::Direct(backup.address)],
            pinned.fingerprint(),
            &token,
            &peer,
            dialer,
            crate::PairingProtocol::CURRENT,
            &commit,
        )
        .await
        .expect_err("truncated 200 body on Commit must fail as uncertain");

        assert_eq!(err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(backup.counts(), (0, 0), "backup way was never dialled");
        truncated_task.abort();
    }

    /// A `RelayWays` router dispatching to distinct stand-in relays by address
    /// so tests can observe per-relay joins and Commit counts independently.
    struct MultiStandInRelays {
        primary_url: &'static str,
        primary: Arc<StandInRelay>,
        backup: Arc<StandInRelay>,
    }

    impl RelayWays for MultiStandInRelays {
        fn served_through(&self, _relay: &str) -> Option<String> {
            None
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(&self, relay: String, server: Fingerprint, wanted: Wanted) -> RelayJoin {
            if relay == self.primary_url {
                self.primary.join(relay, server, wanted)
            } else {
                self.backup.join(relay, server, wanted)
            }
        }
    }

    /// Enrolment Commit delivered over a Relay byte join whose reply is lost
    /// immediately after delivery submits exactly once across all ways, returns
    /// `PairingOutcomeUnknown`, and never falls back to another Relay or way.
    #[tokio::test]
    async fn commit_with_lost_reply_over_relay_byte_join_never_retries_another_way() {
        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();

        // A direct address that refuses TCP immediately, followed by two
        // eligible Relay byte-join ways: primary swallows Commit after delivery,
        // backup would answer if retried.
        let closed = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let refused_addr = closed.local_addr().unwrap();
        drop(closed);

        let primary_url = "https://relay-primary.invalid";
        let backup_url = "https://relay-backup.invalid";
        let primary = Arc::new(StandInRelay {
            tls: standing_in(&pinned),
            treating: Treating::Swallowing,
            body: r#"{"hostname":"desk","protocol_version":147}"#,
            joined: AtomicU64::new(0),
            asked: Arc::new(AtomicU64::new(0)),
        });
        let backup = Arc::new(StandInRelay {
            tls: standing_in(&pinned),
            treating: Treating::Answering,
            body: r#"{"hostname":"desk","protocol_version":147}"#,
            joined: AtomicU64::new(0),
            asked: Arc::new(AtomicU64::new(0)),
        });
        let relays = Arc::new(MultiStandInRelays {
            primary_url,
            primary: Arc::clone(&primary),
            backup: Arc::clone(&backup),
        });
        let given = GivenRelays::default();
        let _ = given.set(relays);
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: given,
            wsl: Arc::new(crate::UnsupportedWslTransport),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let token = InviteToken::from_bytes([0x65; InviteToken::LEN]);
        let commit = EnrollmentRequest {
            protocol_version: crate::PairingProtocol::CURRENT.version,
            phase: crate::EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        };

        let err = dial_enrollment(
            &[
                Way::Direct(refused_addr),
                Way::Relay(primary_url.to_owned()),
                Way::Relay(backup_url.to_owned()),
            ],
            pinned.fingerprint(),
            &token,
            &peer,
            dialer,
            crate::PairingProtocol::CURRENT,
            &commit,
        )
        .await
        .expect_err("lost Commit reply over Relay byte join must fail as uncertain");

        assert_eq!(err.code, SessionErrorCode::PairingOutcomeUnknown);
        assert_eq!(
            primary.joined.load(Ordering::Acquire),
            1,
            "primary relay joined once"
        );
        assert_eq!(
            primary.asked.load(Ordering::Acquire),
            1,
            "primary relay received exactly one Commit"
        );
        assert_eq!(
            backup.joined.load(Ordering::Acquire),
            0,
            "backup relay was never joined after uncertain Commit"
        );
        assert_eq!(
            backup.asked.load(Ordering::Acquire),
            0,
            "backup relay never received a duplicate Commit"
        );
    }

    #[tokio::test]
    async fn standard_dialer_rejects_ineligible_direct_candidates_and_skips_to_eligible_ways() {
        use std::net::SocketAddrV6;

        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_00B7;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let tls = standing_in(&pinned);
        let server_task = tokio::spawn(async move {
            let stream = wsl_listener.accept().await.unwrap();
            let tls_stream = tls.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let standard_dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::STANDARD,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };

        // Ineligible direct addresses are refused by both `dials` and `open_connection`.
        let ineligible = [
            Way::Direct("169.254.1.2:7777".parse().unwrap()),
            Way::Direct("[fe80::1]:7777".parse().unwrap()),
            Way::Direct(SocketAddr::V6(SocketAddrV6::new(
                "2001:db8::1".parse().unwrap(),
                7777,
                0,
                3,
            ))),
            Way::Direct("127.0.0.1:7777".parse().unwrap()),
            Way::Direct("[::1]:7777".parse().unwrap()),
            Way::Direct("[::ffff:127.0.0.1]:7777".parse().unwrap()),
            Way::Direct("0.0.0.0:7777".parse().unwrap()),
            Way::Direct("224.0.0.1:7777".parse().unwrap()),
            Way::Direct("255.255.255.255:7777".parse().unwrap()),
            Way::Direct("192.168.1.20:0".parse().unwrap()),
        ];
        let interest = watch::Sender::new(());
        for way in &ineligible {
            assert!(
                !standard_dialer.dials(way),
                "standard dialer must skip {way}"
            );
            let err = open_connection(way, &standard_dialer, Wanted(interest.subscribe()))
                .await
                .err()
                .expect("open_connection must refuse ineligible direct way");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }

        // Eligible LAN, VPN, ULA, mapped IPv4, global, and WSL ways stay dialled.
        for eligible in [
            Way::Direct("192.168.1.20:7777".parse().unwrap()),
            Way::Direct("100.64.0.7:7777".parse().unwrap()),
            Way::Direct("[::ffff:192.168.1.20]:7777".parse().unwrap()),
            Way::Direct("[fd7a:115c::1]:7777".parse().unwrap()),
            Way::Direct("[2001:db8::1]:7777".parse().unwrap()),
            Way::Wsl { port: wsl_port },
        ] {
            assert!(
                standard_dialer.dials(&eligible),
                "standard dialer must allow {eligible}"
            );
        }

        // Carrier skips ineligible direct ways without failing the remaining eligible way.
        let client =
            paired_http_client(pinned.fingerprint(), &peer, None, standard_dialer).unwrap();
        let mut ways = ineligible.to_vec();
        ways.push(Way::Wsl { port: wsl_port });
        let mut asked = Asked::default();
        let (winner, _carrier) = client
            .carrier(&ways, &mut asked)
            .await
            .expect("eligible WSL way still succeeds after ineligible direct ways are skipped");
        assert_eq!(winner, Way::Wsl { port: wsl_port });
        server_task.abort();
    }

    #[tokio::test]
    async fn active_connections_tracks_selected_work_carrier_and_same_kind_overlapping_connections()
    {
        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let tls1 = standing_in(&pinned);
        let tls2 = standing_in(&pinned);
        let tls_wsl = standing_in(&pinned);

        let tcp1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = tcp1.local_addr().unwrap();
        let task1 = tokio::spawn(async move {
            let (stream, _) = tcp1.accept().await.unwrap();
            let tls_stream = tls1.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let tcp2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = tcp2.local_addr().unwrap();
        let task2 = tokio::spawn(async move {
            let (stream, _) = tcp2.accept().await.unwrap();
            let tls_stream = tls2.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_00B8;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let wsl_task = tokio::spawn(async move {
            let stream = wsl_listener.accept().await.unwrap();
            let tls_stream = tls_wsl.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();

        // Open TWO same-kind DirectTcp connections (addr1 & addr2) -> overlapping count == 2.
        let mut asked = Asked::default();
        let _ = client
            .carrier(&[Way::Direct(addr1)], &mut asked)
            .await
            .expect("first direct TCP carrier");
        let _ = client
            .carrier(&[Way::Direct(addr2)], &mut asked)
            .await
            .expect("second direct TCP carrier");
        client.note_active_work_carrier(CarrierKind::Http2Tcp);

        let same_kind = client.active_connections();
        assert_eq!(same_kind.len(), 1);
        assert_eq!(
            same_kind[0].path,
            shaman_protocol::ServingPathKind::DirectTcp
        );
        assert_eq!(same_kind[0].connections, 2);
        assert!(same_kind[0].carrying_selected_work);
        assert_eq!(
            same_kind[0].label(),
            "Direct · TCP · 2 connections · carrying selected work"
        );
        let snap = shaman_protocol::RemoteConnectivitySnapshot {
            remote: "peer".to_owned(),
            selected_work_path: Some(shaman_protocol::ServingPathKind::DirectTcp),
            connections: same_kind,
            validated_backup: None,
            attempts: Vec::new(),
            way_checks: Vec::new(),
            last_check_age_ms: None,
            udp_suppressed: false,
            diagnostic_reason: None,
            network_report: None,
            history: Vec::new(),
            redacted_history_copy: String::new(),
        };
        assert!(
            snap.has_overlapping_connections(),
            "two same-kind connections must count as overlapping"
        );

        // Now also open a higher-priority DirectWsl carrier while keeping active_work_path
        // tracked as DirectTcp -> DirectTcp stays marked carrying_selected_work = true!
        let _ = client
            .carrier(&[Way::Wsl { port: wsl_port }], &mut asked)
            .await
            .expect("overlapping WSL carrier");
        let mixed = client.active_connections();
        assert_eq!(mixed.len(), 2);
        let wsl_entry = mixed
            .iter()
            .find(|c| c.path == shaman_protocol::ServingPathKind::DirectWsl)
            .expect("DirectWsl entry");
        let tcp_entry = mixed
            .iter()
            .find(|c| c.path == shaman_protocol::ServingPathKind::DirectTcp)
            .expect("DirectTcp entry");
        assert!(
            !wsl_entry.carrying_selected_work,
            "idle higher-priority WSL carrier must not steal carrying_selected_work"
        );
        assert!(
            tcp_entry.carrying_selected_work,
            "tracked active_work_path (DirectTcp) must remain carrying_selected_work"
        );

        // Switching active_work_path to DirectWsl flips carrying_selected_work cleanly.
        client.note_active_work_carrier(CarrierKind::Http2Wsl);
        let switched = client.active_connections();
        assert!(
            switched
                .iter()
                .find(|c| c.path == shaman_protocol::ServingPathKind::DirectWsl)
                .unwrap()
                .carrying_selected_work
        );
        assert!(
            !switched
                .iter()
                .find(|c| c.path == shaman_protocol::ServingPathKind::DirectTcp)
                .unwrap()
                .carrying_selected_work
        );

        task1.abort();
        task2.abort();
        wsl_task.abort();
    }

    #[tokio::test]
    async fn live_connection_records_track_same_kind_fresh_at_same_address_draining_and_quiet_subscriptions()
     {
        use http_body_util::{BodyExt, Full, StreamBody};
        use shaman_protocol::{ConnectionDirection, ConnectionWorkState, SubscriptionKind};
        use tokio::net::TcpListener;

        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let tls1 = standing_in(&pinned);
        let tls2 = standing_in(&pinned);
        let tls_wsl = standing_in(&pinned);

        // Accept multiple connections on addr1 so we can open a fresh connection
        // at the exact same address after retiring the first one.
        let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let task1 = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener1.accept().await else {
                    break;
                };
                let tls = tls1.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) = tls.accept(stream).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(
                        |req: hyper::Request<hyper::body::Incoming>| async move {
                            let path = req.uri().path().to_owned();
                            if path.ends_with("/events") || path.ends_with("/brokered-events") {
                                // Quiet open stream: never sends bytes, stays open until client drops.
                                let quiet = futures_util::stream::pending::<
                                    Result<hyper::body::Frame<Bytes>, std::convert::Infallible>,
                                >();
                                let body = http_body_util::BodyExt::boxed(StreamBody::new(quiet));
                                Ok::<_, std::convert::Infallible>(hyper::Response::new(body))
                            } else {
                                let body = http_body_util::BodyExt::boxed(Full::new(
                                    Bytes::from_static(b"ordinary-response-bytes"),
                                ));
                                Ok::<_, std::convert::Infallible>(hyper::Response::new(body))
                            }
                        },
                    );
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls_stream), service)
                        .await;
                });
            }
        });

        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let task2 = tokio::spawn(async move {
            let (stream, _) = listener2.accept().await.unwrap();
            let tls_stream = tls2.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let wsl_port = 0x5348_00B9;
        let wsl_listener = bus.wsl_transport().bind(None, wsl_port).unwrap();
        let wsl_task = tokio::spawn(async move {
            let stream = wsl_listener.accept().await.unwrap();
            let tls_stream = tls_wsl.accept(stream).await.unwrap();
            let service = hyper::service::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(Full::new(
                    Bytes::from_static(b"ok"),
                )))
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await;
        });

        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();

        // 1. Open TWO simultaneous same-kind DirectTcp connections + one supported local WSL connection.
        let mut asked = Asked::default();
        let (_, carrier1) = client
            .carrier(&[Way::Direct(addr1)], &mut asked)
            .await
            .expect("first direct TCP carrier");
        let (_, _carrier2) = client
            .carrier(&[Way::Direct(addr2)], &mut asked)
            .await
            .expect("second direct TCP carrier");
        let (_, _wsl_carrier) = client
            .carrier(&[Way::Wsl { port: wsl_port }], &mut asked)
            .await
            .expect("WSL local carrier");

        let initial = client.live_connection_records("Studio");
        assert_eq!(initial.len(), 3, "two TCP + one WSL must all be distinct");
        let conn1_id = carrier1.observation.connection_id();
        let conn1_path = initial
            .iter()
            .find(|r| r.connection_id == conn1_id)
            .expect("conn1 present")
            .primary
            .as_ref()
            .expect("conn1 primary")
            .path_id
            .clone();
        // Distinct opaque connection IDs and distinct path instance IDs across all 3 connections.
        let unique_conn_ids: std::collections::HashSet<_> =
            initial.iter().map(|r| r.connection_id.as_str()).collect();
        let unique_path_ids: std::collections::HashSet<_> = initial
            .iter()
            .filter_map(|r| r.primary.as_ref().map(|p| p.path_id.as_str()))
            .collect();
        assert_eq!(unique_conn_ids.len(), 3);
        assert_eq!(unique_path_ids.len(), 3);
        assert!(initial.iter().all(|r| {
            r.direction == ConnectionDirection::Outgoing
                && r.work_state == ConnectionWorkState::Idle
                && r.subscriptions.is_empty()
        }));

        // 2. Ordinary request with response bytes must NOT infer work activity.
        let rpc_resp = carrier1
            .clone()
            .send(
                http::Request::get("/v1/sessions")
                    .body(RequestBody::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .ok()
            .expect("ordinary RPC succeeds");
        let rpc_bytes = rpc_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&rpc_bytes[..], b"ordinary-response-bytes");
        let after_rpc = client.live_connection_records("Studio");
        assert!(
            after_rpc
                .iter()
                .all(|r| r.work_state == ConnectionWorkState::Idle && r.subscriptions.is_empty()),
            "bytes on an ordinary request must never mark a connection as carrying work"
        );

        // 3. Open TWO simultaneous subscriptions on carrier1 (one quiet session stream + one brokered stream).
        let quiet_sub = carrier1
            .clone()
            .send(
                http::Request::get("/v1/sessions/sess-quiet/events")
                    .body(RequestBody::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .ok()
            .expect("quiet session subscription opens");
        let brokered_sub = carrier1
            .clone()
            .send(
                http::Request::get("/v1/sessions/sub-2/brokered-events")
                    .body(RequestBody::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .ok()
            .expect("second subscription opens");

        let with_subs = client.live_connection_records("Studio");
        let rec1 = with_subs
            .iter()
            .find(|r| r.connection_id == conn1_id)
            .expect("conn1 present");
        assert_eq!(rec1.work_state, ConnectionWorkState::CarryingWork);
        assert_eq!(rec1.subscriptions.len(), 2);
        assert!(rec1.subscriptions.iter().any(|s| {
            s.kind == SubscriptionKind::SessionEvents
                && s.session_id.as_deref() == Some("sess-quiet")
        }));
        assert!(rec1.subscriptions.iter().any(|s| {
            s.kind == SubscriptionKind::BrokeredSubagentEvents
                && s.session_id.as_deref() == Some("sub-2")
        }));
        // The other two connections (including higher-priority WSL) must remain Idle!
        for other in with_subs.iter().filter(|r| r.connection_id != conn1_id) {
            assert_eq!(
                other.work_state,
                ConnectionWorkState::Idle,
                "other connection must remain idle and never be selected by preference"
            );
            assert!(other.subscriptions.is_empty());
        }

        // 4. Retire standing connection at addr1 and open a FRESH connection at the SAME address addr1.
        client.over(&Way::Direct(addr1)).retire_standing();
        drop(carrier1);
        let (_, fresh_carrier) = client
            .carrier(&[Way::Direct(addr1)], &mut asked)
            .await
            .expect("fresh connection at same address");
        let fresh_id = fresh_carrier.observation.connection_id();
        assert_ne!(
            fresh_id, conn1_id,
            "fresh connection at the same address must get a fresh opaque connection ID"
        );

        let overlapping_draining = client.live_connection_records("Studio");
        let draining_rec = overlapping_draining
            .iter()
            .find(|r| r.connection_id == conn1_id)
            .expect("draining connection must stay visible while subscriptions remain open");
        assert_eq!(draining_rec.work_state, ConnectionWorkState::Draining);
        assert_eq!(draining_rec.subscriptions.len(), 2);

        let fresh_rec = overlapping_draining
            .iter()
            .find(|r| r.connection_id == fresh_id)
            .expect("fresh connection visible beside draining connection");
        assert_eq!(fresh_rec.work_state, ConnectionWorkState::Idle);
        assert_ne!(
            fresh_rec.primary.as_ref().unwrap().path_id,
            conn1_path,
            "fresh connection at same address must have a distinct path instance ID"
        );

        // 5. Drop both subscriptions; draining connection closes and disappears while fresh stays live.
        drop(quiet_sub);
        drop(brokered_sub);
        tokio::time::timeout(tokio::time::Duration::from_secs(2), async {
            loop {
                let live = client.live_connection_records("Studio");
                if !live.iter().any(|r| r.connection_id == conn1_id) {
                    break;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("draining connection should disappear on actual closure");

        let final_live = client.live_connection_records("Studio");
        assert!(final_live.iter().any(|r| r.connection_id == fresh_id));

        task1.abort();
        task2.abort();
        wsl_task.abort();
    }

    #[test]
    fn carrier_observation_promotes_backup_atomically_preserves_path_across_carrier_change_and_rejects_delayed_updates()
     {
        use crate::{CustomCarrier, CustomCarrierPaths, CustomUnanswered, ObservedBackupPath};
        use shaman_protocol::{
            BackupEvidence, MissingConnectionEvidence, RelayLegCarrier, ServingPathKind,
        };

        struct FakeMultipathCarrier {
            paths: StdMutex<Option<CustomCarrierPaths>>,
            closed: AtomicBool,
        }

        impl CustomCarrier for FakeMultipathCarrier {
            fn send(
                &self,
                _request: Request<RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                Result<http::Response<crate::BoxAnswerBody>, CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(CustomUnanswered {
                        delivered: false,
                        stale: true,
                    })
                })
            }

            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Acquire)
            }

            fn give_up(&self) {
                self.closed.store(true, Ordering::Release);
            }

            fn kind(&self) -> CarrierKind {
                CarrierKind::Http3DirectQuic
            }

            fn observed_paths(&self) -> Option<CustomCarrierPaths> {
                self.paths.lock().unwrap().clone()
            }
        }

        // 1. Custom carrier with no per-connection backup observation reports Incomplete ("Backup unknown").
        let incomplete_carrier: Arc<dyn CustomCarrier> = Arc::new(FakeMultipathCarrier {
            paths: StdMutex::new(None),
            closed: AtomicBool::new(false),
        });
        let incomplete_obs = CarrierObservation::new_custom(&incomplete_carrier);
        let incomplete_rec = incomplete_obs.snapshot(&"a".repeat(64), "Studio").unwrap();
        assert_eq!(incomplete_rec.backup_evidence, BackupEvidence::Incomplete);
        assert_eq!(incomplete_rec.backup_summary_label(), "Backup unknown");
        assert!(!incomplete_rec.has_complete_no_backup());
        assert!(
            incomplete_rec
                .missing_evidence
                .contains(&MissingConnectionEvidence::Backups)
        );

        // 2. Multipath carrier: Direct primary (r1) + validated Relay QUIC UDP backup (r2).
        let fake = Arc::new(FakeMultipathCarrier {
            paths: StdMutex::new(Some(CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: Some(1),
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: vec![ObservedBackupPath {
                    route_id: 2,
                    kind: CarrierKind::Http3Relay,
                    local_relay_udp: Some(true),
                }],
                backup_evidence_complete: true,
            })),
            closed: AtomicBool::new(false),
        });
        let carrier_dyn: Arc<dyn CustomCarrier> = fake.clone();
        let obs = CarrierObservation::new_custom(&carrier_dyn);
        let before = obs.snapshot(&"a".repeat(64), "Studio").unwrap();
        let conn_id = before.connection_id.clone();
        assert_eq!(before.backups.len(), 1);
        let backup_path_id = before.backups[0].path_id.clone();
        assert_eq!(before.backups[0].kind, ServingPathKind::RelayQuic);
        assert_eq!(
            before.backups[0].this_device_carrier,
            Some(RelayLegCarrier::Udp)
        );
        assert_eq!(before.backups[0].remote_carrier, None);

        // 3. Atomic promotion to r2 (seq 2): backup moves into primary with exact same path_id,
        //    backups becomes empty (old primary not ready without fresh validation).
        *fake.paths.lock().unwrap() = Some(CustomCarrierPaths {
            observation_seq: 2,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(true),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });
        let promoted = obs.snapshot(&"a".repeat(64), "Studio").unwrap();
        assert_eq!(promoted.connection_id, conn_id);
        assert_eq!(promoted.primary.as_ref().unwrap().path_id, backup_path_id);
        assert_eq!(
            promoted.primary.as_ref().unwrap().kind,
            ServingPathKind::RelayQuic
        );
        assert!(promoted.backups.is_empty());
        assert!(promoted.has_complete_no_backup());

        // 4. Local relay leg changes UDP -> WebSocket on same route r2 (seq 3):
        //    preserves connection_id and path_id; far leg stays unknown.
        *fake.paths.lock().unwrap() = Some(CustomCarrierPaths {
            observation_seq: 3,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(false),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });
        let ws = obs.snapshot(&"a".repeat(64), "Studio").unwrap();
        assert_eq!(ws.connection_id, conn_id);
        assert_eq!(ws.primary.as_ref().unwrap().path_id, backup_path_id);
        assert_eq!(
            ws.primary.as_ref().unwrap().this_device_carrier,
            Some(RelayLegCarrier::WebSocket)
        );
        assert_eq!(ws.primary.as_ref().unwrap().remote_carrier, None);

        // 5. Delayed path update (seq 1 < 3) MUST be rejected and cannot revert WebSocket or resurrect backup.
        *fake.paths.lock().unwrap() = Some(CustomCarrierPaths {
            observation_seq: 1,
            primary_route_id: Some(1),
            primary_kind: CarrierKind::Http3DirectQuic,
            primary_local_relay_udp: None,
            validated_backups: vec![ObservedBackupPath {
                route_id: 2,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
            }],
            backup_evidence_complete: true,
        });
        let after_delayed = obs.snapshot(&"a".repeat(64), "Studio").unwrap();
        assert_eq!(
            after_delayed.primary.as_ref().unwrap().kind,
            ServingPathKind::RelayQuic
        );
        assert_eq!(
            after_delayed.primary.as_ref().unwrap().this_device_carrier,
            Some(RelayLegCarrier::WebSocket)
        );
        assert!(after_delayed.backups.is_empty());
    }

    #[tokio::test]
    async fn quic_draining_beside_real_http2_replacement_keeps_distinct_ids_until_closure() {
        use crate::{CustomCarrier, CustomCarrierPaths, CustomUnanswered};
        use shaman_protocol::{
            BackupEvidence, ConnectionWorkState, ServingPathKind, SubscriptionKind,
        };

        struct DrainingQuicCarrier {
            closed: AtomicBool,
            paths: CustomCarrierPaths,
        }

        impl CustomCarrier for DrainingQuicCarrier {
            fn send(
                &self,
                _request: Request<RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                Result<http::Response<crate::BoxAnswerBody>, CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(CustomUnanswered {
                        delivered: false,
                        stale: true,
                    })
                })
            }

            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Acquire)
            }

            fn give_up(&self) {
                self.closed.store(true, Ordering::Release);
            }

            fn kind(&self) -> CarrierKind {
                CarrierKind::Http3Relay
            }

            fn observed_paths(&self) -> Option<CustomCarrierPaths> {
                Some(self.paths.clone())
            }
        }

        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let acceptor = standing_in(&pinned);

        // Real HTTP/2 direct server for replacement connection C.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let h2_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(|_req: Request<Incoming>| async {
                        Ok::<_, std::convert::Infallible>(http::Response::new(Full::new(
                            Bytes::from_static(b"ok"),
                        )))
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls_stream), service)
                        .await;
                });
            }
        });

        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();

        // 1. Install QUIC Relay connection A as standing on Way::Direct(addr) and bind a live subscription.
        let quic_a = Arc::new(DrainingQuicCarrier {
            closed: AtomicBool::new(false),
            paths: CustomCarrierPaths {
                observation_seq: 2,
                primary_route_id: Some(2),
                primary_kind: CarrierKind::Http3Relay,
                primary_local_relay_udp: Some(false),
                validated_backups: Vec::new(),
                backup_evidence_complete: true,
            },
        });
        let quic_a_dyn: Arc<dyn CustomCarrier> = quic_a.clone();
        let carrier_a = Carrier::from_custom(
            quic_a_dyn,
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let conn_a_id = carrier_a.observation.connection_id();
        let sub_a = carrier_a.observation.bind_subscription(
            SubscriptionKind::SessionEvents,
            Some("sess-handoff".to_owned()),
        );
        client.track_carrier(&carrier_a);
        client.over(&Way::Direct(addr)).install_standing(carrier_a);

        // 2. Retire QUIC connection A so it drains while holding its subscription, then dial a REAL
        //    HTTP/2 replacement connection C at the exact same address.
        client.over(&Way::Direct(addr)).retire_standing();
        let mut asked = Asked::default();
        let (_, carrier_c) = client
            .carrier(&[Way::Direct(addr)], &mut asked)
            .await
            .expect("real HTTP/2 replacement C connects");
        let conn_c_id = carrier_c.observation.connection_id();
        assert_ne!(
            conn_c_id, conn_a_id,
            "fresh HTTP/2 replacement C must get a distinct opaque connection_id"
        );

        // Both draining QUIC A and fresh HTTP/2 C are visible simultaneously.
        let overlapping = client.live_connection_records("Studio");
        let rec_a = overlapping
            .iter()
            .find(|r| r.connection_id == conn_a_id)
            .expect("draining QUIC A visible beside replacement C");
        assert_eq!(rec_a.work_state, ConnectionWorkState::Draining);
        assert_eq!(
            rec_a.primary.as_ref().unwrap().kind,
            ServingPathKind::RelayQuic
        );
        assert_eq!(rec_a.subscriptions.len(), 1);

        let rec_c = overlapping
            .iter()
            .find(|r| r.connection_id == conn_c_id)
            .expect("real HTTP/2 replacement C visible beside draining A");
        assert_eq!(
            rec_c.primary.as_ref().unwrap().kind,
            ServingPathKind::DirectTcp
        );
        assert_eq!(rec_c.backup_evidence, BackupEvidence::Complete);
        assert!(rec_c.has_complete_no_backup());
        assert_ne!(
            rec_c.primary.as_ref().unwrap().path_id,
            rec_a.primary.as_ref().unwrap().path_id
        );

        // 3. Close draining QUIC A -> A disappears while real HTTP/2 replacement C stays live.
        drop(sub_a);
        quic_a.give_up();
        let after_close = client.live_connection_records("Studio");
        assert!(!after_close.iter().any(|r| r.connection_id == conn_a_id));
        assert!(after_close.iter().any(|r| r.connection_id == conn_c_id));

        drop(carrier_c);
        h2_task.abort();
    }

    #[test]
    fn live_connection_primary_and_backup_ages_ignore_probes_and_invalidate_on_wake_roam() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        use shaman_protocol::{BackupPathState, RelayLegCarrier, ServingPathKind};

        struct StubMultipathCarrier {
            primary_last_response: Mutex<Option<Instant>>,
            backups: Mutex<Vec<crate::CustomBackupObservation>>,
        }

        impl crate::CustomCarrier for StubMultipathCarrier {
            fn send(
                &self,
                _request: http::Request<RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<http::Response<crate::BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(crate::CustomUnanswered {
                        delivered: false,
                        stale: false,
                    })
                })
            }

            fn is_closed(&self) -> bool {
                false
            }

            fn give_up(&self) {}

            fn primary_path_instance_id(&self) -> Option<u64> {
                Some(1)
            }

            fn primary_last_response_at(&self) -> Option<Instant> {
                *self.primary_last_response.lock().unwrap()
            }

            fn backup_observations(&self) -> Vec<crate::CustomBackupObservation> {
                self.backups.lock().unwrap().clone()
            }

            fn kind(&self) -> CarrierKind {
                CarrierKind::Http3DirectQuic
            }
        }

        let t0 = Instant::now();
        let t_primary_resp = t0 + Duration::from_secs(2);
        let t_backup1_val = t0 + Duration::from_secs(5);
        let t_backup2_val = t0 + Duration::from_secs(8);

        let carrier: Arc<StubMultipathCarrier> = Arc::new(StubMultipathCarrier {
            primary_last_response: Mutex::new(Some(t_primary_resp)),
            backups: Mutex::new(vec![
                crate::CustomBackupObservation {
                    route_id: 2,
                    kind: CarrierKind::Http3Relay,
                    local_relay_udp: Some(true),
                    state: BackupPathState::Ready,
                    last_validation_at: Some(t_backup1_val),
                    smoothed_rtt: Some((Duration::from_millis(38), t_backup1_val)),
                },
                crate::CustomBackupObservation {
                    route_id: 3,
                    kind: CarrierKind::Http3DirectQuic,
                    local_relay_udp: None,
                    state: BackupPathState::AwaitingValidation,
                    last_validation_at: None,
                    smoothed_rtt: None,
                },
            ]),
        });
        let custom_dyn: Arc<dyn crate::CustomCarrier> = carrier.clone();
        let obs = CarrierObservation::new_custom(&custom_dyn);
        let fp = "a".repeat(64);

        // 1. At t0 + 10s: primary response age is 8s, backup #2 validation age is 5s,
        //    backup #3 is AwaitingValidation with no validation age.
        let t_check = t0 + Duration::from_secs(10);
        let rec = obs
            .snapshot_at(&fp, "Studio", t_check)
            .expect("live connection");
        assert_eq!(
            rec.primary.as_ref().and_then(|p| p.last_response_age_ms),
            Some(8_000)
        );
        assert_eq!(rec.backups.len(), 2);
        assert_eq!(rec.backups[0].kind, ServingPathKind::RelayQuic);
        assert_eq!(
            rec.backups[0].this_device_carrier,
            Some(RelayLegCarrier::Udp)
        );
        assert_eq!(rec.backups[0].state, BackupPathState::Ready);
        assert_eq!(rec.backups[0].last_validation_age_ms, Some(5_000));
        assert_eq!(rec.backups[1].state, BackupPathState::AwaitingValidation);
        assert_eq!(rec.backups[1].last_validation_age_ms, None);

        // 2. Advancing clock without a response (simulating probe sent or heartbeat
        //    with no peer reply) ages BOTH primary and backup independently without resetting.
        let t_later = t0 + Duration::from_secs(20);
        let rec_later = obs
            .snapshot_at(&fp, "Studio", t_later)
            .expect("live connection");
        assert_eq!(
            rec_later
                .primary
                .as_ref()
                .and_then(|p| p.last_response_age_ms),
            Some(18_000)
        );
        assert_eq!(rec_later.backups[0].last_validation_age_ms, Some(15_000));

        // 3. Wake / roam invalidates pre-wake backup validation evidence immediately,
        //    while keeping the connection record alive.
        let t_wake = t0 + Duration::from_secs(22);
        obs.invalidate_evidence_at(t_wake);
        let rec_wake = obs
            .snapshot_at(&fp, "Studio", t_wake + Duration::from_secs(1))
            .expect("live connection survives");
        assert_eq!(
            rec_wake.backups[0].state,
            BackupPathState::AwaitingValidation,
            "pre-wake backup must lose Ready status on wake/roam"
        );
        assert_eq!(rec_wake.backups[0].last_validation_age_ms, None);
        // Primary age is still honest (21s since t_primary_resp), not falsely refreshed.
        assert_eq!(
            rec_wake
                .primary
                .as_ref()
                .and_then(|p| p.last_response_age_ms),
            Some(21_000)
        );

        // 4. An independently confirmed post-wake survivor (validated AFTER t_wake)
        //    regains Ready with its own fresh validation age, while unconfirmed
        //    pre-wake backup stays AwaitingValidation.
        let t_confirmed = t_wake + Duration::from_secs(3);
        {
            let mut backups = carrier.backups.lock().unwrap();
            backups[0].last_validation_at = Some(t_backup2_val); // still < t_wake
            backups[1].state = BackupPathState::Ready;
            backups[1].last_validation_at = Some(t_confirmed);
        }
        let rec_after = obs
            .snapshot_at(&fp, "Studio", t_confirmed + Duration::from_secs(2))
            .expect("live connection");
        assert_eq!(
            rec_after.backups[0].state,
            BackupPathState::AwaitingValidation,
            "backup with pre-wake validation timestamp must remain invalidated"
        );
        assert_eq!(rec_after.backups[0].last_validation_age_ms, None);
        assert_eq!(
            rec_after.backups[1].state,
            BackupPathState::Ready,
            "confirmed post-wake survivor must be Ready"
        );
        assert_eq!(rec_after.backups[1].last_validation_age_ms, Some(2_000));

        // 5. Body-frame activity newer than header-only transport timestamp freshens
        //    primary response age without resetting independent backup validation age.
        let t_body_frame = t_confirmed + Duration::from_secs(1);
        obs.note_primary_response_at(t_body_frame);
        let rec_stream = obs
            .snapshot_at(&fp, "Studio", t_confirmed + Duration::from_secs(2))
            .expect("live connection");
        assert_eq!(
            rec_stream
                .primary
                .as_ref()
                .and_then(|p| p.last_response_age_ms),
            Some(1_000),
            "fresher body-frame timestamp must win over older header-only transport timestamp"
        );
        assert_eq!(
            rec_stream.backups[1].last_validation_age_ms,
            Some(2_000),
            "primary body-frame progress must not alter backup validation age"
        );
    }

    #[tokio::test]
    async fn history_records_independent_a_and_b_while_map_closed_replacement_and_retention_bounds()
    {
        use shaman_protocol::{
            CONNECTIVITY_HISTORY_TTL, ConnectivityHistory, ConnectivityTransitionKind,
            MAX_HISTORY_EVENTS_PER_REMOTE, MAX_HISTORY_EVENTS_TOTAL, RelayLegCarrier,
            ServingPathKind,
        };
        use std::sync::atomic::AtomicU64;

        struct HookableMultipathCarrier {
            closed: AtomicBool,
            paths: StdMutex<crate::CustomCarrierPaths>,
            hook: StdMutex<Option<Arc<dyn Fn() + Send + Sync>>>,
        }

        impl HookableMultipathCarrier {
            fn update_paths(&self, next: crate::CustomCarrierPaths) {
                *self.paths.lock().unwrap() = next;
                if let Some(hook) = self.hook.lock().unwrap().clone() {
                    hook();
                }
            }

            fn close_now(&self) {
                self.closed.store(true, Ordering::Release);
                if let Some(hook) = self.hook.lock().unwrap().clone() {
                    hook();
                }
            }
        }

        impl CustomCarrier for HookableMultipathCarrier {
            fn send(
                &self,
                _request: Request<RequestBody>,
            ) -> BoxFuture<
                'static,
                std::result::Result<http::Response<BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                unreachable!("passive timeline test performs zero network sends")
            }
            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Acquire)
            }
            fn give_up(&self) {
                self.close_now();
            }
            fn observed_paths(&self) -> Option<crate::CustomCarrierPaths> {
                Some(self.paths.lock().unwrap().clone())
            }
            fn set_observation_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
                *self.hook.lock().unwrap() = Some(hook);
            }
            fn kind(&self) -> CarrierKind {
                self.paths.lock().unwrap().primary_kind
            }
        }

        let clock_ms = Arc::new(AtomicU64::new(1_000));
        let history = Arc::new(StdMutex::new(ConnectivityHistory::default()));
        let history_for_observer = Arc::clone(&history);
        let clock_for_observer = Arc::clone(&clock_ms);
        let observer: ConnectivityObserver = Arc::new(move |event| {
            let now = clock_for_observer.load(Ordering::Acquire);
            history_for_observer
                .lock()
                .unwrap()
                .record_event("Studio", event, now);
        });

        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let mut client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();
        client.connectivity_observer = Some(observer);
        let addr_a: std::net::SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let addr_b: std::net::SocketAddr = "127.0.0.1:41002".parse().unwrap();

        // Map is CLOSED (nobody calls `live_connection_records()`).
        // Establish independent connections A and B on the same remote.
        let mock_a = Arc::new(HookableMultipathCarrier {
            closed: AtomicBool::new(false),
            paths: StdMutex::new(crate::CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: Some(1),
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: Vec::new(),
                backup_evidence_complete: true,
            }),
            hook: StdMutex::new(None),
        });
        let mock_b = Arc::new(HookableMultipathCarrier {
            closed: AtomicBool::new(false),
            paths: StdMutex::new(crate::CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: Some(10),
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: Vec::new(),
                backup_evidence_complete: true,
            }),
            hook: StdMutex::new(None),
        });
        let carrier_a = Carrier::from_custom(
            mock_a.clone(),
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let carrier_b = Carrier::from_custom(
            mock_b.clone(),
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let id_a = carrier_a.observation.connection_id();
        let id_b = carrier_b.observation.connection_id();
        client.track_carrier(&carrier_a);
        client
            .over(&Way::Direct(addr_a))
            .install_standing(carrier_a);
        clock_ms.store(2_000, Ordering::Release);
        client.track_carrier(&carrier_b);
        client
            .over(&Way::Direct(addr_b))
            .install_standing(carrier_b);

        // While map is closed:
        // 1. A gains validated relay backup (UDP), then promotes it, then switches carrier UDP -> WebSocket -> UDP.
        // 2. Identical routine heartbeat update on A (same seq/state) must be excluded.
        // 3. B independently gains and loses a backup without affecting A.
        clock_ms.store(3_000, Ordering::Release);
        mock_a.update_paths(crate::CustomCarrierPaths {
            observation_seq: 2,
            primary_route_id: Some(1),
            primary_kind: CarrierKind::Http3DirectQuic,
            primary_local_relay_udp: None,
            validated_backups: vec![crate::ObservedBackupPath {
                route_id: 2,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
            }],
            backup_evidence_complete: true,
        });
        clock_ms.store(4_000, Ordering::Release);
        // Routine heartbeat / identical revalidation must NOT record an event.
        mock_a.update_paths(crate::CustomCarrierPaths {
            observation_seq: 3,
            primary_route_id: Some(1),
            primary_kind: CarrierKind::Http3DirectQuic,
            primary_local_relay_udp: None,
            validated_backups: vec![crate::ObservedBackupPath {
                route_id: 2,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
            }],
            backup_evidence_complete: true,
        });
        clock_ms.store(5_000, Ordering::Release);
        // Promote relay backup on A (PathChanged DirectQuic -> RelayQuic, not BackupLost).
        mock_a.update_paths(crate::CustomCarrierPaths {
            observation_seq: 4,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(true),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });
        clock_ms.store(6_000, Ordering::Release);
        // Carrier switch on A: UDP -> WebSocket -> UDP (reversal must NOT be hidden).
        mock_a.update_paths(crate::CustomCarrierPaths {
            observation_seq: 5,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(false),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });
        clock_ms.store(7_000, Ordering::Release);
        mock_a.update_paths(crate::CustomCarrierPaths {
            observation_seq: 6,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(true),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });

        // Independent changes on B while map is still closed.
        clock_ms.store(8_000, Ordering::Release);
        mock_b.update_paths(crate::CustomCarrierPaths {
            observation_seq: 2,
            primary_route_id: Some(10),
            primary_kind: CarrierKind::Http3DirectQuic,
            primary_local_relay_udp: None,
            validated_backups: vec![crate::ObservedBackupPath {
                route_id: 11,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
            }],
            backup_evidence_complete: true,
        });
        clock_ms.store(9_000, Ordering::Release);
        mock_b.update_paths(crate::CustomCarrierPaths {
            observation_seq: 3,
            primary_route_id: Some(10),
            primary_kind: CarrierKind::Http3DirectQuic,
            primary_local_relay_udp: None,
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        });

        // Reopen map and verify A's and B's independent histories were recorded while closed.
        let entries_before_replace = history.lock().unwrap().entries_for_remote("Studio", 10_000);
        let a_transitions: Vec<ConnectivityTransitionKind> = entries_before_replace
            .iter()
            .rev()
            .filter(|e| e.connection_id.as_deref() == Some(id_a.as_str()))
            .map(|e| e.transition)
            .collect();
        assert_eq!(
            a_transitions,
            vec![
                ConnectivityTransitionKind::Connected,
                ConnectivityTransitionKind::BackupReady,
                ConnectivityTransitionKind::PathChanged,
                ConnectivityTransitionKind::CarrierChanged,
                ConnectivityTransitionKind::CarrierChanged,
            ],
            "A must record establishment, backup ready, handoff, and carrier reversal without routine heartbeats"
        );
        let b_transitions: Vec<ConnectivityTransitionKind> = entries_before_replace
            .iter()
            .rev()
            .filter(|e| e.connection_id.as_deref() == Some(id_b.as_str()))
            .map(|e| e.transition)
            .collect();
        assert_eq!(
            b_transitions,
            vec![
                ConnectivityTransitionKind::Connected,
                ConnectivityTransitionKind::BackupReady,
                ConnectivityTransitionKind::BackupLost,
            ],
            "B must keep its own independent timeline"
        );

        // Replace A (and B) with fresh connection C via `install_replaced_winner`, then close A.
        clock_ms.store(12_000, Ordering::Release);
        let mock_c = Arc::new(HookableMultipathCarrier {
            closed: AtomicBool::new(false),
            paths: StdMutex::new(crate::CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: Some(20),
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: Vec::new(),
                backup_evidence_complete: true,
            }),
            hook: StdMutex::new(None),
        });
        let carrier_c = Carrier::from_custom(
            mock_c.clone(),
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let id_c = carrier_c.observation.connection_id();
        let ip_way = shaman_protocol::StagedDirectWay::Ip(
            shaman_protocol::DirectIpEndpoint::new(
                addr_a,
                None,
                shaman_protocol::IpProvenance::Manual,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        );
        client.install_replaced_winner(StagedDialWinner {
            way: shaman_protocol::StagedWay::Direct(ip_way),
            carrier: carrier_c,
            resolved_address: Some(addr_a),
            lan_candidate: None,
        });
        clock_ms.store(13_000, Ordering::Release);
        mock_a.close_now();

        let entries_after_replace = history.lock().unwrap().entries_for_remote("Studio", 15_000);
        let replaced_a = entries_after_replace
            .iter()
            .find(|e| {
                e.connection_id.as_deref() == Some(id_a.as_str())
                    && e.transition == ConnectivityTransitionKind::Replaced
            })
            .expect("A records Replaced pointing to C");
        assert_eq!(
            replaced_a.replacement_connection_id.as_deref(),
            Some(id_c.as_str())
        );
        assert!(
            entries_after_replace.iter().any(|e| {
                e.connection_id.as_deref() == Some(id_a.as_str())
                    && e.transition == ConnectivityTransitionKind::Disconnected
            }),
            "A records Disconnected on closure"
        );
        assert!(
            entries_after_replace.iter().any(|e| {
                e.connection_id.as_deref() == Some(id_c.as_str())
                    && e.transition == ConnectivityTransitionKind::Connected
            }),
            "C records its own Connected event"
        );

        // Verify all three retention bounds with injected clock (zero sleeps):
        // 1. 32 events per remote.
        let mut h = history.lock().unwrap();
        for i in 0..40u64 {
            let carrier = if i % 2 == 0 {
                RelayLegCarrier::Udp
            } else {
                RelayLegCarrier::WebSocket
            };
            h.record_event(
                "Studio",
                shaman_protocol::ConnectivityHistoryEvent::outgoing(
                    ConnectivityTransitionKind::CarrierChanged,
                )
                .with_connection_id(id_c.clone())
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(carrier)),
                20_000 + i * 100,
            );
        }
        assert_eq!(
            h.entries_for_remote("Studio", 30_000).len(),
            MAX_HISTORY_EVENTS_PER_REMOTE
        );

        // 2. 512 events total across remotes.
        for r in 0..20u32 {
            let remote = format!("remote-{r}");
            for i in 0..32u64 {
                let carrier = if i % 2 == 0 {
                    RelayLegCarrier::Udp
                } else {
                    RelayLegCarrier::WebSocket
                };
                h.record_event(
                    &remote,
                    shaman_protocol::ConnectivityHistoryEvent::outgoing(
                        ConnectivityTransitionKind::CarrierChanged,
                    )
                    .with_connection_id(format!("conn-r{r}"))
                    .with_path(Some(ServingPathKind::RelayQuic))
                    .with_carrier(Some(carrier)),
                    40_000 + u64::from(r) * 1_000 + i * 10,
                );
            }
        }
        assert_eq!(h.len(), MAX_HISTORY_EVENTS_TOTAL);

        // 3. 15-minute TTL prunes all expired entries.
        let after_15m = 100_000 + CONNECTIVITY_HISTORY_TTL.as_millis() as u64 + 1;
        assert!(h.all_entries(after_15m).is_empty());
    }

    #[tokio::test]
    async fn upgrade_winner_records_replaced_on_superseded_connection_and_connected_on_new_connection()
     {
        use shaman_protocol::{ConnectivityHistory, ConnectivityTransitionKind, ServingPathKind};
        use std::sync::atomic::AtomicU64;

        struct SimpleQuicCarrier {
            closed: AtomicBool,
            kind: CarrierKind,
        }

        impl CustomCarrier for SimpleQuicCarrier {
            fn send(
                &self,
                _request: Request<RequestBody>,
            ) -> BoxFuture<
                'static,
                std::result::Result<http::Response<BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                unreachable!("upgrade replacement history test performs zero network sends")
            }
            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Acquire)
            }
            fn give_up(&self) {
                self.closed.store(true, Ordering::Release);
            }
            fn kind(&self) -> CarrierKind {
                self.kind
            }
        }

        let clock_ms = Arc::new(AtomicU64::new(1_000));
        let history = Arc::new(StdMutex::new(ConnectivityHistory::default()));
        let history_for_observer = Arc::clone(&history);
        let clock_for_observer = Arc::clone(&clock_ms);
        let observer: ConnectivityObserver = Arc::new(move |event| {
            let now = clock_for_observer.load(Ordering::Acquire);
            history_for_observer
                .lock()
                .unwrap()
                .record_event("Studio", event, now);
        });

        let pinned = IdentityMaterial::fresh();
        let peer = IdentityMaterial::fresh();
        let bus = crate::wsl::testing::VirtualWslBus::new(crate::VmId(uuid::Uuid::new_v4()));
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: bus.windows_transport(),
            server: pinned.fingerprint(),
            handshake_timeout: tokio::time::Duration::from_secs(5),
            direct_head_start: tokio::time::Duration::from_millis(20),
            direct_retry_interval: tokio::time::Duration::from_secs(5),
            keepalive: TEST_KEEPALIVE,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let mut client = paired_http_client(pinned.fingerprint(), &peer, None, dialer).unwrap();
        client.connectivity_observer = Some(observer);

        let addr: std::net::SocketAddr = "127.0.0.1:41055".parse().unwrap();
        let old_mock = Arc::new(SimpleQuicCarrier {
            closed: AtomicBool::new(false),
            kind: CarrierKind::Http2Tcp,
        });
        let old_carrier = Carrier::from_custom(
            old_mock,
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let old_id = old_carrier.observation.connection_id();
        client.track_carrier(&old_carrier);
        client
            .over(&Way::Direct(addr))
            .install_standing(old_carrier);

        // Install a direct QUIC upgrade winner via `install_upgraded_direct_winner`.
        clock_ms.store(5_000, Ordering::Release);
        let new_mock = Arc::new(SimpleQuicCarrier {
            closed: AtomicBool::new(false),
            kind: CarrierKind::Http3DirectQuic,
        });
        let new_carrier = Carrier::from_custom(
            new_mock,
            AuthenticatedServerConnection::for_test(pinned.identity().clone()),
        );
        let new_id = new_carrier.observation.connection_id();
        let ip_way = shaman_protocol::StagedDirectWay::Ip(
            shaman_protocol::DirectIpEndpoint::new(
                addr,
                None,
                shaman_protocol::IpProvenance::Manual,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        );
        let _ = client.install_upgraded_direct_winner(StagedDialWinner {
            way: shaman_protocol::StagedWay::Direct(ip_way),
            carrier: new_carrier,
            resolved_address: Some(addr),
            lan_candidate: None,
        });

        let entries = history.lock().unwrap().entries_for_remote("Studio", 10_000);
        // Old connection must record Connected -> Replaced (pointing to new_id), NEVER unscoped PathChanged.
        let replaced = entries
            .iter()
            .find(|e| {
                e.connection_id.as_deref() == Some(old_id.as_str())
                    && e.transition == ConnectivityTransitionKind::Replaced
            })
            .expect("superseded connection records Replaced during upgrade");
        assert_eq!(
            replaced.replacement_connection_id.as_deref(),
            Some(new_id.as_str())
        );
        assert_eq!(replaced.previous_path, Some(ServingPathKind::DirectTcp));
        assert_eq!(replaced.path, Some(ServingPathKind::DirectQuic));

        // New upgraded connection must record exactly one Connected event.
        let new_connected: Vec<_> = entries
            .iter()
            .filter(|e| {
                e.connection_id.as_deref() == Some(new_id.as_str())
                    && e.transition == ConnectivityTransitionKind::Connected
            })
            .collect();
        assert_eq!(new_connected.len(), 1);
        assert_eq!(new_connected[0].path, Some(ServingPathKind::DirectQuic));

        // No unscoped PathChanged or unscoped Connected events should be emitted.
        assert!(
            !entries.iter().any(|e| {
                e.connection_id.is_none()
                    && matches!(
                        e.transition,
                        ConnectivityTransitionKind::PathChanged
                            | ConnectivityTransitionKind::Connected
                    )
            }),
            "upgrade must not emit unscoped PathChanged or duplicate Connected: {entries:?}"
        );
    }

    #[test]
    fn carrier_observation_reports_performance_and_withdraws_on_invalidation() {
        use shaman_protocol::{
            BackupPathState, PathLatencyReading, PathLossReading, TransportByteCounters,
        };
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        struct StubPerfCarrier {
            kind: Mutex<CarrierKind>,
            local_udp: Mutex<Option<bool>>,
            primary_last_response: Mutex<Option<Instant>>,
            primary_perf: Mutex<Option<crate::CustomPathPerformance>>,
            backups: Mutex<Vec<crate::CustomBackupObservation>>,
            resets: std::sync::atomic::AtomicUsize,
        }

        impl crate::CustomCarrier for StubPerfCarrier {
            fn send(
                &self,
                _request: http::Request<crate::RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<http::Response<crate::BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(crate::CustomUnanswered {
                        delivered: false,
                        stale: false,
                    })
                })
            }

            fn is_closed(&self) -> bool {
                false
            }

            fn give_up(&self) {}

            fn kind(&self) -> CarrierKind {
                *self.kind.lock().unwrap()
            }

            fn local_relay_udp(&self) -> Option<bool> {
                *self.local_udp.lock().unwrap()
            }

            fn primary_last_response_at(&self) -> Option<Instant> {
                *self.primary_last_response.lock().unwrap()
            }

            fn primary_performance(&self) -> Option<crate::CustomPathPerformance> {
                *self.primary_perf.lock().unwrap()
            }

            fn reset_measurements(&self) {
                self.resets
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                if let Some(perf) = self.primary_perf.lock().unwrap().as_mut() {
                    perf.smoothed_rtt = None;
                    perf.loss_window = Some((0, 0));
                }
            }

            fn backup_observations(&self) -> Vec<crate::CustomBackupObservation> {
                self.backups.lock().unwrap().clone()
            }
        }

        let t0 = Instant::now();
        let t_sample = t0 + Duration::from_secs(2);
        let carrier = Arc::new(StubPerfCarrier {
            kind: Mutex::new(CarrierKind::Http3DirectQuic),
            local_udp: Mutex::new(None),
            primary_last_response: Mutex::new(Some(t_sample)),
            primary_perf: Mutex::new(Some(crate::CustomPathPerformance {
                smoothed_rtt: Some((Duration::from_millis(24), t_sample)),
                loss_window: Some((99, 1)),
                traffic_counters: Some(TransportByteCounters {
                    bytes_sent: 10_000,
                    bytes_received: 20_000,
                    sampled_at_ms: 0,
                }),
            })),
            backups: Mutex::new(vec![crate::CustomBackupObservation {
                route_id: 2,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
                state: BackupPathState::Ready,
                last_validation_at: Some(t_sample),
                smoothed_rtt: Some((Duration::from_millis(48), t_sample)),
            }]),
            resets: std::sync::atomic::AtomicUsize::new(0),
        });
        let custom_dyn: Arc<dyn crate::CustomCarrier> = carrier.clone();
        let obs = CarrierObservation::new_custom(&custom_dyn);
        let h2_obs = CarrierObservation::new_http2(CarrierKind::Http2Tcp);
        let fp = "b".repeat(64);

        // 1. Before invalidation: QUIC reports measured primary & backup RTT, InsufficientTraffic at 99,
        //    and byte counters; HTTP/2 reports Unavailable / None.
        let t_check = t0 + Duration::from_secs(7);
        let rec = obs.snapshot_at(&fp, "Studio", t_check).unwrap();
        let primary = rec.primary.as_ref().unwrap();
        assert_eq!(
            primary.latency,
            PathLatencyReading::Measured {
                smoothed_ms: 24,
                sample_age_ms: 5_000,
            }
        );
        assert_eq!(
            primary.loss,
            PathLossReading::InsufficientTraffic {
                eligible_sent_packets: 99
            }
        );
        assert!(primary.traffic_counters.is_some());
        assert_eq!(
            rec.backups[0].latency,
            PathLatencyReading::Measured {
                smoothed_ms: 48,
                sample_age_ms: 5_000,
            }
        );

        let h2_rec = h2_obs.snapshot_at(&fp, "Studio", t_check).unwrap();
        let h2_primary = h2_rec.primary.as_ref().unwrap();
        assert_eq!(h2_primary.latency, PathLatencyReading::Unavailable);
        assert_eq!(h2_primary.loss, PathLossReading::Unavailable);
        assert_eq!(h2_primary.traffic_counters, None);

        // 2. Wake/roam invalidation withdraws primary & backup latency, loss, and traffic counters.
        let t_wake = t0 + Duration::from_secs(10);
        obs.invalidate_evidence_at(t_wake);
        let rec_inv = obs
            .snapshot_at(&fp, "Studio", t_wake + Duration::from_secs(1))
            .unwrap();
        let inv_primary = rec_inv.primary.as_ref().unwrap();
        assert_eq!(inv_primary.latency, PathLatencyReading::AwaitingMeasurement);
        assert_eq!(inv_primary.loss, PathLossReading::Unavailable);
        assert_eq!(inv_primary.traffic_counters, None);
        assert_eq!(
            rec_inv.backups[0].latency,
            PathLatencyReading::AwaitingMeasurement
        );

        // 3. Fresh post-invalidation sample restores readings (100 sends -> Measured 0.0%).
        assert_eq!(carrier.resets.load(std::sync::atomic::Ordering::Acquire), 1);
        let t_post = t_wake + Duration::from_secs(2);
        *carrier.primary_last_response.lock().unwrap() = Some(t_post);
        *carrier.primary_perf.lock().unwrap() = Some(crate::CustomPathPerformance {
            smoothed_rtt: Some((Duration::from_millis(19), t_post)),
            loss_window: Some((100, 0)),
            traffic_counters: Some(TransportByteCounters {
                bytes_sent: 12_000,
                bytes_received: 24_000,
                sampled_at_ms: 0,
            }),
        });
        let rec_post = obs
            .snapshot_at(&fp, "Studio", t_post + Duration::from_secs(3))
            .unwrap();
        let post_primary = rec_post.primary.as_ref().unwrap();
        assert_eq!(
            post_primary.latency,
            PathLatencyReading::Measured {
                smoothed_ms: 19,
                sample_age_ms: 3_000,
            }
        );
        assert_eq!(
            post_primary.loss,
            PathLossReading::Measured {
                lost_packets: 0,
                eligible_sent_packets: 100,
            }
        );
        assert!(post_primary.traffic_counters.is_some());

        // 4. Relay carrier switch (UDP -> WebSocket) resets measurements cleanly so UDP-era
        //    losses never leak into the WebSocket carrier.
        *carrier.kind.lock().unwrap() = CarrierKind::Http3Relay;
        *carrier.local_udp.lock().unwrap() = Some(true);
        let _ = obs.snapshot_at(&fp, "Studio", t_post + Duration::from_secs(4));
        *carrier.primary_perf.lock().unwrap() = Some(crate::CustomPathPerformance {
            smoothed_rtt: Some((Duration::from_millis(35), t_post + Duration::from_secs(5))),
            loss_window: Some((120, 6)),
            traffic_counters: Some(TransportByteCounters {
                bytes_sent: 15_000,
                bytes_received: 28_000,
                sampled_at_ms: 0,
            }),
        });
        let rec_udp = obs
            .snapshot_at(&fp, "Studio", t_post + Duration::from_secs(6))
            .unwrap();
        assert_eq!(
            rec_udp.primary.as_ref().unwrap().loss,
            PathLossReading::Measured {
                lost_packets: 6,
                eligible_sent_packets: 120,
            }
        );
        let resets_before = carrier.resets.load(std::sync::atomic::Ordering::Acquire);
        *carrier.local_udp.lock().unwrap() = Some(false);
        let rec_ws = obs
            .snapshot_at(&fp, "Studio", t_post + Duration::from_secs(7))
            .unwrap();
        assert_eq!(
            carrier.resets.load(std::sync::atomic::Ordering::Acquire),
            resets_before + 1,
            "UDP -> WebSocket carrier change must trigger measurement reset"
        );
        assert_eq!(
            rec_ws.primary.as_ref().unwrap().latency,
            PathLatencyReading::AwaitingMeasurement
        );
        assert_eq!(
            rec_ws.primary.as_ref().unwrap().loss,
            PathLossReading::Unavailable
        );
        assert_eq!(rec_ws.primary.as_ref().unwrap().traffic_counters, None);
    }

    #[test]
    fn promoting_validated_backup_preserves_its_measured_latency_without_reset() {
        use shaman_protocol::{
            BackupPathState, PathLatencyReading, PathLossReading, ServingPathKind,
            TransportByteCounters,
        };
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        struct PromoCarrier {
            observed: Mutex<crate::CustomCarrierPaths>,
            primary_perf: Mutex<crate::CustomPathPerformance>,
            backups: Mutex<Vec<crate::CustomBackupObservation>>,
            resets: AtomicUsize,
        }

        impl crate::CustomCarrier for PromoCarrier {
            fn send(
                &self,
                _request: http::Request<crate::RequestBody>,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<http::Response<crate::BoxAnswerBody>, crate::CustomUnanswered>,
            > {
                Box::pin(async {
                    Err(crate::CustomUnanswered {
                        delivered: false,
                        stale: false,
                    })
                })
            }

            fn is_closed(&self) -> bool {
                false
            }

            fn give_up(&self) {}

            fn kind(&self) -> CarrierKind {
                self.observed.lock().unwrap().primary_kind
            }

            fn observed_paths(&self) -> Option<crate::CustomCarrierPaths> {
                Some(self.observed.lock().unwrap().clone())
            }

            fn primary_performance(&self) -> Option<crate::CustomPathPerformance> {
                Some(*self.primary_perf.lock().unwrap())
            }

            fn backup_observations(&self) -> Vec<crate::CustomBackupObservation> {
                self.backups.lock().unwrap().clone()
            }

            fn reset_measurements(&self) {
                self.resets.fetch_add(1, Ordering::AcqRel);
            }

            fn reset_primary_measurements(&self) {
                self.resets.fetch_add(1, Ordering::AcqRel);
            }
        }

        let t0 = Instant::now();
        let t_primary = t0 + Duration::from_secs(1);
        let t_backup = t0 + Duration::from_secs(2);
        let carrier = Arc::new(PromoCarrier {
            observed: Mutex::new(crate::CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: Some(1),
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: vec![crate::ObservedBackupPath {
                    route_id: 2,
                    kind: CarrierKind::Http3Relay,
                    local_relay_udp: Some(true),
                }],
                backup_evidence_complete: true,
            }),
            primary_perf: Mutex::new(crate::CustomPathPerformance {
                smoothed_rtt: Some((Duration::from_millis(12), t_primary)),
                loss_window: Some((150, 0)),
                traffic_counters: Some(TransportByteCounters {
                    bytes_sent: 10_000,
                    bytes_received: 20_000,
                    sampled_at_ms: 0,
                }),
            }),
            backups: Mutex::new(vec![crate::CustomBackupObservation {
                route_id: 2,
                kind: CarrierKind::Http3Relay,
                local_relay_udp: Some(true),
                state: BackupPathState::Ready,
                last_validation_at: Some(t_backup),
                smoothed_rtt: Some((Duration::from_millis(44), t_backup)),
            }]),
            resets: AtomicUsize::new(0),
        });
        let custom_dyn: Arc<dyn crate::CustomCarrier> = carrier.clone();
        let obs = CarrierObservation::new_custom(&custom_dyn);
        let fp = "c".repeat(64);

        // Before promotion: direct primary has 12 ms, relay backup has 44 ms.
        let t_before = t0 + Duration::from_secs(5);
        let before = obs.snapshot_at(&fp, "Studio", t_before).unwrap();
        assert_eq!(
            before.primary.as_ref().unwrap().latency,
            PathLatencyReading::Measured {
                smoothed_ms: 12,
                sample_age_ms: 4_000,
            }
        );
        assert_eq!(
            before.backups[0].latency,
            PathLatencyReading::Measured {
                smoothed_ms: 44,
                sample_age_ms: 3_000,
            }
        );

        // Promote backup route 2 to primary with its own 44 ms reading.
        *carrier.observed.lock().unwrap() = crate::CustomCarrierPaths {
            observation_seq: 2,
            primary_route_id: Some(2),
            primary_kind: CarrierKind::Http3Relay,
            primary_local_relay_udp: Some(true),
            validated_backups: Vec::new(),
            backup_evidence_complete: true,
        };
        *carrier.primary_perf.lock().unwrap() = crate::CustomPathPerformance {
            smoothed_rtt: Some((Duration::from_millis(44), t_backup)),
            loss_window: Some((105, 1)),
            traffic_counters: Some(TransportByteCounters {
                bytes_sent: 4_000,
                bytes_received: 5_000,
                sampled_at_ms: 0,
            }),
        };
        carrier.backups.lock().unwrap().clear();

        let t_after = t0 + Duration::from_secs(6);
        let promoted = obs.snapshot_at(&fp, "Studio", t_after).unwrap();
        let p = promoted.primary.as_ref().unwrap();
        assert_eq!(p.kind, ServingPathKind::RelayQuic);
        assert_eq!(
            carrier.resets.load(Ordering::Acquire),
            0,
            "promoting a validated backup must NOT reset its valid readings"
        );
        assert_eq!(
            p.latency,
            PathLatencyReading::Measured {
                smoothed_ms: 44,
                sample_age_ms: 4_000,
            }
        );
        assert_eq!(
            p.loss,
            PathLossReading::Measured {
                lost_packets: 1,
                eligible_sent_packets: 105,
            }
        );
    }

    #[tokio::test]
    async fn proxied_bare_tcp_stream_omits_remote_addr_while_unproxied_observed_stream_keeps_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let addr = listener.local_addr().expect("listener addr");
        let accept = tokio::spawn(async move { listener.accept().await });
        let stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect loopback");
        let _accepted = accept.await.expect("accept task").expect("accept stream");

        // Bare TcpStream (as returned by an HTTP proxy tunnel) must yield None
        // so the proxy's socket address is never mistaken for the peer (#1288).
        let bare: Box<dyn ByteStream> = Box::new(stream);
        assert_eq!(observed_remote_addr(&*bare), None);

        // Unproxied direct TCP wrapped in ObservedSocketStream preserves peer_addr.
        let accept2 = tokio::spawn(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let a = l.local_addr().unwrap();
            (l, a)
        })
        .await
        .unwrap();
        let (listener2, addr2) = accept2;
        let accept2_task = tokio::spawn(async move { listener2.accept().await });
        let stream2 = tokio::net::TcpStream::connect(addr2)
            .await
            .expect("connect loopback 2");
        let _accepted2 = accept2_task.await.unwrap().unwrap();
        let peer_addr = stream2.peer_addr().expect("peer addr");
        let wrapped: Box<dyn ByteStream> =
            Box::new(crate::ObservedSocketStream::new(stream2, peer_addr, None));
        assert_eq!(observed_remote_addr(&*wrapped), Some(peer_addr));
    }
}
