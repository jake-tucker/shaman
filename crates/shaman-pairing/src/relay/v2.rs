//! Staged `unstable-2` shared Relay dialler, PQ-only outer HTTPS client, intake
//! sanitization, and durable full-pin login references (Issue #1139, Spec #1130,
//! ADRs 0115-0117).
//!
//! Kept behind `shaman_pairing::relay::v2` until the coordinated cutover (#1146)
//! so pre-cutover `unstable-1` paths and tests keep working unchanged.
//!
//! # Outer HTTPS Policy
//!
//! - Uses [`shaman_tls::pq_relay_https_provider()`] with TLS 1.3 only:
//!   `X25519MLKEM768` key exchange alone, with no TLS 1.2 or classical fallback
//!   or retry.
//! - Preserves normal public WebPKI certificate verification against the
//!   operating system trust store (failing closed if unreadable).
//! - Preserves local loopback `http://` exceptions (`127.0.0.1`, `[::1]`,
//!   `localhost`) with `.no_proxy()`.
//! - Honors system HTTP proxies for non-loopback relays and fails cleanly
//!   without classical downgrade if a proxy or TLS terminator fails handshake.

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use reqwest::header;
#[cfg(any(test, feature = "test-support"))]
use rustls::pki_types::CertificateDer;
use serde::{Deserialize, Serialize};
use shaman_relay_protocol::{
    self as relay_protocol, Account, Bytes, ENDPOINT_PATH, MAX_LISTED_HOSTNAME_CHARS,
    MAX_MESSAGE_LEN, NONCE_LEN, Refusal, SERVER_FINGERPRINT_HEADER, Side,
    v2::{
        self, Fingerprint, IdentitySigner, ListedLogin, RelayMessage, SPOKEN, ServerMessage,
        SignContext, SignOrigin, VERSION,
    },
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        self, Message,
        protocol::{Role, WebSocketConfig},
    },
};

use super::{ADDED_AGAIN, intake, undiallable};
pub use super::{
    carried::{CarriedStream, Stop},
    dial::{DialFailure, Ending, Unsaid},
};
use crate::{
    SOCKET_KEEPALIVE, SOCKET_KEEPALIVE_PROBES, canonical_relay,
    pq::{BoundedArrivalInbox, RELAY_TAKE_UPS_AT_ONCE, SERVING_HANDSHAKE_TIMEOUT},
    reconnect::{JitteredBackoff, RelayRecoveryBackoff},
    shown_text::{shown, unseen},
};
use shaman_identity::SignCancelToken;
use tokio::task::{JoinHandle, JoinSet};

#[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
use crate::SOCKET_USER_TIMEOUT;

const MAX_USERNAME_CHARS: usize = 254;
const MAX_PROVIDER_CHARS: usize = 64;
const MAX_USER_CODE_CHARS: usize = 64;
const MAX_LOGIN_ADDRESS_LEN: usize = 2048;

/// Durable `unstable-2` Relay entry storing the full 32-byte identity pin that
/// formed the Login alongside the Relay address and holder extension.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredRelayV2<X> {
    pub address: String,
    #[serde(default)]
    pub logged_in: bool,
    #[serde(default)]
    pub login_needed: bool,
    /// Full 32-byte BLAKE3-256 fingerprint pin of the identity under which this
    /// durable login reference was formed (64 lowercase hex digits on disk).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "v2::fingerprint_hex_opt"
    )]
    pub login_fingerprint: Option<Fingerprint>,
    #[serde(flatten)]
    pub extension: X,
}

impl<X> StoredRelayV2<X> {
    /// Whether this durable login reference stands for `fingerprint`.
    pub fn matches_identity(&self, fingerprint: &Fingerprint) -> bool {
        self.logged_in && self.login_fingerprint.as_ref() == Some(fingerprint)
    }
}

/// Opens `unstable-2` WebSocket connections to relays over PQ-only outer HTTPS
/// (TLS 1.3 + `X25519MLKEM768` alone, normal public WebPKI) or loopback HTTP.
#[derive(Clone, Default)]
pub struct PqDialer {
    proxied: Arc<OnceLock<reqwest::Client>>,
    direct: Arc<OnceLock<reqwest::Client>>,
    #[cfg(any(test, feature = "test-support"))]
    extra_roots: Arc<Vec<CertificateDer<'static>>>,
    #[cfg(any(test, feature = "test-support"))]
    proxy_override: Option<reqwest::Proxy>,
    #[cfg(any(test, feature = "test-support"))]
    resolve_override: Option<(String, std::net::SocketAddr)>,
}

/// Outcome of listing logins on `unstable-2`: full 32-byte pins and untrusted
/// labels only, with no trusted identity details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedLoginsV2 {
    pub logins: Vec<ListedLogin>,
    pub cut_short: bool,
}

/// Why an `unstable-2` join request failed.
#[derive(Debug)]
pub enum JoinFailureV2 {
    Dial(DialFailure),
    Refused { refusal: Refusal, message: String },
    Unreachable(String),
}

