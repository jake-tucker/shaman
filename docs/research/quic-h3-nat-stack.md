# Research: Rust QUIC, HTTP/3, and NAT Traversal Stack

- **Ticket:** [#1067](https://github.com/jake-tucker/shaman/issues/1067) (parent map [#1064](https://github.com/jake-tucker/shaman/issues/1064))
- **Unblocks:** [#1070](https://github.com/jake-tucker/shaman/issues/1070) (QUIC & HTTP/3 transport architecture), [#1071](https://github.com/jake-tucker/shaman/issues/1071) (NAT traversal protocol, signaling, and Relay QUIC/UDP design)
- **Date:** 2026-12-07
- **Shaman baseline inspected:** `rustls 0.23.43`, `ring 0.17.14`, `libcrux-ml-kem`, `tokio 1.47.1`, `axum 0.8.4`, `hyper 1.11.0`, `http 1.5.0`, `bytes 1.12.1`, `crates/shaman-tls`, `crates/shaman-pairing`, `crates/shaman-client`, `crates/shaman-thin-client`, `crates/shaman-relay-protocol`, `crates/shaman-relay`, `src/serving.rs`, ADR-0076, ADR-0090.

---

## Executive Summary

1. **QUIC + Shaman's `rustls 0.23` stack (`quinn` vs. `noq`):** Both `quinn` (`quinn-proto 0.11.19` / `0.12.0` on `main`) and n0's hard fork `noq` (`1.1.0` released / `1.6.0` on `main`) work cleanly with Shaman's custom `shaman_tls::tls13_provider()`, `PinnedServerKey`, `PinnedPeers`, enrollment certificates, `enable_sni = false`, and blocking hardware P-256 `IdentitySigner` — **with one mandatory non-obvious adapter step**: `QuicClientConfig::try_from` / `QuicServerConfig::try_from` **fails with `NoInitialCipherSuite`** because `shaman-tls` intentionally omits `TLS13_AES_128_GCM_SHA256`, which RFC 9001 §5.2 requires for QUIC Initial packet protection. Both crates provide `QuicClientConfig::with_initial` and `QuicServerConfig::with_initial` specifically for this case, allowing Initial packets to use `ring::cipher_suite::TLS13_AES_128_GCM_SHA256` while keeping Handshake and 1-RTT traffic strictly on Shaman's 256-bit AEAD suites (`TLS13_AES_256_GCM_SHA384` / `TLS13_CHACHA20_POLY1305_SHA256`).
2. **`X25519MLKEM768` ClientHello vs. QUIC Initial MTU & Amplification:** Shaman's `ClientHello` (~1,420–1,480 bytes with `X25519MLKEM768` 1,216 B + hybrid fallback `X25519` 32 B) splits automatically across **2 QUIC Initial packets** at `initial_mtu = 1200`. Because each Initial datagram is padded to 1,200 B (RFC 9000 §14.1), the server receives 2,400 B and gets a **7,200 B** 3× anti-amplification budget (RFC 9000 §8.1), easily covering Shaman's ~1,800–2,000 B server flight in 1 RTT without black-holing sub-1500 MTU links. Keep `min_mtu = initial_mtu = 1200` and rely on DPLPMTUD post-handshake.
3. **HTTP/3 & SSE (`h3` / `h3-quinn`):** `hyperium/h3` is actively maintained in late 2026 (preparing `h3 0.1.0` / `h3-quinn 0.0.11`, issue #390), but published `h3 0.0.8` / `h3-quinn 0.0.10` (May 2025) has critical bugs fixed only on `main` or in open PRs (unflushed `send_data` before `finish()` #360, QPACK "Header Accordion" OOM #379, truncated-DATA panic #386). Furthermore, dropping `h3::client::RequestStream` does **not** send `H3_REQUEST_CANCELLED` (`0x010c`); `quinn::RecvStream::drop` sends `STOP_SENDING(0)` and `quinn::SendStream::drop` sends FIN, so Shaman's HTTP/3 `AnswerBody` **must** explicitly cancel streams in `Drop`. Dependency overhead on iOS `[profile.size]` is modest (pure Rust over existing `ring` + `rustls` + `tokio`, zero new C crypto libraries).
4. **Socket Muxing & NAT Traversal:** `quinn` / `noq`'s `AsyncUdpSocket` supports multiplexing QUIC, address-reflection probes, and hole-punching pings on one UDP socket via RFC 7983 / RFC 9443 first-byte demuxing — **but `EndpointConfig::grease_quic_bit` defaults to `true`**, which flips the QUIC Fixed Bit (`0x40`) on 50% of outgoing packets and causes 1-RTT Short Headers to collide with STUN (`0x00..=0x03`). Disabling `grease_quic_bit(false)` is mandatory when sharing a socket with non-QUIC probes. `noq` uniquely adds in-protocol QAD (`OBSERVED_ADDRESS`), Multipath QUIC, and n0 NAT traversal (`ADD_ADDRESS` / `REACH_OUT`) at the cost of maintaining a ~500-LOC `h3::quic` adapter instead of using `h3-quinn` directly.
5. **End-to-End QUIC over `shaman-relay` (ADR-0076 Depth 2):** Wrapping a 1,200-byte inner QUIC Initial packet inside outer RFC 9221 QUIC Datagrams (~34–48 B overhead) or MASQUE (`CONNECT-UDP`, ~38–54 B overhead) **cannot fit** at outer QUIC's default 1,200 B `initial_mtu` (`max_datagram_size` ≈ 1,170 B) and exceeds the 1,280-byte IPv6 minimum-MTU UDP payload (1,232 B) unless outer DPLPMTUD succeeds first or a fallback carrier exists. Carrying inner QUIC datagrams over the existing `/connect` WebSocket (as `iroh-relay` and Tailscale DERP do) has zero MTU cliff, works through any TCP-only reverse proxy, and preserves ADR-0090 `Shaman-Server-Fingerprint` sharding (including Cloudflare Durable Objects) out of the box; an optional UDP carrier (either outer QUIC + RFC 9221 Datagrams with shard-routed CIDs and outer PMTUD, or lightweight authenticated UDP encapsulation with ~17 B overhead and shard-encoded tokens) can sit cleanly beside it.

---

## 1. Rust QUIC (`quinn` vs. `noq`) + Shaman's `rustls 0.23` Stack

### 1.1 Crate Lineage, Versions, and Feature Comparison (Late 2026)

| Dimension | `quinn` (`quinn-rs/quinn`) | `noq` (`n0-computer/noq`) |
|---|---|---|
| **Latest release / `main`** | `quinn-proto 0.11.19` & `quinn-udp 0.6.3` (Sep 2026); `main` at `0.12.0` | `noq-v1.1.0` (Jul 2026); `main` at `1.6.0` |
| **Origin & scope** | Canonical Rust IETF QUIC stack (RFC 9000/9001/9002/9221/9287/9368/9369) | Hard fork of `quinn` by n0 (creators of `iroh`) for P2P/mesh QUIC extensions |
| **Toolchain & core deps** | Rust 1.88, edition 2024, `rustls 0.23`, `ring 0.17`, `tokio 1.28+`, `socket2 0.5–0.6`, `windows-sys 0.52–0.101` | Rust 1.88, edition 2024, `rustls 0.23.46`, `ring 0.17`, `tokio 1.47`, `socket2 0.5–0.6`, `windows-sys 0.61` |
| **`rustls` custom provider + `with_initial`** | Yes (`QuicClientConfig::with_initial`, `QuicServerConfig::with_initial`) | Yes (identical `with_initial` API in `noq-proto/src/crypto/rustls.rs`) |
| **RFC 9221 Unreliable Datagrams** | Yes (`send_datagram`, `read_datagram`, `max_datagram_size`) | Yes |
| **RFC 9000 §9 Connection Migration & `Endpoint::rebind`** | Yes (single active path; passive server NAT rebinding + client `rebind`) | Yes + **Multipath QUIC** (`draft-ietf-quic-multipath`, `max_concurrent_multipath_paths`) |
| **QAD (`OBSERVED_ADDRESS`)** | No | **Yes** (`noq-proto/src/address_discovery.rs`: `send_observed_address_reports` / `receive_observed_address_reports`) |
| **In-protocol NAT traversal (QNT)** | No | **Yes** (`noq-proto/src/n0_nat_traversal.rs`: `ADD_ADDRESS`, `REACH_OUT`, `REMOVE_ADDRESS`) |
| **HTTP/3 ecosystem adapter** | Official `hyperium/h3-quinn` (targets `quinn 0.11`; `0.12` pending) | No official `hyperium` crate; community `Le-Maz/iroh-h3` or ~500-LOC in-tree `h3::quic` impl |

*Primary sources:* [`quinn-rs/quinn` `Cargo.toml`](https://github.com/quinn-rs/quinn/blob/main/Cargo.toml), [`quinn/Cargo.toml`](https://github.com/quinn-rs/quinn/blob/main/quinn/Cargo.toml), [`n0-computer/noq` `Cargo.toml`](https://github.com/n0-computer/noq/blob/main/Cargo.toml), [`noq/README.md`](https://github.com/n0-computer/noq/blob/main/README.md), [`noq-proto/src/config/transport.rs`](https://github.com/n0-computer/noq/blob/main/noq-proto/src/config/transport.rs).

### 1.2 Custom `CryptoProvider`, 256-Bit AEAD Policy, and the `NoInitialCipherSuite` Trap

Shaman's `crates/shaman-tls/src/lib.rs` builds a custom `rustls::crypto::CryptoProvider` from `ring::default_provider()` with:
- `kx_groups = [X25519MLKEM768, X25519, SECP256R1, SECP384R1]` (`crates/shaman-tls/src/lib.rs:20-25`)
- `TLS13_CIPHER_SUITES = [TLS13_AES_256_GCM_SHA384, TLS13_CHACHA20_POLY1305_SHA256]` (`crates/shaman-tls/src/lib.rs:28-31`) — **explicitly omitting `TLS13_AES_128_GCM_SHA256`**.

**Why `TryFrom` fails:** RFC 9001 §5.2 mandates that QUIC **Initial** packets are always protected with AES-128-GCM and SHA-256 derived from the client's Destination Connection ID and a fixed version salt (this provides tamper/obfuscation protection, not confidentiality, since Initial keys are public). Both `quinn-proto/src/crypto/rustls.rs` and `noq-proto/src/crypto/rustls.rs` implement `TryFrom<Arc<rustls::ClientConfig>>` and `TryFrom<Arc<rustls::ServerConfig>>` by scanning `inner.crypto_provider().cipher_suites` for `CipherSuite::TLS13_AES_128_GCM_SHA256`:

```rust
// quinn-proto/src/crypto/rustls.rs & noq-proto/src/crypto/rustls.rs
pub(crate) fn initial_suite_from_provider(
    provider: &Arc<rustls::crypto::CryptoProvider>,
) -> Option<Suite> {
    provider
        .cipher_suites
        .iter()
        .find_map(|cs| match (cs.suite(), cs.tls13()) {
            (CipherSuite::TLS13_AES_128_GCM_SHA256, Some(suite)) => Some(suite.quic_suite()),
            _ => None,
        })
        .flatten()
}
```

Passing a `rustls::ClientConfig` or `ServerConfig` built with `shaman_tls::tls13_provider()` into `QuicClientConfig::try_from` / `QuicServerConfig::try_from` therefore **immediately returns `Err(NoInitialCipherSuite)`**.

**Exact supported fix (zero weakening of Shaman's 256-bit AEAD policy):** Both `quinn-proto` and `noq-proto` expose `QuicClientConfig::with_initial` and `QuicServerConfig::with_initial` explicitly documented as *"useful if you want to avoid the initial cipher suite for traffic encryption"*:

```rust
let initial = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
    .tls13()
    .expect("TLS 1.3 suite")
    .quic_suite()
    .expect("ring supports QUIC initial suite");

let quic_client = QuicClientConfig::with_initial(Arc::new(rustls_client_cfg), initial)?;
let quic_server = QuicServerConfig::with_initial(Arc::new(rustls_server_cfg), initial)?;
```

With `with_initial`:
- Only RFC 9001 Initial packet protection (public salt-derived keys) uses AES-128-GCM-SHA256.
- TLS 1.3 handshake negotiation still offers **only** `TLS13_AES_256_GCM_SHA384` and `TLS13_CHACHA20_POLY1305_SHA256`, so Handshake and 1-RTT QUIC packets remain strictly 256-bit AEAD and AES-128-GCM peers are still rejected.
- `quinn` / `noq` should be built with `default-features = false, features = ["runtime-tokio", "rustls-ring"]` so neither crate pulls in `aws-lc-rs`. Note that `quinn-proto`'s `is_valid_retry` / `retry_tag` uses `ring::aead::AES_128_GCM` directly under `feature = "ring"` (RFC 9001 §5.8 Retry integrity tag), reusing the `ring 0.17` Shaman already links.

*Primary sources:* [RFC 9001 §5.2 & §5.8](https://www.rfc-editor.org/rfc/rfc9001.html), [`quinn-proto/src/crypto/rustls.rs`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/crypto/rustls.rs), [`noq-proto/src/crypto/rustls.rs`](https://github.com/n0-computer/noq/blob/main/noq-proto/src/crypto/rustls.rs), `crates/shaman-tls/src/lib.rs:28-64`.

### 1.3 `X25519MLKEM768` ClientHello Size vs. QUIC Initial MTU, Fragmentation, and Amplification

Shaman's `crates/shaman-tls/src/kx.rs` implements `X25519MLKEM768` (`0x11EC`, `draft-ietf-tls-ecdhe-mlkem`) using `libcrux-ml-kem` + `ring` X25519, **and** implements `ActiveKeyExchange::hybrid_component()` (`kx.rs:138-140`), causing `rustls` to transmit **both** the hybrid share and a classical X25519 share in the first `ClientHello` to avoid a `HelloRetryRequest` against classical peers:

| Handshake message | Shaman byte breakdown | Approximate total |
|---|---|---|
| **Client `ClientHello`** | TLS record/handshake framing + random + session_id + 2 cipher suites + extensions + QUIC transport parameters (~140–200 B; **no SNI** because `enable_sni = false`) + `X25519MLKEM768` key share (4 + 1,184 + 32 = 1,220 B) + `X25519` hybrid fallback share (4 + 32 = 36 B) | **~1,400–1,460 bytes** |
| **Server flight (`ServerHello` + `EncryptedExtensions` + `CertificateRequest` + `Certificate` + `CertificateVerify` + `Finished`)** | `ServerHello` with `X25519MLKEM768` server share (1,088 + 32 = 1,120 B + ~90 B framing = ~1,210 B, carried in Initial CRYPTO) + Handshake flight: `EncryptedExtensions` (~60–90 B w/ QUIC transport params) + `CertificateRequest` (~50 B) + self-signed P-256 `Certificate` (~350–450 B) + P-256 `CertificateVerify` (~76 B) + `Finished` (52 B) | **~1,210 B Initial + ~650 B Handshake (~1,860 B total)** |

**How `quinn-proto` / `noq-proto` handles this:**
1. **Automatic multi-packet Initial `CRYPTO` fragmentation (RFC 9000 §7.5 & §17.2.2):** At the default `initial_mtu = 1200` (`min_mtu = 1200`), a QUIC Initial packet with 8-byte DCID/SCID, zero token, and 16-byte AEAD tag has ~48 bytes of header/framing overhead, leaving ~1,152 bytes of `CRYPTO` payload per packet. `quinn-proto` writes the ~1,450-byte `ClientHello` into `spaces[SpaceId::Initial].crypto_stream` (`Assembler` on the receive side, `quinn-proto/src/connection/spaces.rs:57`) and automatically emits **2 Initial UDP datagrams** back-to-back in Flight 1.
2. **Padding & RFC 9000 §8.1 3× Anti-Amplification Budget:** Per RFC 9000 §14.1, a client pads *every* UDP datagram carrying an Initial packet to at least `MIN_INITIAL_SIZE` (1,200 bytes). Thus the server receives **2 × 1,200 = 2,400 bytes** in Flight 1, unlocking a **`3 × 2,400 = 7,200`-byte** unvalidated anti-amplification budget (`quinn-proto/src/connection/mod.rs:617-623`). That comfortably accommodates Shaman's entire ~1,860-byte server flight (~2,000 bytes with QUIC headers across 2 datagrams) in a **single RTT** without hitting the anti-amplification stall that larger classical X.509 certificate chains sometimes suffer!
3. **Why NOT to raise `initial_mtu` / `min_mtu` to fit `ClientHello` in 1 packet:**
   - `quinn`'s own `quinn/tests/post_quantum.rs` tests `X25519MLKEM768` at `min_mtu = 1274` ("worst-case header") and `1433`, confirming `quinn` supports `X25519MLKEM768` cleanly, and verifies `HandshakeData::key_exchange_group == NamedGroup::X25519MLKEM768` (exposed in `quinn` commit `482d175`, Nov 2026).
   - However, raising `min_mtu` above 1,200 (e.g., to 1,450 to fit the `ClientHello` in one datagram) **breaks handshakes** on IPv6 minimum-MTU links (1,280 B IPv6 = 1,232 B UDP payload), cellular networks, VPNs (WireGuard/Tailscale MTU 1280–1420), and Relay-encapsulated paths because QUIC sets `DF=1` (`IP_PMTUDISC_PROBE` / `IP_DONTFRAG` / `IPV6_DONTFRAG`, RFC 9000 §14.1) and routers silently drop oversized datagrams.
   - **Recommendation:** Keep `min_mtu = 1200` and `initial_mtu = 1200` (the RFC 9000 §14.1 safe floor) and leave DPLPMTUD (`MtuDiscoveryConfig`, RFC 8899) enabled post-handshake so bulk streams automatically scale up to ~1,452 B on clean links while `X25519MLKEM768` handshakes never black-hole on constrained links.
   - **Note on Initial packet loss:** Splitting `ClientHello` across 2 Initial datagrams doubles the chance of losing one packet on a lossy link before the server can reply; QUIC's PTO timer retransmits the lost Initial fragment automatically. Note also that Shaman's `hybrid_component()` adds only 36 bytes (not what pushed it over 1,152 B — ML-KEM-768's 1,184 B key alone already exceeds 1,152 B).

*Primary sources:* [RFC 9000 §7.5, §8.1, §14.1, §14.3](https://www.rfc-editor.org/rfc/rfc9000.html), [`quinn/tests/post_quantum.rs`](https://github.com/quinn-rs/quinn/blob/main/quinn/tests/post_quantum.rs), [`quinn-proto/src/config/transport.rs`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/config/transport.rs), [`quinn-proto/src/connection/mod.rs`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/connection/mod.rs), `crates/shaman-tls/src/kx.rs`.

### 1.4 Blocking Hardware-Backed `IdentitySigner`, `PinnedServerKey`, `PinnedPeers`, Enrollment Certs, and `enable_sni = false`

Every piece of Shaman's mTLS 1.3 authentication in `crates/shaman-pairing` and `src/serving.rs` maps directly onto `rustls::ClientConfig` / `rustls::ServerConfig` wrapped by `QuicClientConfig::with_initial` / `QuicServerConfig::with_initial`:

| Shaman component | Compatibility with `quinn` / `noq` | Verified mechanics & caveats |
|---|---|---|
| **`IdentitySigner`** (`crates/shaman-pairing/src/signer.rs`, blocking P-256 ECDSA via Secure Enclave ~2–10 ms or TPM 2.0 ~15–60 ms) | **Compatible** | `rustls::sign::SigningKey::sign` is synchronous. Where does it run in `quinn`/`noq`? **(1) Server side:** In `quinn/src/endpoint.rs:454-490`, `EndpointInner::accept` splits accept into 3 phases — Phase 1 reserves state under `EndpointInner::state.lock()`, Phase 2 calls `accepting.accept()` **without holding the Endpoint mutex**, Phase 3 registers the connection. Better still, because Shaman's `X25519MLKEM768` `ClientHello` arrives in **2 Initial packets**, `rustls` cannot complete `ClientHello` parsing or invoke `IdentitySigner::sign()` until the 2nd Initial packet arrives inside the per-connection `ConnectionDriver::poll()` task! **(2) Client side:** `IdentitySigner::sign()` runs when producing `CertificateVerify` in response to the server's `CertificateRequest`, inside the client's `ConnectionDriver::poll()` task. **Impact:** Signing NEVER blocks `EndpointDriver` (which routes UDP packets for all connections) as long as the Tokio runtime has ≥2 worker threads (true for both Shaman Server and `shaman-thin-client`, both of which use `tokio` `rt-multi-thread`). It blocks only one worker thread + that single connection's mutex for the hardware sign duration — identical to `tokio-rustls` today. For high-concurrency TPM signing or `current_thread` tests, wrapping the hardware call in `tokio::task::block_in_place` (when on a multi-thread runtime) or bounding concurrent handshakes (`SERVING_HANDSHAKES_AT_ONCE`) avoids stalling sibling tasks on that worker. |
| **`PinnedServerKey`** (`crates/shaman-pairing/src/client.rs:130-184`, `ServerCertVerifier`) | **Compatible** | Passed directly via `ClientConfig::dangerous().with_custom_certificate_verifier(...)`. Exact same `rustls 0.23` trait and `server_key_rejections` atomic counter. |
| **`PinnedPeers`** (`src/serving.rs:3313-3401`, `ClientCertVerifier` with `client_auth_mandatory() = false`, enrollment cert `CN=shaman-invite-<token>`, revocation tombstones) | **Compatible** | Passed via `ServerConfig::with_client_cert_verifier(...)`. After handshake, `quinn::Connection::peer_identity()` returns `Option<Box<dyn Any>>` downcasting to `Vec<CertificateDer<'static>>` (`quinn-proto/src/crypto/rustls.rs:86-95`), giving `ServingConnectionInfo { peer_key }` cleanly. **Caveat:** Never enable 0.5-RTT (`into_0rtt`) on the server, because 0.5-RTT runs before TLS client authentication finishes (`quinn/src/connection.rs:137-139`). Also keep `enable_early_data = false` / `max_early_data_size = 0` to preserve strict mTLS and replay safety on non-idempotent API calls. |
| **`MultiplexedOnly`** (`src/serving.rs:2932-2941`, `ResolvesServerCert` checking ALPN) | **Compatible** | `rustls::quic::ServerConnection` invokes `ResolvesServerCert::resolve(ClientHello)` identically to TCP TLS. For QUIC, ALPN is `b"h3"` (RFC 9114 §3.1) rather than `b"h2"`. |
| **`tls.enable_sni = false`** (`crates/shaman-pairing/src/client.rs:1312`) | **Compatible (with API detail)** | Verified in `rustls/src/client/hs.rs:702-715`: `rustls::quic::ClientConnection` honors `ClientConfig::enable_sni = false` and omits the SNI extension on the wire. However, `quinn-proto/src/crypto/rustls.rs:329-331` still parses the `server_name: &str` argument of `Endpoint::connect(addr, server_name)` via `ServerName::try_from(server_name)`. Passing `SERVING_IDENTITY_NAME` (`"shaman-server"`) satisfies `quinn`/`noq`'s API while emitting **no SNI** on the wire. |

*Primary sources:* [`quinn/src/endpoint.rs:454-490`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/endpoint.rs), [`quinn/src/connection.rs:135-145,273-286`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/connection.rs), [`quinn-proto/src/crypto/rustls.rs:85-95,320-340`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/crypto/rustls.rs), [`rustls/src/client/hs.rs:702-715`](https://github.com/rustls/rustls/blob/main/rustls/src/client/hs.rs), `crates/shaman-pairing/src/signer.rs`, `src/serving.rs:2932-3401`.

### 1.5 Connection Migration (RFC 9000 §9), Path Validation, NAT Rebinding, and `Endpoint::rebind` Across Platforms

- **How `Endpoint::rebind` / `rebind_abstract` works (`quinn/src/endpoint.rs:271-295`, `noq/src/endpoint.rs:270-292`):**
  1. Replaces `inner.socket` with the new UDP socket, retaining `inner.prev_socket = Some(old_socket)` so in-flight packets aren't torn down mid-poll.
  2. Creates a fresh `UdpSender` per active connection and sends `ConnectionEvent::Rebind(sender)` to every `ConnectionDriver`, then wakes `EndpointDriver`.
  3. **Important semantic detail:** `rebind` affects **all** active connections on that `Endpoint`. Connections whose peer is unreachable from the new interface (e.g., a LAN-only peer after switching from Wi-Fi to cellular) will time out unless the client has a Relay path to migrate/fail over to.
- **Passive NAT rebinding vs. active migration (RFC 9000 §9):**
  - When a client's NAT rebinds or the client calls `Endpoint::rebind`, the server sees 1-RTT packets with a valid Connection ID arrive from a new remote 4-tuple.
  - Per RFC 9000 §8.2 & §9.3, `quinn-proto` switches its send path after verifying non-probing frames and initiates **active path validation** via `PATH_CHALLENGE` / `PATH_RESPONSE` padded to `MIN_INITIAL_SIZE` (1,200 bytes) (`quinn-proto/src/connection/mod.rs:896-901,1056-1088`), limiting unvalidated traffic to the 3× amplification limit until `PATH_RESPONSE` returns.
  - **Limitation of upstream `quinn`:** RFC 9000 §9 only supports **one active path** per connection and only **client-initiated** migration (server cannot proactively migrate to a newly punched direct path while keeping a Relay path hot). By contrast, `noq` implements **Multipath QUIC (`draft-ietf-quic-multipath`)** (`TransportConfig::max_concurrent_multipath_paths`), allowing a single QUIC connection to maintain a live Relay path and probe/promote a direct NAT-punched path concurrently without tearing down streams!
- **Cross-platform socket behaviors in `quinn-udp` (`quinn-udp/src/unix.rs` & `windows.rs`, shared with `noq-udp`):**
  - **Linux:** Sets `IP_MTU_DISCOVER = IP_PMTUDISC_PROBE` (IPv4) and `IPV6_MTU_DISCOVER = IPV6_PMTUDISC_PROBE` + `IPV6_DONTFRAG` (IPv6); enables `UDP_GRO` (up to `UDP_GRO_CNT_MAX = 64` coalesced segments) and `UDP_SEGMENT` (GSO); enables `IP_PKTINFO` / `IPV6_RECVPKTINFO` for multi-homed server source-IP pinning (`quinn-udp/src/unix.rs:117-149`).
  - **macOS & iOS:** Sets `IP_DONTFRAG` (IPv4) and `IPV6_DONTFRAG` (IPv6), `IP_RECVDSTADDR` / `IPV6_RECVPKTINFO`, and bumps `SO_SNDBUF` to `MIN_SAFE_SNDBUF`. **Quirk:** macOS/iOS do **not** support `IP_RECVTOS` on dual-stack sockets (errors ignored at `quinn-udp/src/unix.rs:94-108`). On iOS, OS network transitions (Wi-Fi ↔ cellular) or app backgrounding invalidate existing BSD sockets (`EPIPE` / `ENETDOWN` / `EHOSTUNREACH` / NECP revocation); the Swift shell must watch `NWPathMonitor` and trigger a fresh `std::net::UdpSocket` bind + `Endpoint::rebind` (and re-punch if behind NAT).
  - **Windows:** Uses `WSARecvMsg` (resolved via `WSAIoctl`), detects dual-stack via `IPV6_V6ONLY == 0` (`quinn-udp/src/windows.rs:68-77`), and treats ECN options as best-effort. **Quirk:** `std::net::UdpSocket::bind("[::]:0")` on Windows defaults to `IPV6_V6ONLY = true` (IPv6-only), unlike Linux; creating a dual-stack socket requires `socket2::Socket::set_only_v6(false)` before binding, or using separate IPv4 and IPv6 sockets (as `iroh` does in `iroh/src/socket/transports/ip.rs`).

*Primary sources:* [RFC 9000 §8.2 & §9](https://www.rfc-editor.org/rfc/rfc9000.html), [`quinn/src/endpoint.rs:270-300`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/endpoint.rs), [`quinn-udp/src/unix.rs:94-225`](https://github.com/quinn-rs/quinn/blob/main/quinn-udp/src/unix.rs), [`quinn-udp/src/windows.rs:45-105`](https://github.com/quinn-rs/quinn/blob/main/quinn-udp/src/windows.rs), [`noq-proto/src/config/transport.rs:418-464`](https://github.com/n0-computer/noq/blob/main/noq-proto/src/config/transport.rs).

---

## 2. HTTP/3 & SSE Streaming in Rust (`h3` / `h3-quinn` vs. Alternatives)

### 2.1 2026 Maturity of `hyperium/h3` and Alternatives

| Option | 2026 Status & Maintenance | Crypto / `shaman-tls` Fit | `http 1.x` + `bytes` + `axum` Fit | Assessment for Shaman |
|---|---|---|---|---|
| **`hyperium/h3` + `h3-quinn` (or thin `h3-noq` shim)** | Active in late 2026: last crates.io release `h3 0.0.8` / `h3-quinn 0.0.10` (May 2025); `main` has active fixes through Dec 1, 2026 preparing **`h3 0.1.0` / `h3-quinn 0.0.11`** (issue [#390](https://github.com/hyperium/h3/issues/390)). | **Native** — transport-agnostic via `h3::quic` traits over `quinn` or `noq` (`rustls 0.23` + `shaman-tls`). | **Native** — uses `http = "1"` and `bytes = "1"` directly; ~150–250 LOC adapter bridges `axum::Router` (`tower::Service`) cleanly. | **Strongest fit** once `h3 0.1.0` (or fixed rev) lands; zero C deps; exact `http`/`bytes` match. |
| **`cloudflare/tokio-quiche` (`quiche`)** | Production-proven at Cloudflare & Apple iCloud Private Relay; active. | **Poor** — hard-wired to BoringSSL (C/C++ build, no `rustls::CryptoProvider`, cannot reuse `shaman-tls` `libcrux-ml-kem` or `IdentitySigner` directly). | Separate H3 event loop; requires C/CMake/BoringSSL cross-compile for iOS + Windows + Linux. | **Disqualified** by hardware `IdentitySigner` + `shaman-tls` + pure-Rust/iOS build constraints. |
| **`aws/s2n-quic`** | Mature QUIC transport (RFC 9000), supports `rustls` provider. | Compatible with `rustls`, but no first-party `h3` crate (still uses `hyperium/h3` or custom), no `Endpoint::rebind` parity with `quinn`, no QAD/Multipath. | Would still require `hyperium/h3` + custom `h3::quic` adapter. | No advantage over `quinn` / `noq`. |
| **`reqwest` (`http3` feature)** | Unstable (`--cfg reqwest_unstable`), client-only, wraps `h3` + `h3-quinn` + `quinn` internally. | Does not expose custom `QuicClientConfig::with_initial` or `AsyncUdpSocket` muxing; client-only. | Cannot share client/server UDP socket for NAT hole-punching. | **Unsuitable** for Pairing/NAT-punched transport. |
| **Custom HTTP-over-raw-QUIC framing** | Trivial to write (~300 LOC: length-prefixed JSON/header block + raw body bytes on one QUIC bidi stream per request). | Native over `quinn` / `noq`. | Zero QPACK bugs, zero `h3` churn, trivial cancellation (`STOP_SENDING` / `RESET_STREAM`). | **Worth weighing in #1070:** Shaman only talks Shaman-to-Shaman on the Pairing wire (never browsers/CDNs). Only real downside is non-standard ALPN (no `curl --http3` debugging, no RFC 9114 reuse if third-party H3 clients ever matter). |

**Critical `hyperium/h3` issues verified on `hyperium/h3` (`main`, Dec 2026) that MUST be accounted for:**
- **Fixed on `main` post-`0.0.8` (not in `0.0.8`/`0.0.10`):**
  - [#360](https://github.com/hyperium/h3/pull/360) (`14a1422`, Sep 2026): `h3-quinn` `poll_finish` previously did not flush data buffered by `send_data`, silently truncating response tails before FIN.
  - [#365](https://github.com/hyperium/h3/pull/365) (`102dcd5`, Sep 2026): leaked request-tracking state when a request resolver ended early.
  - [#393](https://github.com/hyperium/h3/pull/393) & [#395](https://github.com/hyperium/h3/pull/395) (Nov–Dec 2026): short-frame and duplicate pseudo-header validation fixes.
- **Open / in-flight for `h3 0.1.0` ([#390](https://github.com/hyperium/h3/issues/390)):**
  - [#379](https://github.com/hyperium/h3/issues/379) (PRs #377/#378): QPACK "Header Accordion" OOM DoS under default server config (must set explicit `max_field_section_size` and wait for bounded QPACK decode).
  - [#386](https://github.com/hyperium/h3/issues/386): Peer-reachable panic when a truncated `DATA` frame leaves `remaining_data > 0`.
- **If Shaman chooses `noq` instead of `quinn`:** `h3-quinn` depends directly on `quinn 0.11`. Because `h3::quic` has a small, clean 6-trait surface (`Connection`, `OpenStreams`, `SendStream`, `SendStreamUnframed`, `RecvStream`, `BidiStream`, `Is0rtt` — `h3/src/quic.rs:135-261`), implementing an in-tree `h3-noq` adapter mirrors `h3-quinn/src/lib.rs` (~550 LOC) with straightforward mechanical porting (note `h3`'s `i-implement-a-third-party-backend-and-opt-into-breaking-changes` feature flag).

*Primary sources:* [`hyperium/h3` Cargo.toml & `h3/src/quic.rs`](https://github.com/hyperium/h3/blob/master/h3/src/quic.rs), [`h3-quinn/src/lib.rs`](https://github.com/hyperium/h3/blob/master/h3-quinn/src/lib.rs), [`hyperium/h3` issues #360, #365, #379, #386, #390](https://github.com/hyperium/h3/issues), [`Le-Maz/iroh-h3`](https://github.com/Le-Maz/iroh-h3).

### 2.2 Shaman Workload Fit: `http` + `bytes`, Long-Lived SSE, Cancellation, Flow Control, Keepalives, and `axum` / `tower::Service`

1. **Client side (`shaman-client` & `shaman-pairing`):**
   - `shaman-client::Transport::send` takes `http::Request<Bytes>` and returns `http::Response<UnsyncBoxBody<Bytes, BodyError>>` (`crates/shaman-client/src/transport.rs:24-38`).
   - `h3::client::SendRequest::send_request(req_without_body)` accepts `http::Request<()>` and yields `RequestStream<BidiStream<Bytes>, Bytes>`. For non-empty request bodies, `send_data(bytes)` + `finish().await` completes the request half; `recv_response().await` yields `http::Response<()>` with `Version::HTTP_3`.
   - **SSE streaming (`/v1/events`, `OFFERED_RELAYS_PATH`):** Wrapping the receive half (`RequestStream<RecvStream, Bytes>`) in an `http_body::Body` impl (`poll_frame` → `poll_recv_data`) plugs directly into `AnswerBody` and `eventsource-stream` with zero changes to `shaman-client` readers! Each SSE stream gets its own independent QUIC bidirectional stream — a lost UDP packet on a bulk transcript/image response **never** stalls `/v1/events` or `OFFERED_RELAYS_PATH`.
   - **CRITICAL cancellation/drop trap (verified in source):**
     - `h3::client::RequestStream` (`h3/src/client/stream.rs`) has **no `Drop` impl** sending `H3_REQUEST_CANCELLED` (`0x010c`). In fact, line 274 carries a `TODO` quoting RFC 9114 §4.1.1 on abrupt stream cancellation!
     - When `h3`'s `RequestStream` is dropped unread, `quinn::RecvStream::drop` (`quinn/src/recv_stream.rs:553-578`) calls `stop(0u32.into())` — sending QUIC error code `0`, which is **not** `H3_REQUEST_CANCELLED` (`0x010c`). Meanwhile `quinn::SendStream::drop` (`quinn/src/send_stream.rs:396-412`) calls `finish()` (graceful FIN) rather than `reset()`.
     - **Required mitigation:** Shaman's HTTP/3 `AnswerBody` wrapper **must** implement `Drop` to call `stream.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED)` whenever dropped before EOF (`!self.eof`), and `stream.stop_stream(Code::H3_REQUEST_CANCELLED)` if the send side was aborted early. This guarantees prompt server-side cleanup of `/v1/events` and `OFFERED_RELAYS_PATH` subscribers on cancel/drop.
2. **Flow control & keepalives:**
   - Replace `hyper` HTTP/2's `STREAM_WINDOW` / `CONNECTION_WINDOW` / `STREAMS_AT_ONCE` with QUIC `TransportConfig::stream_receive_window`, `receive_window`, and `max_concurrent_bidi_streams` (plus reserving one extra bidi stream for `OFFERED_RELAYS_PATH`, mirroring `crates/shaman-pairing/src/client.rs:609-652`).
   - Unlike HTTP/2, HTTP/3 (RFC 9114) has **no** HTTP-layer `PING` frame. Liveness is handled natively by QUIC `TransportConfig::keep_alive_interval(Some(keepalive.interval))` (sends QUIC `PING` frames) paired with `TransportConfig::max_idle_timeout(Some(keepalive.timeout))` — cleanly replacing the custom `Liveness` wrapper (`crates/shaman-pairing/src/client.rs:951-988`) on QUIC connections while also keeping NAT pinholes open (set `keep_alive_interval` ≤ 15–20 s to stay below common 30 s NAT/firewall UDP timers).
3. **Server side (`src/serving.rs`, `axum 0.8` / `tower::Service`):**
   - `h3::server::Connection::accept()` yields `RequestResolver`; spawning a task per accepted request that calls `resolver.resolve_request().await` returns `(http::Request<()>, h3::server::RequestStream<BidiStream<Bytes>, Bytes>)`.
   - Split the `RequestStream` into `(send_stream, recv_stream)`. Wrap `recv_stream` in an `http_body::Body` → `axum::body::Body::new(...)` to reconstruct `http::Request<axum::body::Body>`.
   - Attach `axum::Extension(ConnectInfo(ServingConnectionInfo { peer_key }))` (extracted from `quinn::Connection::peer_identity()`), plus `ArrivedFrom` (distinguishing direct LAN/NAT-punched QUIC from Relay-carried QUIC) — `ForwardedPeer` headers (`FORWARDED_PEER_HEADER`, `FORWARDED_AUTHOR_PROOF_HEADER`) pass through `http::HeaderMap` identically to HTTP/2.
   - Invoke `tower::ServiceExt::oneshot(app.clone(), req).await`, then write response headers via `send_stream.send_response(resp_head).await` and pump response body frames (`http_body::Body::frame`) into `send_stream.send_data(chunk).await` followed by `send_stream.finish().await`.
   - **SSE disconnect detection on the server:** For long-lived SSE responses (`axum::response::Sse`), `send_data` only learns the client sent `STOP_SENDING` on the next write unless the pump loop also races `tokio::select!` against `send_stream` stopped notification (on `quinn::SendStream::stopped()`). Checking `stopped()` ensures idle SSE streams drop their backend subscriptions immediately when a client cancels or closes.
   - **Peer revocation (`ConnectionRevocation`):** Today `src/serving.rs:3120-3311` wraps `TlsStream` in `RevocableTlsStream`. With QUIC, awaiting `connection_revocation.revoked()` in a `tokio::select!` alongside the `h3::server::Connection` loop and calling `quinn_conn.close(h3::error::Code::H3_NO_ERROR.value().into(), b"revoked")` immediately terminates the QUIC connection and every open SSE stream with a single `CONNECTION_CLOSE` frame.

*Primary sources:* [`h3/src/client/stream.rs`](https://github.com/hyperium/h3/blob/master/h3/src/client/stream.rs), [`h3/src/server/stream.rs`](https://github.com/hyperium/h3/blob/master/h3/src/server/stream.rs), [`h3-quinn/src/lib.rs`](https://github.com/hyperium/h3/blob/master/h3-quinn/src/lib.rs), [`quinn/src/recv_stream.rs:553-578`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/recv_stream.rs), [`quinn/src/send_stream.rs:396-412`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/send_stream.rs), [RFC 9114 §4.1.1 & §8.1](https://www.rfc-editor.org/rfc/rfc9114.html), `src/serving.rs:2122-2190,3120-3311`.

### 2.3 Binary Size and Dependency Footprint (`shaman-thin-client` `[profile.size]` on iOS)

`crates/shaman-thin-client/Cargo.toml` (compiled via `scripts/build-ios-core.sh` with `[profile.size]`: `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`) **already links**:
- `rustls 0.23.43`, `ring 0.17.14`, `libcrux-ml-kem`, `tokio 1.47.1`, `bytes 1.12.1`, `http 1.5.0`, `http-body-util`, `futures-util`, `hyper 1.11`, `socket2 0.6.5`, `tracing 0.1`.

Adding `quinn` (or `noq`) + `h3` with disciplined features (`default-features = false`, enabling only `runtime-tokio` + `rustls-ring`, omitting `aws-lc-rs`, `bloom`, `qlog`, `platform-verifier`, `tracing-log`, `futures-io`):
- **Zero new C/assembly libraries:** Everything added (`quinn-proto`/`noq-proto`, `quinn-udp`/`noq-udp`, `quinn`/`noq`, `h3`, `h3-quinn`/`h3-noq`, `rustc-hash`, `slab`, `lru-slab`, `tinyvec`, `fastrand`, `pin-project-lite`) is pure Rust; no `aws-lc-sys` or BoringSSL C compilation on iOS `aarch64-apple-ios`.
- **Feature trap to watch:** `noq-proto`'s `rustls` feature pulls `aes-gcm` (small pure-Rust crate, used for token encryption) and `noq` defaults include `bloom` (`fastbloom`) and `tracing-log`; disabling `default-features` avoids `fastbloom`, `qlog`, `aws-lc-rs`, and `rustls-platform-verifier` (though Shaman already links `rustls-platform-verifier`).
- **Expected iOS static-library delta:** Pure-Rust QUIC + HTTP/3 state machines under `opt-level = "s"` + fat LTO + Xcode `-dead_strip` typically add on the order of **~400–800 KB** to a stripped arm64 binary (whereas `tokio-quiche`/BoringSSL or full `iroh` with discovery/blobs adds multiple megabytes). Verify exact byte delta with `cargo bloat` / `size` on `aarch64-apple-ios` during implementation.

*Primary sources:* `Cargo.toml:296-300`, `crates/shaman-thin-client/Cargo.toml`, `scripts/build-ios-core.sh`, [`quinn/Cargo.toml`](https://github.com/quinn-rs/quinn/blob/main/quinn/Cargo.toml), [`noq-proto/Cargo.toml`](https://github.com/n0-computer/noq/blob/main/noq-proto/Cargo.toml), [`h3/Cargo.toml`](https://github.com/hyperium/h3/blob/master/h3/Cargo.toml).

---

## 3. Socket Muxing, UDP Address Reflection, and Simultaneous UDP Hole-Punching

### 3.1 `AsyncUdpSocket` Multiplexing and First-Byte Demuxing (RFC 7983 / RFC 9443)

Both `quinn` and `noq` abstract UDP I/O behind `AsyncUdpSocket` + `UdpSender` (`quinn/src/runtime/mod.rs:42-104`):
- `poll_recv(&mut self, cx, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta]) -> Poll<io::Result<usize>>` — called by the single `EndpointDriver` task.
- `create_sender(&self) -> Pin<Box<dyn UdpSender>>` — creates an independent per-task sender (`poll_send`) so each `ConnectionDriver` can hold its own write waker without overwriting others.
- `may_fragment(&self) -> bool` — controls whether DPLPMTUD (`allow_mtud = !socket.may_fragment()`) is enabled (`quinn/src/endpoint.rs:170`).
- `max_receive_segments(&self)` / `UdpSender::max_transmit_segments(&self)` — GRO/GSO batching hints.

**Multiplexing pattern (proven in `iroh`'s `Transports` in `iroh/src/socket/transports.rs`):**
A custom `ShamanUdpSocket` implements `AsyncUdpSocket` wrapping the OS `UdpSocket` (via `quinn-udp::UdpSocketState` / `noq-udp::UdpSocketState`) **and** optional virtual Relay datagram channels (see §4):
- On receive (`poll_recv`): read UDP batch from the OS socket, iterate over each segment (using `meta[i].stride` if GRO is active), inspect the first byte:
  - Non-QUIC packets (address-reflection responses, hole-punching ping/pong probes) are dispatched internally to Shaman's NAT-traversal actor and **not** passed to `quinn`/`noq`.
  - QUIC packets (and virtual Relay-carried QUIC packets mapped via synthetic/mapped `SocketAddr`s, as in `iroh/src/socket/mapped_addrs.rs`) are copied/placed into `bufs`/`meta` and handed to `EndpointDriver`.
- On send (`UdpSender::poll_send`): route packets addressed to a real IP:port out the OS UDP socket, and packets addressed to a Relay-mapped synthetic address into the Relay datagram channel.

**First-byte demuxing table (RFC 7983 §7 updated by RFC 9443 §3) & the `grease_quic_bit` hazard:**

| First-byte decimal range | Hex / Bits | Protocol (RFC 9443 §3) | Notes for Shaman |
|---|---|---|---|
| `0..=3` | `0x00..=0x03` (`000000xx`) | **STUN** (RFC 5389) | Also verify 4-byte STUN magic cookie `0x2112A442` at bytes 4..8. |
| `16..=19` | `0x10..=0x13` | ZRTP | Unused by Shaman. |
| `20..=63` | `0x14..=0x3F` | DTLS | Unused by Shaman — **clean space for custom Shaman hole-punch / reflection probes** (e.g. fixed magic prefix starting in `0x20..=0x3F`, e.g., `b"SHMN"` = `0x53` collides with QUIC Short Header! Instead start with `0x21` + magic bytes!). |
| `64..=79` | `0x40..=0x4F` (`0100xxxx`) | TURN ChannelData / **QUIC Short Header** | Disjoint in Shaman because Shaman runs no TURN ChannelData. |
| `64..=127` | `0x40..=0x7F` (`01xxxxxx`) | **QUIC Short Header (1-RTT)** | Guaranteed ONLY when QUIC Fixed Bit (`0x40`) is 1! |
| `128..=191` | `0x80..=0xBF` (`10xxxxxx`) | RTP/RTCP | Unused by Shaman (also safe for custom probes if Fixed Bit = 1). |
| `192..=255` | `0xC0..=0xFF` (`11xxxxxx`) | **QUIC Long Header** (Initial, 0-RTT, Handshake, Retry) | Guaranteed ONLY when QUIC Fixed Bit (`0x40`) is 1! |

> **CRITICAL HAZARD (`grease_quic_bit`):** In `quinn-proto/src/config/mod.rs:63`, `EndpointConfig::new()` sets **`grease_quic_bit: true` by default** (RFC 9287). When both peers advertise `grease_quic_bit`, `quinn-proto/src/connection/packet_builder.rs:127-129` XORs bit 6 (`FIXED_BIT = 0x40`) with 50% probability, turning half of all 1-RTT Short Headers (`01xxxxxx`) into `00xxxxxx` (`0x00..=0x3F`) — **directly colliding with STUN (`0x00..=0x03`) and any custom probe in `0x00..=0x3F`!** RFC 9443 §3 explicitly mandates disabling QUIC bit greasing when multiplexing QUIC on a shared UDP port. Shaman **must** call `endpoint_config.grease_quic_bit(false)` on every QUIC endpoint that shares a UDP socket with non-QUIC probes.

*Primary sources:* [RFC 7983 §7](https://www.rfc-editor.org/rfc/rfc7983.html), [RFC 9443 §3](https://www.rfc-editor.org/rfc/rfc9443.html), [RFC 9287](https://www.rfc-editor.org/rfc/rfc9287.html), [`quinn/src/runtime/mod.rs:42-104`](https://github.com/quinn-rs/quinn/blob/main/quinn/src/runtime/mod.rs), [`quinn-proto/src/config/mod.rs:63,132-135`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/config/mod.rs), [`quinn-proto/src/connection/packet_builder.rs:127-129`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/connection/packet_builder.rs), [`iroh/src/socket/transports.rs`](https://github.com/n0-computer/iroh/blob/main/iroh/src/socket/transports.rs).

### 3.2 Address Reflection Protocol Comparison: STUN vs. IETF QAD vs. Minimal Custom UDP Reflection

| Criterion | RFC 5389 STUN (Binding Request/Response) | IETF QAD (`draft-ietf-quic-address-discovery` `OBSERVED_ADDRESS`) | Minimal Custom UDP Reflection (e.g. Shaman probe) |
|---|---|---|---|
| **Standardization (2026)** | Final IETF RFC (2008); universal tooling | Active IETF QUIC WG draft (`draft-ietf-quic-address-discovery-01`, mid-2026); implemented in `noq` + `iroh-relay` | Proprietary to Shaman |
| **Latency / packets** | **1 RTT**, 20-byte request / 32–44-byte response, stateless on Relay | Requires a **QUIC handshake** to the Relay (1–2 RTTs initial, then 0 RTT continuous updates on existing Relay QUIC connection) | **1 RTT**, ~36-byte stateless request/response |
| **Privacy / encryption** | Unencrypted on wire (leaks reflexive address & STUN fingerprint to on-path observers); no built-in Relay auth | **Fully encrypted** inside QUIC TLS 1.3; authenticated by Relay TLS cert; resilient to packet loss | Optional lightweight MAC/cookie (from authenticated `/connect` control channel) prevents off-path spoofing & open-reflector abuse |
| **Relay deployment cost** | Relay listens on 1 UDP port (or 2 ports for symmetric-NAT check); stateless, trivial to scale & zero-trust | Relay must run a QUIC server (`noq::Endpoint`, as `iroh-relay/src/quic.rs` does with ALPN `/iroh-qad/0`) with valid TLS cert | Relay listens on 1 UDP port (or shares its Relay UDP port via RFC 9443 demux); completely stateless |
| **Works with `quinn` vs. `noq`** | Works with **both** `quinn` and `noq` (via `AsyncUdpSocket` demux, `grease_quic_bit(false)`) | Built into **`noq`** only; **not** in upstream `quinn` | Works with **both** `quinn` and `noq` (via `AsyncUdpSocket` demux, `grease_quic_bit(false)`) |
| **Amplification / reflector abuse risk** | Open STUN servers can be abused as minor (~1.6×) reflectors unless rate-limited | Zero amplification risk (QUIC 3× limit + TLS handshake) | Zero amplification if response ≤ request size (pad request to ≥48 B) and/or require HMAC token issued over authenticated `/connect` |
| **Symmetric-NAT detection** | Probe 2 Relay UDP ports (or 2 Relay IPs) from the same local socket and compare returned `XOR-MAPPED-ADDRESS` | Connect QAD to 2 Relay endpoints/ports (or observe address change across Relay vs. peer paths) | Probe 2 Relay UDP ports (or 2 Relay IPs) from the same local socket and compare returned `(ip, port)` |

**Key takeaway for #1071:**
- If Shaman chooses **`noq`** AND runs a QUIC listener on `shaman-relay`, **QAD (`OBSERVED_ADDRESS`)** is essentially free (encrypted, loss-tolerant, already implemented in `noq-proto/src/address_discovery.rs`, and avoids non-QUIC UDP demuxing for reflection!). Note that even `iroh-relay` runs a dedicated QAD QUIC server (`iroh-relay/src/quic.rs`, ALPN `/iroh-qad/0`, 0 streams, `send_observed_address_reports(true)`).
- If Shaman chooses **`quinn`** (or wants ultra-lightweight stateless reflection without terminating QUIC on the Relay for reflection alone), **RFC 5389 STUN** or a **padded, token-authenticated minimal UDP echo** on the Relay's UDP socket works in 1 RTT with ~50 LOC and zero per-client Relay state — provided `grease_quic_bit(false)` is set.

*Primary sources:* [RFC 5389 §6](https://www.rfc-editor.org/rfc/rfc5389.html), [`draft-ietf-quic-address-discovery`](https://datatracker.ietf.org/doc/draft-ietf-quic-address-discovery/), [`noq-proto/src/address_discovery.rs`](https://github.com/n0-computer/noq/blob/main/noq-proto/src/address_discovery.rs), [`iroh-relay/src/quic.rs`](https://github.com/n0-computer/iroh/blob/main/iroh-relay/src/quic.rs).

### 3.3 Proven NAT Traversal Mechanics (Tailscale MagicSock, Iroh, RFC 8445 ICE)

1. **Candidate Gathering (RFC 8445 §5.1.1, Tailscale MagicSock, Iroh):**
   - Gather three candidate classes from the **same** local UDP socket (so the NAT mapping opened by reflection matches the socket that punches and runs QUIC):
     1. **Host (local interface) candidates:** All routable non-loopback, non-link-local IPv4 and global/ULA IPv6 interface addresses (excluding IPv6 `fe80::/10` per #648 and IPv4 `169.254.0.0/16`).
     2. **Server-reflexive (public NAT) candidates:** Observed `(public_ip, public_port)` reported by `shaman-relay` (via QAD, STUN, or custom reflection).
     3. **Relayed fallback path:** Always available immediately via `shaman-relay` so connections start in **0 extra NAT-traversal wait time** and upgrade seamlessly to direct UDP once punched (Tailscale's "start on DERP, upgrade to direct" pattern; Iroh's Relay-first + background hole-punch pattern).
2. **Simultaneous UDP Hole-Punching & Signaling:**
   - Both peers already maintain an authenticated control relationship through `shaman-relay` (or an active Relay-carried Pairing connection!). Signaling candidate lists + a punch trigger (`CallMeMaybe` in Tailscale Disco / `iroh`, or `ADD_ADDRESS` + `REACH_OUT` frames in `noq`'s `n0_nat_traversal.rs`) over the Relay synchronizes both sides to emit outbound UDP probes to each other's candidates within the same ~100 ms window.
   - **Why both sides must send outbound probes:** Stateful firewalls and cone NATs drop unsolicited inbound packets until an outbound packet to that remote IP (address-restricted cone) or IP:port (port-restricted cone) creates a state entry. Simultaneous outbound probes from A→B and B→A open both pinholes (the first packet from whichever arrives earlier may be dropped; the retry succeeds through the newly opened pinhole).
   - **Retry budget:** `noq-proto/src/n0_nat_traversal.rs:31` uses `MAX_NAT_PROBE_ATTEMPTS = 9` with capped exponential backoff over ~4 seconds per round, stopping immediately once a probe succeeds or a new round begins.
   - **Probe authentication:** Never accept unauthenticated pings as proof of peer identity. Either: (a) punch using actual QUIC `Initial` / `PATH_CHALLENGE` packets (already cryptographically bound to the QUIC connection & TLS identity, as in `noq` QNT / Multipath QUIC), or (b) use authenticated ping/pong probes (like Tailscale Disco's NaCl-sealed ping/pong with a random 12-byte txid) bound to the Pairing's pinned public keys, then start/migrate QUIC once a pong returns.
3. **Hairpinning (NAT Loopback):**
   - When two Shaman machines sit behind the same NAT router and try to reach each other's public reflexive IP:port, many consumer and enterprise routers **lack NAT hairpinning** and silently drop the packets.
   - **Proven solution (Tailscale & RFC 8445):** Always include local interface (RFC 1918 / ULA / mDNS) candidates and probe them **simultaneously with (or with a head start over)** reflexive candidates. Two peers on the same LAN immediately match on their private LAN candidate without ever needing router hairpinning.
4. **Symmetric NAT ("Hard NAT") Detection & Birthday-Paradox / Port-Prediction Trade-offs:**
   - **Detection:** Send reflection probes from the same local UDP socket to **two different Relay endpoints** (different IPs, or different ports on one IP — `MappingVariesByDestIP` in `tailscale/wgengine/magicsock/magicsock.go:1095`). If the returned external port differs, the local NAT uses Endpoint-Dependent Mapping (Symmetric / "Hard" NAT). Note: a single Relay listening on **one** IP:port cannot distinguish symmetric NAT from cone NAT by reflection alone (though a Relay listening on **2 UDP ports** can detect port-dependent NATs, and two Relay IPs detect IP-dependent NATs per RFC 5780).
   - **Birthday-paradox probing (Tailscale's "Easy ↔ Hard" trick):** When one side is behind an Easy (cone) NAT and the other is behind a Hard (symmetric) NAT, Tailscale opens **256 temporary UDP sockets** on the Hard side toward the Easy side's known IP:port while the Easy side sprays random ports toward the Hard side's IP (`1 - (1 - 256/65536)^k` gives ~50% hit chance around ~180 probes, ~64% at 256 probes).
   - **Pros & cons for Shaman:**
     - *Pros:* Rescues direct P2P in Easy ↔ Hard NAT scenarios (common: home Wi-Fi desktop ↔ cellular CGNAT phone).
     - *Cons:* Fails completely for Hard ↔ Hard; burns 256 local UDP sockets + hundreds of packets in bursts (risks IDS/firewall rate-limit/bans on corporate networks and FD exhaustion on iOS); adds substantial state-machine complexity (must migrate QUIC onto whichever of the 256 sockets won!).
     - **Assessment:** **Defer birthday-paradox / port-prediction out of v1 NAT traversal.** Standard simultaneous hole-punching + IPv6 direct + LAN/mDNS covers the vast majority of consumer/office topologies, and Relay QUIC/WS handles Hard NATs cleanly with zero firewall-hostile packet sprays.
5. **OS Firewall & iOS Backgrounding Quirks:**
   - **Windows Defender Firewall:** Outbound UDP packets automatically allow return traffic from the matching remote IP:port (stateful UDP timeout typically 30–60 s). However, binding a listening UDP port on a server can trigger the Windows Firewall UAC prompt unless inbound traffic is initiated via outbound hole-punching or an installer firewall rule. Also beware `IPV6_V6ONLY = true` default on Windows IPv6 sockets.
   - **macOS (`pf` / Application Firewall):** Outbound hole-punching works without prompting; unsigned/ad-hoc builds listening for unsolicited inbound UDP trigger the macOS firewall prompt (signed/notarized Shaman builds avoid repeat prompts).
   - **iOS backgrounding & NECP:** iOS aggressively suspends backgrounded apps within ~30 s and reclaims/invalidates UDP sockets via NECP when the screen locks or interfaces change (Wi-Fi ↔ 5G). Stateful NAT mappings also expire in 15–60 s while suspended. Therefore, `shaman-thin-client` on iOS must expect dead sockets on every foreground wake and every `NWPathMonitor` path-change callback: rebind a fresh UDP socket via `Endpoint::rebind`, re-probe Relay reflection, and either migrate (if direct/Relay QUIC survives `PATH_CHALLENGE`) or reconnect seamlessly.

*Primary sources:* [RFC 8445 (ICE)](https://www.rfc-editor.org/rfc/rfc8445.html), [RFC 5780](https://www.rfc-editor.org/rfc/rfc5780.html), [Tailscale: *How NAT traversal works*](https://tailscale.com/blog/how-nat-traversal-works), [`tailscale/wgengine/magicsock/magicsock.go`](https://github.com/tailscale/tailscale/blob/main/wgengine/magicsock/magicsock.go), [`noq-proto/src/n0_nat_traversal.rs`](https://github.com/n0-computer/noq/blob/main/noq-proto/src/n0_nat_traversal.rs), [Apple `NWPathMonitor` documentation](https://developer.apple.com/documentation/network/nwpathmonitor).

---

## 4. End-to-End QUIC Packet Forwarding Through `shaman-relay` (ADR-0076 Depth 2)

### 4.1 Core Constraints

Per ADR-0045, ADR-0076, ADR-0090, and map #1064:
1. **Zero-trust end-to-end QUIC (ADR-0076 Depth 2):** The Relay forwards opaque inner QUIC packets between a Serving Server and a redeeming Server/thin Client without terminating inner TLS, so each inner HTTP/3 stream recovers from packet loss independently.
2. **ADR-0090 per-Account / fingerprint sharding:** A multi-process or edge-sharded Relay (e.g., Cloudflare Durable Objects, one shard per Account) must route every incoming connection or datagram directly to its Account's shard without cross-shard per-packet forwarding.
3. **TCP-only reverse proxy compatibility:** Self-hosted Relays behind nginx, Caddy, or corporate proxies exposing only TCP/443 (no UDP) must still work cleanly with automatic fallback.
4. **Inner QUIC `X25519MLKEM768` Initial MTU floor:** Every inner QUIC Initial datagram is **≥ 1,200 bytes** (RFC 9000 §14.1), and Shaman's `X25519MLKEM768` ClientHello emits **two** 1,200-byte padded Initial datagrams.

### 4.2 Exact MTU / Encapsulation Headroom Math (The Crucial Bottleneck)

Because QUIC forbids IP fragmentation (`DF=1`), an outer UDP carrier can only deliver an inner 1,200-byte QUIC Initial packet if `outer_udp_payload_mtu - encapsulation_overhead >= 1200`:

| Carrier architecture | Outer encapsulation overhead (per inner QUIC datagram) | Min outer UDP payload to carry 1,200 B inner Initial | Fits default `quinn` outer `initial_mtu = 1200`? | Fits IPv6 min MTU (1,280 B IP = **1,232 B** UDP)? | Fits Ethernet IPv6 (1,500 B IP = **1,452 B** UDP)? | Fits Ethernet IPv4 (1,500 B IP = **1,472 B** UDP)? |
|---|---|---|---|---|---|---|
| **A. Outer QUIC + RFC 9221 `DATAGRAM`** | ~13–21 B 1-RTT QUIC header (8 B DCID, 1–4 B PN) + 1–3 B `DATAGRAM` frame header + 4–8 B Relay join/peer tag + 16 B AEAD tag = **~34–48 B** | **1,234–1,248 B** | **NO** (`quinn` `max_datagram_size` at MTU 1200 is ~1,170 B — `quinn-proto/src/connection/datagrams.rs:79-91`!) | **NO** (1,234–1,248 > 1,232 B) | **Yes** (only **after** outer DPLPMTUD raises outer MTU ≥ 1,260 B!) | **Yes** (after outer DPLPMTUD) |
| **B. Outer HTTP/3 + RFC 9298 MASQUE (`CONNECT-UDP`, RFC 9297)** | Same as A + Quarter Stream ID varint (1–4 B) + Context ID varint (1 B) = **~38–54 B** | **1,238–1,254 B** | **NO** | **NO** | **Yes** (after outer DPLPMTUD) | **Yes** (after outer DPLPMTUD) |
| **C. Custom Authenticated UDP Encapsulation (no outer QUIC)** | 1 B version/type + 8–16 B Relay-issued opaque routing token (encodes encrypted `(shard_id, join_id)` + MAC) = **~9–17 B** (or +16 B per-packet MAC = ~25–33 B) | **1,209–1,217 B** (1,225–1,233 B w/ MAC) | N/A (raw UDP) | **YES** (at ≤ 32 B header, 1,200 + 17 = **1,217 B ≤ 1,232 B**!) | **Yes** (~235 B headroom) | **Yes** (~255 B headroom) |
| **D. WebSocket Binary Frames over TCP/TLS** (like `iroh-relay` & Tailscale DERP) | 2–14 B WS frame header + 1–33 B Relay peer/join prefix over TCP stream | **N/A — TCP segments transparently** | N/A | **YES (always)** | **YES (always)** | **YES (always)** |

**Key MTU conclusions (verified against `quinn-proto/src/connection/datagrams.rs:79-91` and Cloudflare's RFC 9298 MTU analysis):**
1. **Outer QUIC Datagrams (Option A) and MASQUE (Option B) CANNOT carry a 1,200-byte inner QUIC Initial packet until outer DPLPMTUD discovers a path MTU ≥ 1,260 B** (or outer `initial_mtu` is raised above 1,250, which risks black-holing on 1,280-byte IPv6 / VPN links!). On a genuine 1,280-byte IPv6 path, an outer QUIC `DATAGRAM` frame physically cannot hold a 1,200-byte inner QUIC packet without application-level fragmentation or falling back to a QUIC stream / WebSocket!
2. **Custom UDP encapsulation (Option C)** with a compact 17-byte header (`1 B` type in `0x20..=0x3F` + `16 B` Relay-issued AEAD-authenticated routing token) fits a 1,200-byte inner QUIC packet in **1,217 bytes** — safely inside even the **1,232-byte IPv6 minimum-MTU UDP floor**, AND avoids double encryption (inner QUIC is already encrypted with `X25519MLKEM768` + 256-bit AEAD; the Relay only needs authenticity/anti-spoofing of the routing token, not a second AEAD encryption over the payload!).
3. **WebSocket binary datagram forwarding (Option D)** — the exact mechanism used by both `iroh-relay` (`iroh-relay/src/protos/relay.rs`: `ClientToRelayDatagram` / `ClientToRelayDatagramBatch` over WebSocket, `MAX_PACKET_SIZE = 64 KiB`) and Tailscale DERP — has **zero MTU failure mode** even on 1,280-byte links or tunnels, at the cost of outer TCP head-of-line blocking when packets drop on the Relay leg.

### 4.3 Preserving ADR-0090 Sharding & TCP-Only Reverse Proxy Degradation

| Architecture | ADR-0090 Per-Account / Fingerprint Sharding | TCP-Only Reverse Proxy Degradation | Relay Server Complexity |
|---|---|---|---|
| **A. Outer QUIC + RFC 9221 `DATAGRAM`** | **Harder on Cloudflare DO; feasible on self-hosted sharded Relays.** A stateless L4 QUIC front proxy can route by **server-chosen Connection ID** (`draft-ietf-quic-load-balancers`, embedding shard ID in CID after initial HTTP/3 `/connect` carrying `Shaman-Server-Fingerprint`). However, Cloudflare Durable Objects do **not** expose raw RFC 9221 QUIC Datagrams directly to DO workers today (H3 terminates at Cloudflare's edge). | Requires UDP/443 open on the Relay (or an H3/UDP-capable L4 proxy); degrades cleanly to WebSocket `/connect` when UDP is blocked or unadvertised. | High (Relay must run QUIC + handle outer DPLPMTUD + fallback to stream/WS when `max_datagram_size < 1200`). |
| **B. Outer HTTP/3 + RFC 9298 MASQUE (`CONNECT-UDP`)** | Same edge/DO caveat as A; plus MASQUE's `CONNECT-UDP` URI template targets arbitrary `host:port`, which is an awkward impedance mismatch for Shaman's identity-key-addressed, same-Account-only join model (ADR-0046). | Same as A; adds `h3-datagram` + RFC 9297/9298 complexity for zero benefit over A. | Highest (full H3 + MASQUE proxy semantics + same MTU cliff as A). |
| **C. Custom Authenticated UDP Encapsulation (paired with existing HTTPS/WS `/connect` control plane)** | **Clean on self-hosted sharded Relays!** Control plane stays on `/connect` with `Shaman-Server-Fingerprint` (ADR-0090). When the Account's shard creates a UDP datagram join, it mints a short opaque `16 B` routing token containing encrypted `(shard_id, join_id, direction, expiry)` (or routes by `shard_id` prefix + HMAC). Any stateless UDP ingress routes the packet directly to the owning shard in O(1) with zero directory lookup per packet! *(Cloudflare DO still lacks raw UDP ingress, so DO deployments simply omit UDP advertisement and use Option D.)* | **Trivial & automatic:** Relay advertises its optional UDP datagram/reflection endpoint in `Challenge` (or a capability message once negotiated); if absent (behind a TCP-only proxy or Cloudflare DO) or if UDP probe times out, client transparently falls back to Option D (WS datagrams) or legacy HTTP/2-over-WS. | Low–Medium (stateless UDP forwarder + token verification, ~300 LOC; shares the exact same UDP port as reflection via first-byte demux!). |
| **D. Inner QUIC Datagrams over `/connect` WebSocket Binary Frames** | **100% native ADR-0090 compatibility** — uses the exact existing `/connect` WebSocket with `Shaman-Server-Fingerprint`, works on single-process `shaman-relay`, multi-process sharded Relays, AND Cloudflare Durable Objects unchanged. | **Works everywhere** (nginx, Caddy, Cloudflare, corporate HTTPS proxies, UDP-blocked Wi-Fi). | Lowest (reuses existing `shaman-relay` WS join framing; only needs length-prefixed datagram framing or 1-datagram-per-WS-Binary-frame). |

**Note on inner QUIC over WebSocket (TCP) vs. legacy HTTP/2 over WebSocket (TCP):**
- Carrying inner QUIC datagrams over a Relay WebSocket (Option D, as `iroh-relay` and Tailscale DERP do) does **not** eliminate outer TCP head-of-line blocking *while on the Relay*, **but** it delivers two huge architectural wins over keeping Relay on separate TCP/HTTP/2:
  1. **One uniform end-to-end transport & seamless NAT-traversal upgrade:** The client establishes a single end-to-end QUIC connection immediately over the Relay WebSocket (0 ms wait for NAT punching) and migrates/promotes that exact QUIC connection to a direct UDP hole-punched path (`noq` Multipath QUIC or `quinn` migration) without dropping SSE streams or repeating the `X25519MLKEM768` + hardware `IdentitySigner` handshake!
  2. **Clean progressive enhancement to Option C (or A):** Adding an optional Relay UDP datagram fast-path later simply swaps the outer carrier feeding the exact same `AsyncUdpSocket` virtual Relay transport — unlocking true ADR-0076 depth-2 stream-independent loss recovery on Relay legs wherever UDP is open, while keeping WebSocket (Option D) permanently for TCP-only reverse proxies and UDP-blocked networks, and keeping legacy HTTP/2-over-mTLS permanently for pre-QUIC peers down to `PROTOCOL_FLOOR` (ADR-0078).

*Primary sources:* [RFC 9221 (QUIC Datagrams)](https://www.rfc-editor.org/rfc/rfc9221.html), [RFC 9297 (HTTP Datagrams)](https://www.rfc-editor.org/rfc/rfc9297.html), [RFC 9298 (MASQUE `CONNECT-UDP`)](https://www.rfc-editor.org/rfc/rfc9298.html), [`draft-ietf-quic-load-balancers`](https://datatracker.ietf.org/doc/draft-ietf-quic-load-balancers/), [Cloudflare: *MTU and MASQUE*](https://blog.cloudflare.com/), [`quinn-proto/src/connection/datagrams.rs:70-95`](https://github.com/quinn-rs/quinn/blob/main/quinn-proto/src/connection/datagrams.rs), [`iroh-relay/src/protos/relay.rs`](https://github.com/n0-computer/iroh/blob/main/iroh-relay/src/protos/relay.rs), `docs/adr/0076-release-the-relay-on-websocket-alone-and-leave-quic-to-be-added-beside-it.md`, `docs/adr/0090-have-a-server-name-its-keys-fingerprint-as-it-opens-a-connection-to-a-relay.md`, `crates/shaman-relay-protocol/src/lib.rs`, `crates/shaman-relay/src/connection.rs`.

---

## 5. Summary of Hard Technical Facts for Downstream Decision Tickets

- **For [#1070](https://github.com/jake-tucker/shaman/issues/1070) (QUIC & HTTP/3 transport architecture, crypto integration, dual-stack fallback):**
  - Use `QuicClientConfig::with_initial` / `QuicServerConfig::with_initial` with `ring::cipher_suite::TLS13_AES_128_GCM_SHA256` to preserve `shaman_tls::tls13_provider()`'s 256-bit AEAD policy.
  - Keep `min_mtu = initial_mtu = 1200` with DPLPMTUD enabled so Shaman's ~1,450 B `X25519MLKEM768` ClientHello splits cleanly across 2 padded Initial packets (yielding a 7,200 B amplification budget and zero sub-1500 MTU black-holing).
  - Keep `enable_early_data = false` / `max_early_data_size = 0`; pass `SERVING_IDENTITY_NAME` with `enable_sni = false`; wrap `h3` `AnswerBody` with an explicit `Drop` calling `stop_sending(Code::H3_REQUEST_CANCELLED)`.
  - Decide between **`quinn` + `h3-quinn`** (official `h3` adapter, single-path migration only, separate UDP reflection/punching) vs. **`noq` + ~500-LOC `h3-noq` shim** (built-in Multipath QUIC, QAD `OBSERVED_ADDRESS`, and QNT hole-punching, enabling seamless zero-drop Relay→direct upgrade on one QUIC connection), and track `hyperium/h3 0.1.0` fixes (#360, #379, #386) vs. lightweight HTTP-over-QUIC framing.
- **For [#1071](https://github.com/jake-tucker/shaman/issues/1071) (NAT traversal protocol, signaling, and Relay QUIC/UDP design):**
  - Always set `EndpointConfig::grease_quic_bit(false)` whenever non-QUIC UDP probes share a QUIC socket (RFC 9443 §3).
  - Use simultaneous hole-punching over Relay-signaled candidates (LAN/host + reflexive) and defer Tailscale-style 256-socket birthday-paradox spraying out of v1.
  - Avoid outer MASQUE (`CONNECT-UDP`); prefer **WebSocket-framed inner QUIC datagrams** as the universal baseline (zero MTU cliff, 100% ADR-0090 / Durable Objects / TCP-proxy compatible) paired with an **optional lightweight authenticated UDP datagram carrier** (~17 B header, fits 1,200 B inner QUIC Initial inside 1,232 B IPv6 minimum MTU, shard-routable via opaque token) — or outer QUIC Datagrams only when outer DPLPMTUD confirms `max_datagram_size >= 1200` with automatic fallback to WS.
