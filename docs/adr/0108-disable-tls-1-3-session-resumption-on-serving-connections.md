# Disable TLS 1.3 session resumption on Serving connections

_Amends ADR-0017's mutual-key TLS Serving listeners so pinned-key verification runs unconditionally on every handshake (#661)._

`rustls` enables TLS 1.3 session tickets and session resumption by default on `ServerConfig`. On a resumed TLS 1.3 handshake, `PinnedPeers::verify_client_cert` does not run, allowing a withdrawn Peer (removed from `peers.json` with no revocation tombstone) or a spent Invite client certificate to complete the TLS handshake (#661) and reach HTTP middleware before rejection. `rustls 0.23.43` keeps `ServerSessionValue` `pub(crate)` and exposes no peer-certificate or public-key fingerprint metadata to `StoresServerSessions::put`, so targeted per-key ticket eviction is not supported by the public API.

We decided to disable TLS 1.3 session resumption completely on every Serving TLS configuration:

- **Disable resumption on both direct and Relay-carried Serving TLS configs.** In `src/serving.rs`, configure **both** `ServingTls::listener` and `ServingTls::carried` with:
  - `tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {})`
  - `tls.send_tls13_tickets = 0`
- **Preserve `revoked-peers.json` tombstones for clean HTTP `401` feedback.** Peers removed by the Serving user remain in `revoked-peers.json` so `PinnedPeers` still lets them complete TLS only to receive HTTP `401 Unauthorized` (telling the redeeming side its Pairing was revoked rather than failing with an opaque `UnknownIssuer` TLS alert), whereas a withdrawn Peer fails at `PinnedPeers::verify_client_cert` on every handshake, by its identity certificate and by that of the Invite it spent alike.
- **Refuse a spent Invite's token to the key that spent it, and to no other.** The Invite ledger remembers which key spent a token. While that key is enrolled it is let in as a Peer; once it withdraws, the token no longer lets it in. Another key presenting the same token still completes TLS, because the pairing ceremony must stay able to tell a machine that its Invite is spent (ADR-0078), which a refused handshake could not. That answer is all it gets: it enrolls nothing, and every other route refuses it.
- **Pair with atomic bulk Peer removal while keeping `serving.enabled = false` non-destructive.** Emergency `DELETE /v1/pairing/peers` atomically removes all enrolled Peers, writes revocation tombstones, cuts all live Peer connections, broadcasts `gone_peers` to stop and cascade-delete ADR-0095 peer-owned remote Subagents, and discards any standing Invite while leaving `serving.enabled` intact. Turning `serving.enabled` off remains reversible and non-destructive: it stops the listener and Relay carrying, cuts active connections, and discards standing Invites while keeping `peers.json` and existing peer-owned Subagents intact.

## Considered Options

- **Evict stored TLS session tickets per withdrawn or removed Peer key.** Rejected: `rustls 0.23.43` exposes no peer-key or certificate identity in `StoresServerSessions`, making per-key eviction impossible through the public API.
- **Clear the entire server session cache whenever a Peer is withdrawn or removed.** Rejected: leaves spent single-use Invite certificates resumable unless also cleared on every enrollment, adds stateful cache-invalidation plumbing across both direct and Relay-carried TLS configs, and saves little on long-lived connections.
- **Leave TLS resumption enabled and rely solely on HTTP-layer `enrolled_peer` `401` checks.** Rejected: allows a withdrawn key to finish a TLS handshake, by its own certificate or its spent Invite's, and allocate HTTP/2 session state (#661), weakening defense-in-depth at the mTLS perimeter.

## Consequences

- `PinnedPeers::verify_client_cert` runs unconditionally on every direct and Relay-carried TLS handshake with zero stateful ticket storage on the Serving Server.
- Every new TLS connection performs a full mutual-key handshake signing operation on the Peer's identity key (single-digit milliseconds on macOS/iOS Secure Enclave per ADR-0081/0097; ~70–120 ms on discrete Windows/Linux TPM 2.0 per ADR-0096/0097). Because Shaman multiplexes Peer traffic over long-lived HTTP/2 connections per `Way`, this cost is paid only on initial connect or network reconnect rather than per request.
- Adversarial ticket-caching `rustls` client tests against both `ServingTls::listener` and `ServingTls::carried` verify zero issued TLS 1.3 tickets and immediate handshake failure once a Peer withdraws, for its identity certificate and its spent Invite's alike, while preserving HTTP `401` tombstones for removed Peers.