impl PqDialer {
    /// Creates a production PQ relay dialler using the OS trust store and
    /// system proxy settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures extra trusted root CAs for tests without modifying the OS
    /// trust store.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_extra_roots(mut self, roots: Vec<CertificateDer<'static>>) -> Self {
        self.extra_roots = Arc::new(roots);
        self.proxied = Arc::new(OnceLock::new());
        self.direct = Arc::new(OnceLock::new());
        self
    }

    /// Configures an explicit HTTP proxy for testing proxy behavior without
    /// classical downgrade.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_proxy(mut self, proxy: reqwest::Proxy) -> Self {
        self.proxy_override = Some(proxy);
        self.proxied = Arc::new(OnceLock::new());
        self
    }

    /// Overrides DNS resolution for `domain` to `addr` for local HTTPS tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_resolve(mut self, domain: impl Into<String>, addr: std::net::SocketAddr) -> Self {
        self.resolve_override = Some((domain.into(), addr));
        self.proxied = Arc::new(OnceLock::new());
        self.direct = Arc::new(OnceLock::new());
        self
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn http(&self, address: &str) -> &reqwest::Client {
        if relay_protocol::on_loopback(address) {
            self.direct.get_or_init(|| pq_relay_http_client(false))
        } else {
            self.proxied.get_or_init(|| pq_relay_http_client(true))
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn http(&self, address: &str) -> &reqwest::Client {
        if relay_protocol::on_loopback(address) && self.proxy_override.is_none() {
            self.direct.get_or_init(|| {
                pq_relay_http_client_with_overrides(
                    false,
                    &self.extra_roots,
                    None,
                    self.resolve_override.as_ref(),
                )
            })
        } else {
            self.proxied.get_or_init(|| {
                pq_relay_http_client_with_overrides(
                    true,
                    &self.extra_roots,
                    self.proxy_override.as_ref(),
                    self.resolve_override.as_ref(),
                )
            })
        }
    }

    /// Opens an `unstable-2` connection to `address` and proves `signer`'s
    /// complete canonical identity over the exact signed transcript under
    /// [`SignOrigin::Local`] (for maintaining own relay presence, logging in,
    /// listing logins, or dialing a remote).
    ///
    /// Validates `canonical_relay(address)` before dialing, and validates exact
    /// `unstable-2` version, exact canonical relay address, and exact 32-byte
    /// nonce length before signing.
    pub async fn open(
        &self,
        address: &str,
        signer: &IdentitySigner,
        answer_timeout: Duration,
    ) -> Result<(PqConversation, Option<Account>), DialFailure> {
        self.open_with_context(address, signer, answer_timeout, SignContext::local())
            .await
    }

    /// Opens an `unstable-2` connection to `address` and proves `signer`'s
    /// complete canonical identity while threading `sign_context` (origin,
    /// enclosing deadline bounded by `answer_timeout`, and cancellation) into
    /// the shared bounded signing scheduler without blocking the async runtime.
    pub async fn open_with_context(
        &self,
        address: &str,
        signer: &IdentitySigner,
        answer_timeout: Duration,
        sign_context: SignContext,
    ) -> Result<(PqConversation, Option<Account>), DialFailure> {
        if !canonical_relay(address) {
            return Err(DialFailure::Refused(format!(
                "{}; {ADDED_AGAIN}",
                undiallable(address)
            )));
        }
        let unanswered = || DialFailure::Unreachable("the relay did not answer in time".to_owned());
        let unusable =
            || DialFailure::Refused("the server could not use its identity key".to_owned());
        let step_budget = |deadline: Option<Instant>| -> Result<Duration, DialFailure> {
            if sign_context.cancel.is_cancelled() {
                return Err(unanswered());
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        Err(unanswered())
                    } else {
                        Ok(answer_timeout.min(rem))
                    }
                }
                None => Ok(answer_timeout),
            }
        };

        let fingerprint = signer.fingerprint();
        let canonical_identity = signer.identity().as_bytes().to_vec();
        let ws_budget = step_budget(sign_context.enclosing_deadline)?;
        let mut conversation =
            tokio::time::timeout(ws_budget, self.websocket(address, &fingerprint, ws_budget))
                .await
                .map_err(|_| unanswered())??;

        conversation
            .say(&ServerMessage::Hello {
                versions: SPOKEN.to_vec(),
                identity: Bytes(canonical_identity),
            })
            .await
            .map_err(|_| unanswered())?;

        let challenge_budget = step_budget(sign_context.enclosing_deadline)?;
        let (version, nonce) = match tokio::time::timeout(challenge_budget, conversation.hear())
            .await
        {
            Ok(Some(RelayMessage::Challenge {
                version,
                nonce,
                relay,
            })) => {
                if version != VERSION {
                    let behind = if version > VERSION {
                        Side::Server
                    } else {
                        Side::Relay
                    };
                    return Err(DialFailure::Mismatch {
                        behind,
                        message: mismatch_v2(&[version], behind),
                    });
                }
                if relay != address {
                    let relay = shown(&relay, intake::MAX_REASON_CHARS);
                    return Err(DialFailure::Refused(format!(
                        "the relay at {address} names itself {relay}, so this server proves \
                         nothing to it; add the relay by the address it names"
                    )));
                }
                if nonce.0.len() != NONCE_LEN {
                    return Err(DialFailure::Refused(format!(
                        "the relay sent a challenge nonce of {} bytes rather than {NONCE_LEN}, so \
                         this server proves nothing to it",
                        nonce.0.len()
                    )));
                }
                (version, nonce.0)
            }
            Ok(Some(RelayMessage::Refused {
                refusal: Refusal::VersionNotSupported { versions, behind },
                ..
            })) => {
                return Err(DialFailure::Mismatch {
                    behind,
                    message: mismatch_v2(&versions, behind),
                });
            }
            Ok(Some(RelayMessage::Refused { message, .. })) => {
                return Err(DialFailure::Refused(message));
            }
            Ok(Some(_)) => {
                return Err(DialFailure::Refused(
                    "the relay did not challenge the server to prove its identity".to_owned(),
                ));
            }
            Ok(None) | Err(_) => return Err(unanswered()),
        };

        let sign_budget = step_budget(sign_context.enclosing_deadline)?;
        let sign_deadline = Instant::now().checked_add(sign_budget).map_or(
            sign_context.enclosing_deadline,
            |deadline| {
                Some(match sign_context.enclosing_deadline {
                    Some(existing) => existing.min(deadline),
                    None => deadline,
                })
            },
        );
        let effective_ctx = SignContext {
            origin: sign_context.origin,
            enclosing_deadline: sign_deadline,
            cancel: sign_context.cancel.clone(),
        };
        let pending =
            v2::submit_proof_with_context(signer, version, address, &nonce, &effective_ctx)
                .map_err(|_| unusable())?;
        let signature = tokio::time::timeout(sign_budget, pending)
            .await
            .map_err(|_| unanswered())?
            .map_err(|_| unusable())?;
        conversation
            .say(&ServerMessage::Proof {
                signature: Bytes(signature),
            })
            .await
            .map_err(|_| unanswered())?;

        let proven_budget = step_budget(sign_context.enclosing_deadline)?;
        match tokio::time::timeout(proven_budget, conversation.hear()).await {
            Ok(Some(RelayMessage::Proven { login })) => Ok((conversation, login)),
            Ok(Some(RelayMessage::Refused { message, .. })) => Err(DialFailure::Refused(message)),
            Ok(Some(_)) => Err(DialFailure::Refused(
                "the relay answered the server's proof with something else".to_owned(),
            )),
            Ok(None) | Err(_) => Err(unanswered()),
        }
    }

    /// Asks the relay at `address` for the other logins under this server's
    /// account, returning full 32-byte pins and untrusted hints only.
    pub async fn list_logins(
        &self,
        address: &str,
        signer: &IdentitySigner,
        answer_timeout: Duration,
    ) -> Result<ListedLoginsV2, DialFailure> {
        let (mut conversation, login) = self.open(address, signer, answer_timeout).await?;
        if login.is_none() {
            conversation.close().await;
            return Err(DialFailure::Refused(
                "this server holds no standing login at this relay".to_owned(),
            ));
        }
        if conversation.say(&ServerMessage::ListLogins).await.is_err() {
            return Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            ));
        }
        let reply = tokio::time::timeout(answer_timeout, conversation.hear()).await;
        conversation.close().await;
        match reply {
            Ok(Some(RelayMessage::Logins { logins, cut_short })) => {
                Ok(ListedLoginsV2 { logins, cut_short })
            }
            Ok(Some(RelayMessage::Refused { message, .. })) => Err(DialFailure::Refused(message)),
            Ok(Some(_)) => Err(DialFailure::Refused(
                "the relay answered a login listing with something else".to_owned(),
            )),
            Ok(None) | Err(_) => Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            )),
        }
    }

    /// Joins `signer` to the waiting server identified by its full 32-byte
    /// fingerprint `server` at `address`, returning the carried stream.
    pub async fn join(
        &self,
        address: &str,
        signer: &IdentitySigner,
        server: Fingerprint,
        answer_timeout: Duration,
        stop: Arc<Stop>,
    ) -> Result<CarriedStream, JoinFailureV2> {
        self.join_with_context(
            address,
            signer,
            server,
            answer_timeout,
            stop,
            SignContext::local(),
        )
        .await
    }

    /// Joins `signer` to the waiting server identified by its full 32-byte
    /// fingerprint `server` at `address` with an explicit [`SignContext`].
    pub async fn join_with_context(
        &self,
        address: &str,
        signer: &IdentitySigner,
        server: Fingerprint,
        answer_timeout: Duration,
        stop: Arc<Stop>,
        sign_context: SignContext,
    ) -> Result<CarriedStream, JoinFailureV2> {
        let (mut conversation, login) = self
            .open_with_context(address, signer, answer_timeout, sign_context)
            .await
            .map_err(JoinFailureV2::Dial)?;
        if login.is_none() {
            conversation.close().await;
            return Err(JoinFailureV2::Refused {
                refusal: Refusal::LoginNeeded,
                message: "this server holds no standing login at this relay".to_owned(),
            });
        }
        if conversation
            .say(&ServerMessage::Join { server })
            .await
            .is_err()
        {
            return Err(JoinFailureV2::Unreachable(
                "the relay did not answer in time".to_owned(),
            ));
        }
        match tokio::time::timeout(answer_timeout, conversation.hear()).await {
            Ok(Some(RelayMessage::Joined)) => Ok(conversation.carried(stop)),
            Ok(Some(RelayMessage::Refused { refusal, message })) => {
                conversation.close().await;
                Err(JoinFailureV2::Refused { refusal, message })
            }
            Ok(Some(_)) => {
                conversation.close().await;
                Err(JoinFailureV2::Unreachable(
                    "the relay answered a join with something else".to_owned(),
                ))
            }
            Ok(None) | Err(_) => Err(JoinFailureV2::Unreachable(
                "the relay did not answer in time".to_owned(),
            )),
        }
    }

    /// Takes up a join named `join` on a fresh proven `unstable-2` connection.
    ///
    /// Answering a join requested through a relay ALWAYS classifies signing as
    /// [`SignOrigin::Inbound`], even though this opens an outgoing WebSocket to
    /// the relay (Spec #1130 "Capacity", #1124).
    pub async fn accept(
        &self,
        address: &str,
        signer: &IdentitySigner,
        join: Vec<u8>,
        answer_timeout: Duration,
        stop: Arc<Stop>,
    ) -> Result<CarriedStream, DialFailure> {
        self.accept_with_context(
            address,
            signer,
            join,
            answer_timeout,
            stop,
            SignContext::inbound(),
        )
        .await
    }

    /// Takes up a join named `join` with an explicit enclosing deadline and/or
    /// cancellation token, always enforcing [`SignOrigin::Inbound`] so a relay
    /// can never claim local signing priority by requesting a join.
    pub async fn take_up_join_with_context(
        &self,
        address: &str,
        signer: &IdentitySigner,
        join: Vec<u8>,
        answer_timeout: Duration,
        stop: Arc<Stop>,
        sign_context: SignContext,
    ) -> Result<CarriedStream, DialFailure> {
        self.accept_with_context(address, signer, join, answer_timeout, stop, sign_context)
            .await
    }

    /// Takes up a join named `join` with an explicit enclosing deadline and/or
    /// cancellation token, always enforcing [`SignOrigin::Inbound`] so a relay
    /// can never claim local signing priority by requesting a join.
    pub async fn accept_with_context(
        &self,
        address: &str,
        signer: &IdentitySigner,
        join: Vec<u8>,
        answer_timeout: Duration,
        stop: Arc<Stop>,
        sign_context: SignContext,
    ) -> Result<CarriedStream, DialFailure> {
        let inbound_ctx = SignContext {
            origin: SignOrigin::Inbound,
            ..sign_context
        };
        let enclosing_deadline = inbound_ctx.enclosing_deadline;
        let cancel = inbound_ctx.cancel.clone();
        let (mut conversation, _) = self
            .open_with_context(address, signer, answer_timeout, inbound_ctx)
            .await?;
        if cancel.is_cancelled() {
            conversation.close().await;
            return Err(DialFailure::Unreachable(
                "the join acceptance was cancelled".to_owned(),
            ));
        }
        if conversation
            .say(&ServerMessage::Accept { join: Bytes(join) })
            .await
            .is_err()
        {
            return Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            ));
        }
        let join_budget = match enclosing_deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    conversation.close().await;
                    return Err(DialFailure::Unreachable(
                        "the relay did not answer in time".to_owned(),
                    ));
                }
                answer_timeout.min(rem)
            }
            None => answer_timeout,
        };
        match tokio::time::timeout(join_budget, conversation.hear()).await {
            Ok(Some(RelayMessage::Joined)) => Ok(conversation.carried(stop)),
            Ok(Some(RelayMessage::Refused { message, .. })) => {
                conversation.close().await;
                Err(DialFailure::Refused(message))
            }
            Ok(Some(_)) => {
                conversation.close().await;
                Err(DialFailure::Refused(
                    "the relay answered accept with something else".to_owned(),
                ))
            }
            Ok(None) | Err(_) => Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            )),
        }
    }

    /// Asks the relay at `address` to forget `signer`'s login.
    pub async fn forget(
        &self,
        address: &str,
        signer: &IdentitySigner,
        answer_timeout: Duration,
    ) -> Result<(), DialFailure> {
        let (mut conversation, _) = self.open(address, signer, answer_timeout).await?;
        if conversation.say(&ServerMessage::Forget).await.is_err() {
            return Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            ));
        }
        let reply = tokio::time::timeout(answer_timeout, conversation.hear()).await;
        conversation.close().await;
        match reply {
            Ok(Some(RelayMessage::Forgotten)) => Ok(()),
            Ok(Some(RelayMessage::Refused { message, .. })) => Err(DialFailure::Refused(message)),
            Ok(Some(_)) => Err(DialFailure::Refused(
                "the relay answered forget with something else".to_owned(),
            )),
            Ok(None) | Err(_) => Err(DialFailure::Unreachable(
                "the relay did not answer in time".to_owned(),
            )),
        }
    }

    pub(super) async fn websocket(
        &self,
        address: &str,
        fingerprint: &Fingerprint,
        send_timeout: Duration,
    ) -> Result<PqConversation, DialFailure> {
        let key = tungstenite::handshake::client::generate_key();
        let response = self
            .http(address)
            .get(format!("{address}{ENDPOINT_PATH}"))
            .header(SERVER_FINGERPRINT_HEADER, fingerprint.to_hex())
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(
                    relay = %address,
                    cause = %error_chain(&error),
                    "relay websocket dial failed"
                );
                DialFailure::Unreachable(unreachable_reason(&error))
            })?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(DialFailure::Unreachable(format!(
                "the relay's address answered HTTP {} rather than opening a connection",
                response.status()
            )));
        }
        let accepted = response
            .headers()
            .get(header::SEC_WEBSOCKET_ACCEPT)
            .is_some_and(|accept| {
                accept.as_bytes()
                    == tungstenite::handshake::derive_accept_key(key.as_bytes()).as_bytes()
            });
        if !accepted {
            return Err(DialFailure::Unreachable(
                "the relay's address did not open a WebSocket".to_owned(),
            ));
        }
        let upgraded = response.upgrade().await.map_err(|_| {
            DialFailure::Unreachable("the relay's connection ended as it opened".to_owned())
        })?;
        let limits = WebSocketConfig::default()
            .write_buffer_size(0)
            .max_write_buffer_size(2 * MAX_MESSAGE_LEN)
            .max_message_size(Some(MAX_MESSAGE_LEN))
            .max_frame_size(Some(MAX_MESSAGE_LEN));
        Ok(PqConversation {
            socket: WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(limits)).await,
            send_timeout,
        })
    }
}

/// Timings and concurrency limits for a staged `unstable-2` relay waiting
/// connection ([`PqRelayPresence`]).
#[derive(Clone, Debug)]
pub struct PqRelayPresenceConfig {
    pub answer_timeout: Duration,
    /// Enclosing deadline covering BOTH carried opening (`accept_with_context`)
    /// and the inner PQ mTLS handshake on the serving acceptor (10 s default).
    pub handshake_timeout: Duration,
    pub retry_initial: Duration,
    pub retry_max: Duration,
    pub max_take_ups_at_once: usize,
    pub jitter_seed: Option<u64>,
}

impl Default for PqRelayPresenceConfig {
    fn default() -> Self {
        Self {
            answer_timeout: Duration::from_secs(10),
            handshake_timeout: SERVING_HANDSHAKE_TIMEOUT,
            retry_initial: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
            jitter_seed: None,
        }
    }
}

/// Secret-free counters for [`PqRelayPresence`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PqRelayPresenceMetrics {
    pub connect_attempts: u64,
    pub waiting_established: u64,
    pub reaches_received: u64,
    pub take_ups_shed: u64,
    pub take_ups_handed_off: u64,
    pub take_ups_failed: u64,
    pub backoff_waits: u64,
    pub explicit_retry_bypasses: u64,
}

#[derive(Default)]
struct AtomicPresenceMetrics {
    connect_attempts: AtomicU64,
    waiting_established: AtomicU64,
    reaches_received: AtomicU64,
    take_ups_shed: AtomicU64,
    take_ups_handed_off: AtomicU64,
    take_ups_failed: AtomicU64,
}

/// Staged `unstable-2` serving presence loop at one relay:
/// - Maintains its own waiting connection under [`SignOrigin::Local`] with
///   jittered exponential backoff and explicit user-retry bypass.
/// - Takes up each `RelayMessage::Reach { join }` up to `max_take_ups_at_once`
///   (`16` default), ALWAYS attributing the outgoing join-accept WebSocket
///   proof to [`SignOrigin::Inbound`] and propagating the 10-second enclosing
///   deadline started at carried opening into the serving endpoint's shared
///   [`BoundedArrivalInbox`].
pub struct PqRelayPresence {
    recovery: Arc<RelayRecoveryBackoff>,
    cancel: SignCancelToken,
    metrics: Arc<AtomicPresenceMetrics>,
    waiting_rx: tokio::sync::watch::Receiver<bool>,
    task: JoinHandle<()>,
}

impl PqRelayPresence {
    /// Starts keeping a waiting connection to `address` for `signer`, handing
    /// accepted carried joins into `carried_inbox`.
    pub fn start(
        dialer: PqDialer,
        address: String,
        signer: IdentitySigner,
        carried_inbox: BoundedArrivalInbox,
        stop: Arc<Stop>,
        config: PqRelayPresenceConfig,
    ) -> Self {
        let backoff = match config.jitter_seed {
            Some(seed) => JitteredBackoff::with_seed(config.retry_initial, config.retry_max, seed),
            None => JitteredBackoff::new(config.retry_initial, config.retry_max),
        };
        let recovery = Arc::new(RelayRecoveryBackoff::with_backoff(backoff));
        let cancel = SignCancelToken::new();
        let metrics = Arc::new(AtomicPresenceMetrics::default());
        let (waiting_tx, waiting_rx) = tokio::sync::watch::channel(false);

        let recovery_task = Arc::clone(&recovery);
        let cancel_task = cancel.clone();
        let metrics_task = Arc::clone(&metrics);
        let task = tokio::spawn(async move {
            loop {
                if cancel_task.is_cancelled() {
                    break;
                }
                metrics_task.connect_attempts.fetch_add(1, Ordering::AcqRel);
                let local_ctx = SignContext::local().with_cancel(cancel_task.clone());
                let opened = dialer
                    .open_with_context(&address, &signer, config.answer_timeout, local_ctx)
                    .await;
                if let Ok((mut conversation, Some(_account))) = opened {
                    if conversation.say(&ServerMessage::Wait).await.is_ok()
                        && matches!(
                            tokio::time::timeout(config.answer_timeout, conversation.hear()).await,
                            Ok(Some(RelayMessage::Waiting))
                        )
                    {
                        recovery_task.reset();
                        metrics_task
                            .waiting_established
                            .fetch_add(1, Ordering::AcqRel);
                        let _ = waiting_tx.send(true);

                        let mut take_ups = JoinSet::new();
                        while !cancel_task.is_cancelled() {
                            match conversation.hear().await {
                                Some(RelayMessage::Reach { join }) => {
                                    metrics_task.reaches_received.fetch_add(1, Ordering::AcqRel);
                                    while take_ups.try_join_next().is_some() {}
                                    if take_ups.len() >= config.max_take_ups_at_once {
                                        metrics_task.take_ups_shed.fetch_add(1, Ordering::AcqRel);
                                        continue;
                                    }
                                    let d = dialer.clone();
                                    let addr = address.clone();
                                    let s = signer.clone();
                                    let inbox = carried_inbox.clone();
                                    let stop_c = Arc::clone(&stop);
                                    let m = Arc::clone(&metrics_task);
                                    let answer_timeout = config.answer_timeout;
                                    let handshake_timeout = config.handshake_timeout;
                                    let join_cancel = cancel_task.clone();
                                    take_ups.spawn(async move {
                                        let opened_at = Instant::now();
                                        let enclosing_deadline = opened_at + handshake_timeout;
                                        // Relay-requested join take-up ALWAYS counts as Inbound,
                                        // even for the outgoing WebSocket proof!
                                        let ctx = SignContext::inbound()
                                            .with_enclosing_deadline(enclosing_deadline)
                                            .with_cancel(join_cancel);
                                        match d
                                            .accept_with_context(
                                                &addr,
                                                &s,
                                                join.0,
                                                answer_timeout,
                                                stop_c,
                                                ctx,
                                            )
                                            .await
                                        {
                                            Ok(carried) => {
                                                let opening = opened_at.elapsed();
                                                if inbox
                                                    .try_submit(
                                                        carried,
                                                        Some(enclosing_deadline),
                                                        Some(opening),
                                                    )
                                                    .is_ok()
                                                {
                                                    m.take_ups_handed_off
                                                        .fetch_add(1, Ordering::AcqRel);
                                                } else {
                                                    m.take_ups_shed.fetch_add(1, Ordering::AcqRel);
                                                }
                                            }
                                            Err(_) => {
                                                m.take_ups_failed.fetch_add(1, Ordering::AcqRel);
                                            }
                                        }
                                    });
                                }
                                Some(RelayMessage::Refused { .. }) | None => break,
                                Some(_) => {}
                            }
                        }
                        let _ = waiting_tx.send(false);
                        take_ups.abort_all();
                        conversation.close().await;
                    } else {
                        conversation.close().await;
                    }
                }
                if cancel_task.is_cancelled() {
                    break;
                }
                recovery_task.wait_next().await;
            }
            let _ = waiting_tx.send(false);
        });

        Self {
            recovery,
            cancel,
            metrics,
            waiting_rx,
            task,
        }
    }

    /// Explicitly retries connecting to the relay immediately, bypassing any
    /// active jittered exponential backoff wait.
    pub fn retry_now(&self) {
        self.recovery.retry_now();
    }

    /// Waits until the presence connection is actively in `Waiting` state.
    pub async fn wait_until_waiting(&mut self) -> bool {
        if *self.waiting_rx.borrow() {
            return true;
        }
        self.waiting_rx.wait_for(|waiting| *waiting).await.is_ok()
    }

    /// Whether the presence connection is currently waiting at the relay.
    pub fn is_waiting(&self) -> bool {
        *self.waiting_rx.borrow()
    }

    /// Returns secret-free counters for this relay presence loop.
    pub fn metrics(&self) -> PqRelayPresenceMetrics {
        PqRelayPresenceMetrics {
            connect_attempts: self.metrics.connect_attempts.load(Ordering::Acquire),
            waiting_established: self.metrics.waiting_established.load(Ordering::Acquire),
            reaches_received: self.metrics.reaches_received.load(Ordering::Acquire),
            take_ups_shed: self.metrics.take_ups_shed.load(Ordering::Acquire),
            take_ups_handed_off: self.metrics.take_ups_handed_off.load(Ordering::Acquire),
            take_ups_failed: self.metrics.take_ups_failed.load(Ordering::Acquire),
            backoff_waits: self.recovery.waits(),
            explicit_retry_bypasses: self.recovery.bypasses(),
        }
    }

    /// Stops the presence loop and cancels any in-flight join take-ups.
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for PqRelayPresence {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

/// Builds the production PQ-only outer HTTPS client for `unstable-2` relays:
/// - TLS 1.3 only
/// - `X25519MLKEM768` key exchange only (via [`shaman_tls::pq_relay_https_provider()`])
/// - Normal public WebPKI verification via the OS trust store
/// - No classical fallback or retry
/// - System proxy when `proxied`, `.no_proxy()` on loopback.
#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
pub(crate) fn pq_relay_http_client(proxied: bool) -> reqwest::Client {
    use rustls_platform_verifier::Verifier;

    let provider = shaman_tls::pq_relay_https_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("shaman-tls pq_relay_https_provider speaks TLS 1.3");
    let mut tls = match Verifier::new(provider) {
        Ok(verifier) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
        Err(error) => {
            tracing::warn!("no HTTPS relay is trusted: the trust store is unreadable: {error}");
            builder
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth()
        }
    };
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];

    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        // Successful upgrades take ownership of the socket, so an idle pool
        // only ever caches failed non-101 HTTP responses (such as a proxy's
        // keep-alive 502), pinning retries to a stale IP across DNS changes.
        .pool_max_idle_per_host(0)
        .tcp_keepalive(SOCKET_KEEPALIVE)
        .tcp_keepalive_interval(SOCKET_KEEPALIVE)
        .tcp_keepalive_retries(SOCKET_KEEPALIVE_PROBES);
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let client = client.tcp_user_timeout(SOCKET_USER_TIMEOUT);
    if proxied { client } else { client.no_proxy() }
        .build()
        .expect("a PQ relay HTTP client over rustls needs nothing that can fail")
}

#[cfg(any(test, feature = "test-support"))]
fn pq_relay_http_client_with_overrides(
    proxied: bool,
    extra_roots: &[CertificateDer<'static>],
    proxy_override: Option<&reqwest::Proxy>,
    resolve_override: Option<&(String, std::net::SocketAddr)>,
) -> reqwest::Client {
    use rustls_platform_verifier::Verifier;

    let provider = shaman_tls::pq_relay_https_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("shaman-tls pq_relay_https_provider speaks TLS 1.3");
    let verifier = if extra_roots.is_empty() {
        Verifier::new(provider)
    } else {
        Verifier::new_with_extra_roots(extra_roots.to_vec(), provider)
    };
    let mut tls = match verifier {
        Ok(verifier) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
        Err(error) => {
            tracing::warn!("no HTTPS relay is trusted: the trust store is unreadable: {error}");
            builder
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth()
        }
    };
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];

    let mut client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .pool_max_idle_per_host(0)
        .tcp_keepalive(SOCKET_KEEPALIVE)
        .tcp_keepalive_interval(SOCKET_KEEPALIVE)
        .tcp_keepalive_retries(SOCKET_KEEPALIVE_PROBES);
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    {
        client = client.tcp_user_timeout(SOCKET_USER_TIMEOUT);
    }
    if let Some((domain, addr)) = resolve_override {
        client = client.resolve(domain, *addr);
    }
    if let Some(proxy) = proxy_override {
        client = client.no_proxy().proxy(proxy.clone());
    } else if !proxied {
        client = client.no_proxy();
    }
    client
        .build()
        .expect("a PQ relay HTTP client over rustls needs nothing that can fail")
}

fn unreachable_reason(error: &reqwest::Error) -> String {
    if untrusted_certificate(error) {
        "the relay's certificate is not one this machine's trust store trusts".to_owned()
    } else {
        "could not reach the relay".to_owned()
    }
}

fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut current = error.source();
    while let Some(source) = current {
        chain.push_str(": ");
        chain.push_str(&source.to_string());
        current = source.source();
    }
    chain
}

fn untrusted_certificate(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(rustls::Error::InvalidCertificate(_)) = error.downcast_ref::<rustls::Error>() {
        return true;
    }
    let wrapped = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref);
    if let Some(wrapped) = wrapped
        && untrusted_certificate(wrapped)
    {
        return true;
    }
    error.source().is_some_and(untrusted_certificate)
}

fn mismatch_v2(relay_versions: &[relay_protocol::Version], behind: Side) -> String {
    let ours = VERSION.to_string();
    let theirs = relay_versions
        .iter()
        .max()
        .map_or_else(|| "none".to_owned(), ToString::to_string);
    match behind {
        Side::Server => format!(
            "this server speaks relay protocol {ours} and the relay {theirs}: this server is \
             behind, so upgrade Shaman"
        ),
        Side::Relay => format!(
            "this server speaks relay protocol {ours} and the relay {theirs}: the relay is \
             behind, so its operator must upgrade it"
        ),
    }
}

/// An `unstable-2` WebSocket conversation with a Relay, enforcing intake
/// sanitization on every message received.
pub struct PqConversation {
    pub(super) socket: WebSocketStream<reqwest::Upgraded>,
    send_timeout: Duration,
}

impl PqConversation {
    pub async fn say(&mut self, message: &ServerMessage) -> Result<(), Unsaid> {
        let text = serde_json::to_string(message).expect("a v2 Server message always encodes");
        let said = tokio::time::timeout(self.send_timeout, async {
            self.socket.flush().await?;
            self.socket.send(Message::Text(text.into())).await
        });
        match said.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(Unsaid),
        }
    }

    pub async fn hear(&mut self) -> Option<RelayMessage> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Text(text)) => {
                    if let Some(message) = intake_told_v2(text.as_str()) {
                        return Some(message);
                    }
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    pub async fn attend(
        &mut self,
        interval: Duration,
        timeout: Duration,
        mut heard: impl FnMut(RelayMessage),
    ) -> Ending {
        let mut ask_at = tokio::time::Instant::now() + interval;
        let mut asked: Option<(Vec<u8>, tokio::time::Instant)> = None;
        loop {
            let wake = asked.as_ref().map_or(ask_at, |(_, answer_by)| *answer_by);
            tokio::select! {
                frame = self.socket.next() => match frame {
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return Ending::Closed,
                    Some(Ok(Message::Pong(echo)))
                        if asked.as_ref().is_some_and(|(asking, _)| echo[..] == asking[..]) =>
                    {
                        asked = None;
                        ask_at = tokio::time::Instant::now() + interval;
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Some(message) = intake_told_v2(text.as_str()) {
                            heard(message);
                        }
                    }
                    Some(Ok(_)) => {}
                },
                () = tokio::time::sleep_until(wake) => {
                    if asked.is_some() {
                        return Ending::Silent;
                    }
                    let asking = uuid::Uuid::new_v4().as_bytes().to_vec();
                    let ping = Message::Ping(asking.clone().into());
                    let sent = tokio::time::timeout(timeout, async {
                        self.socket.flush().await?;
                        self.socket.send(ping).await
                    });
                    if !matches!(sent.await, Ok(Ok(()))) {
                        return Ending::Silent;
                    }
                    asked = Some((asking, tokio::time::Instant::now() + timeout));
                }
            }
        }
    }

    pub async fn end(mut self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, async {
            let _ = self.socket.close(None).await;
            while self.hear().await.is_some() {}
        })
        .await;
    }

    pub async fn close(mut self) {
        let _ = tokio::time::timeout(self.send_timeout, self.socket.close(None)).await;
    }

    pub(crate) fn carried(self, stop: Arc<Stop>) -> CarriedStream {
        CarriedStream::new(self.socket, stop)
    }
}

/// Applies the Relay intake rule to an `unstable-2` text frame.
pub(crate) fn intake_told_v2(text: &str) -> Option<RelayMessage> {
    match serde_json::from_str(text) {
        Ok(RelayMessage::Unrecognized) | Err(_) => None,
        Ok(message) => Some(taken_in_v2(message)),
    }
}

fn taken_in_v2(message: RelayMessage) -> RelayMessage {
    match message {
        RelayMessage::Proven { login } => RelayMessage::Proven {
            login: login.map(sanitize_account),
        },
        RelayMessage::LoginDone { account } => RelayMessage::LoginDone {
            account: sanitize_account(account),
        },
        RelayMessage::LoginStarted {
            verification_uri,
            user_code,
            expires_in_seconds,
        } => {
            let user_code = shown(&user_code, MAX_USER_CODE_CHARS);
            match sanitize_login_address(&verification_uri) {
                Some(verification_uri) if !user_code.is_empty() => RelayMessage::LoginStarted {
                    verification_uri,
                    user_code,
                    expires_in_seconds,
                },
                _ => RelayMessage::Refused {
                    refusal: Refusal::LoginUnavailable,
                    message: "the relay offered a login this server will not show: it must name \
                              an https address to visit and a code to enter there"
                        .to_owned(),
                },
            }
        }
        RelayMessage::Logins { logins, cut_short } => RelayMessage::Logins {
            logins: logins
                .into_iter()
                .map(|login| ListedLogin {
                    hostname: shown(&login.hostname, MAX_LISTED_HOSTNAME_CHARS),
                    ..login
                })
                .collect(),
            cut_short,
        },
        RelayMessage::Refused { refusal, message } => RelayMessage::Refused {
            refusal,
            message: named_or(
                shown(&message, intake::MAX_REASON_CHARS),
                "the relay did not say why",
            ),
        },
        message @ (RelayMessage::Challenge { .. }
        | RelayMessage::Forgotten
        | RelayMessage::Waiting
        | RelayMessage::Reach { .. }
        | RelayMessage::Joined
        | RelayMessage::Unrecognized) => message,
    }
}

fn sanitize_account(Account { provider, username }: Account) -> Account {
    Account {
        provider: named_or(shown(&provider, MAX_PROVIDER_CHARS), "unknown"),
        username: named_or(shown(&username, MAX_USERNAME_CHARS), "unknown"),
    }
}

fn named_or(text: String, otherwise: &str) -> String {
    if text.is_empty() {
        otherwise.to_owned()
    } else {
        text
    }
}

fn sanitize_login_address(address: &str) -> Option<String> {
    if address.len() > MAX_LOGIN_ADDRESS_LEN
        || address
            .chars()
            .any(|character| unseen(character) || character.is_whitespace())
    {
        return None;
    }
    let url = reqwest::Url::parse(address).ok()?;
    let usable = url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none();
    usable.then(|| {
        if address.is_ascii() {
            address.to_owned()
        } else {
            url.into()
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, Ipv4Addr, SocketAddr},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use shaman_identity::{
        CallbackSigner, IdentityKind,
        testing::{all_fresh_signers, fresh_signer},
    };
    use shaman_relay::{
        Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, ScriptedProvider,
        TlsFiles, start,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    fn to_pem(label: &str, der: &[u8]) -> String {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let mut out = format!("-----BEGIN {label}-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap());
            out.push('\n');
        }
        out.push_str(&format!("-----END {label}-----\n"));
        out
    }

    fn mint_ca_and_leaf(dir: &std::path::Path, host: &str) -> (CertificateDer<'static>, TlsFiles) {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        // Windows treats equal issuer and subject names as self-signed.
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Fixture root");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let ca_issuer = Issuer::from_params(&ca_params, &ca_key);

        let leaf_key = KeyPair::generate().unwrap();
        let leaf_params = CertificateParams::new(vec![host.to_owned()]).unwrap();
        let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_issuer).unwrap();

        let chain_path = dir.join("fullchain.pem");
        let key_path = dir.join("privkey.pem");
        std::fs::write(
            &chain_path,
            format!(
                "{}{}",
                to_pem("CERTIFICATE", leaf_cert.der()),
                to_pem("CERTIFICATE", ca_cert.der())
            ),
        )
        .unwrap();
        std::fs::write(&key_path, to_pem("PRIVATE KEY", &leaf_key.serialize_der())).unwrap();
        (
            CertificateDer::from(ca_cert.der().to_vec()),
            TlsFiles::new(chain_path, key_path),
        )
    }

    /// Minimal HTTP CONNECT proxy for testing PQ HTTPS through proxies without
    /// classical downgrade.
    async fn spawn_connect_proxy(
        target: SocketAddr,
        reject_status: Option<&'static str>,
    ) -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                hits_c.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    loop {
                        let Ok(n) = client.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    if let Some(status) = reject_status {
                        let _ = client
                            .write_all(format!("HTTP/1.1 {status}\r\n\r\n").as_bytes())
                            .await;
                        return;
                    }
                    let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                        return;
                    };
                    let _ = client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await;
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });
        (proxy_addr, hits, handle)
    }

    /// Classical-only TLS 1.3 or TLS 1.2 terminator (no X25519MLKEM768) that
    /// counts handshake attempts to assert zero classical retry.
    async fn spawn_classical_tls_server(
        dir: &std::path::Path,
        host: &str,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> (
        SocketAddr,
        CertificateDer<'static>,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let (ca_der, files) = mint_ca_and_leaf(dir, host);
        let chain = {
            use rustls::pki_types::pem::PemObject;
            CertificateDer::pem_file_iter(files.certificate_chain())
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let key = {
            use rustls::pki_types::pem::PemObject;
            rustls::pki_types::PrivateKeyDer::from_pem_file(files.private_key()).unwrap()
        };
        let mut server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            shaman_tls::testing::ring_provider(),
        ))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
        server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                attempts_c.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = acceptor.accept(stream).await;
                });
            }
        });
        (addr, ca_der, attempts, handle)
    }

    /// Transparent TCP forwarder keeping a bound loopback port open so tests
    /// never drop and rebind an ephemeral port (avoiding TOCTOU races).
    fn spawn_tcp_forwarder(
        listener: TcpListener,
        target: SocketAddr,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    if let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                    }
                });
            }
        })
    }

    #[tokio::test]
    async fn pq_dialer_exercises_all_four_strategies_over_loopback_http_exception() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("relay.db");
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
        let route = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let public_address = format!("http://{}", route.local_addr().unwrap());

        let relay = start(
            RelayConfig::new((Ipv4Addr::LOCALHOST, 0).into(), &db, &public_address)
                .with_connection_log(std::io::sink())
                .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>])),
            provider.clone(),
        )
        .await
        .unwrap();
        let forwarder = spawn_tcp_forwarder(route, relay.address());

        let dialer = PqDialer::new();
        let timeout = Duration::from_secs(5);
        let signers = all_fresh_signers();

        // Non-loopback plain HTTP is refused before dialing.
        assert!(matches!(
            dialer
                .open("http://relay.example.com", &signers[0], timeout)
                .await,
            Err(DialFailure::Refused(_))
        ));

        // First login for all 4 strategies over loopback HTTP.
        for (idx, signer) in signers.iter().enumerate() {
            let (mut conv, login) = dialer.open(&public_address, signer, timeout).await.unwrap();
            assert!(login.is_none());
            conv.say(&ServerMessage::BeginLogin {
                hostname: format!("srv-{idx}"),
            })
            .await
            .unwrap();
            let RelayMessage::LoginStarted { user_code, .. } = conv.hear().await.unwrap() else {
                panic!("expected LoginStarted");
            };
            assert!(provider.approve(
                &user_code,
                RelayIdentity {
                    subject: "42".to_owned(),
                    username: "octocat".to_owned(),
                }
            ));
            let RelayMessage::LoginDone { account } = conv.hear().await.unwrap() else {
                panic!("expected LoginDone");
            };
            assert_eq!(account.username, "octocat");
            conv.close().await;
        }

        // Wait on strategy 0, list & join from strategy 3 by full 32-byte pin.
        let (mut waiting, _) = dialer
            .open(&public_address, &signers[0], timeout)
            .await
            .unwrap();
        waiting.say(&ServerMessage::Wait).await.unwrap();
        assert_eq!(waiting.hear().await, Some(RelayMessage::Waiting));

        let listed = dialer
            .list_logins(&public_address, &signers[3], timeout)
            .await
            .unwrap();
        assert!(!listed.cut_short);
        assert_eq!(listed.logins.len(), 3);
        assert_eq!(listed.logins[0].fingerprint, signers[0].fingerprint());
        assert!(listed.logins[0].waiting);

        let stop = Arc::new(Stop::default());
        let dialer_join = dialer.clone();
        let addr_join = public_address.clone();
        let joiner_signer = signers[3].clone();
        let target_pin = signers[0].fingerprint();
        let stop_join = stop.clone();
        let join_task = tokio::spawn(async move {
            dialer_join
                .join(&addr_join, &joiner_signer, target_pin, timeout, stop_join)
                .await
        });

        let Some(RelayMessage::Reach { join }) = waiting.hear().await else {
            panic!("expected Reach");
        };
        let mut accepted = dialer
            .accept(&public_address, &signers[0], join.0, timeout, stop)
            .await
            .unwrap();
        let mut joined = join_task.await.unwrap().unwrap();

        joined.write_all(b"ping-v2").await.unwrap();
        joined.flush().await.unwrap();
        let mut buf = [0u8; 7];
        accepted.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping-v2");

        drop((joined, accepted));
        waiting.close().await;

        dialer
            .forget(&public_address, &signers[0], timeout)
            .await
            .unwrap();
        let (conv, login) = dialer
            .open(&public_address, &signers[0], timeout)
            .await
            .unwrap();
        assert!(login.is_none());
        conv.close().await;

        forwarder.abort();
        relay.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn pq_dialer_enforces_webpki_pq_https_and_proxy_without_classical_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("relay.db");
        let (ca_der, files) = mint_ca_and_leaf(dir.path(), "relay.test");
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
        let signer = fresh_signer(IdentityKind::SoftwareMlDsa87);
        let timeout = Duration::from_secs(5);

        let route = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let route_addr = route.local_addr().unwrap();
        let public_address = format!("https://relay.test:{}", route_addr.port());

        // Start a PQ HTTPS unstable-2 relay on an ephemeral port without rebinding.
        let relay = start(
            RelayConfig::new(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                &db,
                &public_address,
            )
            .with_connection_log(std::io::sink())
            .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>]))
            .with_tls(files),
            provider,
        )
        .await
        .unwrap();
        let relay_addr = relay.address();
        let forwarder = spawn_tcp_forwarder(route, relay_addr);

        // 1. Trusted CA + PQ TLS 1.3 succeeds directly.
        let trusted_dialer = PqDialer::new()
            .with_extra_roots(vec![ca_der.clone()])
            .with_resolve("relay.test", route_addr);
        let (conv, _) = trusted_dialer
            .open(&public_address, &signer, timeout)
            .await
            .expect("PQ HTTPS with trusted CA succeeds");
        conv.close().await;

        // 2. Normal WebPKI: untrusted CA fails with certificate diagnostic.
        let untrusted_dialer = PqDialer::new().with_resolve("relay.test", route_addr);
        let Err(DialFailure::Unreachable(reason)) = untrusted_dialer
            .open(&public_address, &signer, timeout)
            .await
        else {
            panic!("untrusted CA must fail");
        };
        assert!(reason.contains("certificate"), "got: {reason}");

        // 3. Working CONNECT proxy tunneling to PQ HTTPS relay succeeds.
        let (proxy_addr, proxy_hits, proxy_task) = spawn_connect_proxy(relay_addr, None).await;
        let proxied_dialer = PqDialer::new()
            .with_extra_roots(vec![ca_der.clone()])
            .with_proxy(reqwest::Proxy::all(format!("http://{proxy_addr}")).unwrap());
        let (conv, _) = proxied_dialer
            .open(&public_address, &signer, timeout)
            .await
            .expect("PQ HTTPS via CONNECT proxy succeeds");
        conv.close().await;
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
        proxy_task.abort();

        // 4. Failing proxy (HTTP 502) fails without retry/downgrade.
        let (bad_proxy_addr, bad_proxy_hits, bad_proxy_task) =
            spawn_connect_proxy(relay_addr, Some("502 Bad Gateway")).await;
        let bad_proxy_dialer = PqDialer::new()
            .with_extra_roots(vec![ca_der])
            .with_proxy(reqwest::Proxy::all(format!("http://{bad_proxy_addr}")).unwrap());
        assert!(matches!(
            bad_proxy_dialer
                .open(&public_address, &signer, timeout)
                .await,
            Err(DialFailure::Unreachable(_))
        ));
        assert_eq!(bad_proxy_hits.load(Ordering::SeqCst), 1);
        bad_proxy_task.abort();

        forwarder.abort();
        relay.shutdown().await.unwrap();

        // 5. Classical-only TLS 1.3 terminator behind CONNECT proxy fails with NO classical retry.
        let classical_dir = tempfile::tempdir().unwrap();
        let (classical_addr, classical_ca, classical_attempts, classical_task) =
            spawn_classical_tls_server(
                classical_dir.path(),
                "classical.test",
                &[&rustls::version::TLS13],
            )
            .await;
        let (cproxy_addr, cproxy_hits, cproxy_task) =
            spawn_connect_proxy(classical_addr, None).await;
        let classical_dialer = PqDialer::new()
            .with_extra_roots(vec![classical_ca])
            .with_proxy(reqwest::Proxy::all(format!("http://{cproxy_addr}")).unwrap());
        assert!(matches!(
            classical_dialer
                .open(
                    &format!("https://classical.test:{}", classical_addr.port()),
                    &signer,
                    timeout,
                )
                .await,
            Err(DialFailure::Unreachable(_))
        ));
        assert_eq!(
            cproxy_hits.load(Ordering::SeqCst),
            1,
            "proxy must not be retried with classical fallback"
        );
        assert_eq!(
            classical_attempts.load(Ordering::SeqCst),
            1,
            "no classical TLS retry after X25519MLKEM768 rejection"
        );
        cproxy_task.abort();
        classical_task.abort();

        // 6. TLS 1.2 server directly fails with no downgrade.
        let tls12_dir = tempfile::tempdir().unwrap();
        let (tls12_addr, tls12_ca, tls12_attempts, tls12_task) =
            spawn_classical_tls_server(tls12_dir.path(), "tls12.test", &[&rustls::version::TLS12])
                .await;
        let tls12_dialer = PqDialer::new()
            .with_extra_roots(vec![tls12_ca])
            .with_resolve("tls12.test", tls12_addr);
        assert!(matches!(
            tls12_dialer
                .open(
                    &format!("https://tls12.test:{}", tls12_addr.port()),
                    &signer,
                    timeout,
                )
                .await,
            Err(DialFailure::Unreachable(_))
        ));
        assert_eq!(tls12_attempts.load(Ordering::SeqCst), 1);
        tls12_task.abort();
    }

    #[tokio::test]
    async fn pq_dialer_refuses_bad_challenges_before_signing_and_reports_unstable_1_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("relay.db");
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
        let route = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let public_address = format!("http://{}", route.local_addr().unwrap());

        // 1. Against an unstable-1 relay, PqDialer reports Side::Relay behind without signing.
        let v1_relay = start(
            RelayConfig::new((Ipv4Addr::LOCALHOST, 0).into(), &db, &public_address)
                .with_protocol_versions(vec![relay_protocol::Version::Unstable(1)])
                .with_connection_log(std::io::sink())
                .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>])),
            provider,
        )
        .await
        .unwrap();
        let forwarder = spawn_tcp_forwarder(route, v1_relay.address());

        let inner = fresh_signer(IdentityKind::SoftwareMlDsa87);
        let sign_calls = Arc::new(AtomicUsize::new(0));
        let sign_calls_c = sign_calls.clone();
        let inner_c = inner.clone();
        let counting_signer =
            IdentitySigner::new(CallbackSigner::new(inner.identity().clone(), move |msg| {
                sign_calls_c.fetch_add(1, Ordering::SeqCst);
                inner_c.sign(msg)
            }));

        let dialer = PqDialer::new();
        let err = dialer
            .open(&public_address, &counting_signer, Duration::from_secs(5))
            .await;
        assert!(matches!(
            err,
            Err(DialFailure::Mismatch {
                behind: Side::Relay,
                ..
            })
        ));
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        forwarder.abort();
        v1_relay.shutdown().await.unwrap();

        // 2. Against a hostile relay returning bad Challenge (wrong version, wrong address,
        //    non-canonical address such as trailing slash or uppercase scheme, or bad nonce length),
        //    PqDialer refuses BEFORE signing (0 calls to signer).
        enum ChallengeRelay {
            Exact,
            TrailingSlash,
            UppercaseScheme,
            Other(&'static str),
        }
        for (version, nonce_len, relay_kind) in [
            (
                relay_protocol::Version::Unstable(1),
                NONCE_LEN,
                ChallengeRelay::Exact,
            ),
            (
                VERSION,
                NONCE_LEN,
                ChallengeRelay::Other("https://other-relay.example.com"),
            ),
            (VERSION, NONCE_LEN, ChallengeRelay::TrailingSlash),
            (VERSION, NONCE_LEN, ChallengeRelay::UppercaseScheme),
            (VERSION, NONCE_LEN - 1, ChallengeRelay::Exact),
            (VERSION, NONCE_LEN + 1, ChallengeRelay::Exact),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let mock_addr = listener.local_addr().unwrap();
            let mock_url = format!("http://{mock_addr}");
            let challenged_relay = match relay_kind {
                ChallengeRelay::Exact => mock_url.clone(),
                ChallengeRelay::TrailingSlash => format!("{mock_url}/"),
                ChallengeRelay::UppercaseScheme => format!("HTTP://{mock_addr}"),
                ChallengeRelay::Other(other) => other.to_owned(),
            };
            let challenge = RelayMessage::Challenge {
                version,
                nonce: Bytes(vec![7; nonce_len]),
                relay: challenged_relay,
            };
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = ws.next().await; // Hello
                let text = serde_json::to_string(&challenge).unwrap();
                let _ = ws.send(Message::Text(text.into())).await;
                let _ = ws.next().await;
            });
            let res = dialer
                .open(&mock_url, &counting_signer, Duration::from_secs(5))
                .await;
            assert!(res.is_err(), "bad challenge must fail");
            assert_eq!(
                sign_calls.load(Ordering::SeqCst),
                0,
                "signer must NEVER be called for invalid challenge"
            );
            let _ = task.await;
        }
    }

    #[test]
    fn durable_login_reference_carries_full_pin_and_matches_identity() {
        let signer_a = fresh_signer(IdentityKind::HardwareMlDsa87);
        let signer_b = fresh_signer(IdentityKind::SoftwareMlDsa87);

        let stored = StoredRelayV2 {
            address: "https://relay.example.com".to_owned(),
            logged_in: true,
            login_needed: false,
            login_fingerprint: Some(signer_a.fingerprint()),
            extension: serde_json::Map::new(),
        };
        assert!(stored.matches_identity(&signer_a.fingerprint()));
        assert!(!stored.matches_identity(&signer_b.fingerprint()));

        let json = serde_json::to_string(&stored).unwrap();
        assert!(json.contains(&signer_a.fingerprint().to_hex()));
        let roundtrip: StoredRelayV2<serde_json::Map<String, serde_json::Value>> =
            serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, stored);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn relay_v2_classifies_accept_as_inbound_open_as_local_and_frees_capacity_on_drop() {
        use std::sync::{Mutex as StdMutex, mpsc};

        use shaman_identity::{
            AttemptGuard, CanonicalIdentity, HardwareSigningJob, JobFailure,
            MAX_WAITING_SIGNATURES, ScheduledSigner, Signer, SigningSchedulerConfig,
            SoftwareMlDsa87Signer,
        };

        type GateSlot = Arc<StdMutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;

        struct GatedJob {
            inner: SoftwareMlDsa87Signer,
            gate: GateSlot,
        }

        impl HardwareSigningJob for GatedJob {
            fn sign_attempt(
                &mut self,
                message: &[u8],
                guard: &AttemptGuard,
            ) -> Result<Vec<u8>, JobFailure> {
                guard.check()?;
                if let Some((entered, release)) = self.gate.lock().unwrap().take() {
                    let _ = entered.send(());
                    let _ = release.recv();
                }
                self.inner.sign(message).map_err(JobFailure::from)
            }

            fn reopen(&mut self) -> Result<(), JobFailure> {
                Ok(())
            }
        }

        let sw = SoftwareMlDsa87Signer::from_seed(&[0x31; 32]);
        let hw_identity = CanonicalIdentity::hardware_ml_dsa_87(sw.public_key_bytes());
        let gate = Arc::new(StdMutex::new(None));
        let gate_clone = Arc::clone(&gate);
        let signer = IdentitySigner::new(
            ScheduledSigner::spawn_hardware(
                move || {
                    Ok((
                        hw_identity,
                        GatedJob {
                            inner: sw,
                            gate: gate_clone,
                        },
                    ))
                },
                SigningSchedulerConfig::default()
                    .with_sign_timeout(Duration::from_secs(5))
                    .with_shutdown_timeout(Duration::from_millis(200)),
            )
            .unwrap(),
        );

        // Minimal mock relay answering Hello -> Challenge -> Proof -> Proven / Accept -> Joined.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let mock_url = format!("http://{mock_addr}");
        let mock_url_for_server = mock_url.clone();
        let server_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let relay_addr = mock_url_for_server.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let Some(Ok(Message::Text(_))) = ws.next().await else {
                        return;
                    };
                    let challenge = RelayMessage::Challenge {
                        version: VERSION,
                        nonce: Bytes(vec![0xAB; NONCE_LEN]),
                        relay: relay_addr,
                    };
                    let _ = ws
                        .send(Message::Text(
                            serde_json::to_string(&challenge).unwrap().into(),
                        ))
                        .await;
                    let Some(Ok(Message::Text(_))) = ws.next().await else {
                        return;
                    };
                    let proven = RelayMessage::Proven { login: None };
                    let _ = ws
                        .send(Message::Text(
                            serde_json::to_string(&proven).unwrap().into(),
                        ))
                        .await;
                    if let Some(Ok(Message::Text(_))) = ws.next().await {
                        let joined = RelayMessage::Joined;
                        let _ = ws
                            .send(Message::Text(
                                serde_json::to_string(&joined).unwrap().into(),
                            ))
                            .await;
                    }
                });
            }
        });

        let dialer = PqDialer::new();

        // 1. Hold the single hardware worker busy behind the gate.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *gate.lock().unwrap() = Some((entered_tx, release_rx));
        let blocker = signer
            .submit_with_context(b"active-blocker".to_vec(), &SignContext::inbound())
            .unwrap();
        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
            .await
            .unwrap();

        // 2. Fill 15 waiting slots with inbound work, then call PqDialer::accept (which opens an
        //    OUTGOING WebSocket to the relay!) and verify it is classified as SignOrigin::Inbound!
        let mut inbound_handles = Vec::new();
        for i in 0..(MAX_WAITING_SIGNATURES - 1) {
            inbound_handles.push(
                signer
                    .submit_with_context(format!("in-{i}").into_bytes(), &SignContext::inbound())
                    .unwrap(),
            );
        }

        let accept_dialer = dialer.clone();
        let accept_url = mock_url.clone();
        let accept_signer = signer.clone();
        let accept_task = tokio::spawn(async move {
            accept_dialer
                .accept(
                    &accept_url,
                    &accept_signer,
                    vec![1, 2, 3],
                    Duration::from_secs(5),
                    Arc::new(Stop::default()),
                )
                .await
        });

        // Wait until PqDialer::accept reaches the signing queue as the 16th INBOUND waiter.
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snap = signer.signing_metrics().unwrap();
            if snap.waiting_inbound == MAX_WAITING_SIGNATURES {
                assert_eq!(
                    snap.waiting_local, 0,
                    "relay accept MUST classify as Inbound even on an outgoing WebSocket"
                );
                break;
            }
            assert!(tokio::time::Instant::now() < wait_deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 3. Abort/drop the in-flight accept future -> frees its waiting slot immediately!
        accept_task.abort();
        let _ = accept_task.await;
        let snap = signer.signing_metrics().unwrap();
        assert_eq!(snap.waiting_inbound, MAX_WAITING_SIGNATURES - 1);
        assert_eq!(snap.inbound.cancelled, 1);

        // 4. Refill the 16th waiting inbound slot, then invoke PqDialer::open (own relay presence)
        //    -> MUST classify as Local, evict newest waiting inbound borrower, and succeed!
        inbound_handles.push(
            signer
                .submit_with_context(b"in-15".to_vec(), &SignContext::inbound())
                .unwrap(),
        );
        assert_eq!(
            signer.signing_metrics().unwrap().waiting_inbound,
            MAX_WAITING_SIGNATURES
        );

        let open_dialer = dialer.clone();
        let open_url = mock_url.clone();
        let open_signer = signer.clone();
        let open_task = tokio::spawn(async move {
            open_dialer
                .open(&open_url, &open_signer, Duration::from_secs(5))
                .await
        });

        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snap = signer.signing_metrics().unwrap();
            if snap.waiting_local == 1 && snap.inbound.evicted_for_local == 1 {
                break;
            }
            assert!(tokio::time::Instant::now() < wait_deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Release active blocker -> local PqDialer::open completes cleanly!
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        let (conv, _login) = open_task.await.unwrap().expect("local relay open succeeds");
        conv.close().await;

        let evicted = inbound_handles.pop().unwrap();
        assert!(evicted.await.unwrap_err().is_transient());
        for h in inbound_handles {
            h.await.unwrap();
        }

        let final_snap = signer.signing_metrics().unwrap();
        assert_eq!(final_snap.local.succeeded, 1);
        assert_eq!(final_snap.inbound.evicted_for_local, 1);
        assert_eq!(final_snap.spawned_workers, 1);

        server_task.abort();
    }

    #[tokio::test]
    async fn failed_keep_alive_upgrade_does_not_reuse_pooled_connection() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_server = Arc::clone(&accepted);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                accepted_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    // Keep the TCP connection open across requests like an HTTP/1.1
                    // keep-alive reverse proxy returning 502 Bad Gateway.
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if stream
                            .write_all(
                                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                            )
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });

        let dialer = PqDialer::new();
        let signer = fresh_signer(IdentityKind::SoftwareMlDsa87);
        let url = format!("http://{addr}");

        for _ in 0..2 {
            let Err(DialFailure::Unreachable(reason)) =
                dialer.open(&url, &signer, Duration::from_secs(2)).await
            else {
                panic!("502 Bad Gateway must fail as Unreachable");
            };
            assert!(reason.contains("502"), "got: {reason}");
        }

        assert_eq!(
            accepted.load(Ordering::SeqCst),
            2,
            "each retry after a keep-alive 502 must open a fresh TCP connection rather than \
             reusing a pooled socket"
        );
        server.abort();
    }
}
