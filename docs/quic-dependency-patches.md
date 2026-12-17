# Maintained QUIC dependency patches

Shaman carries three narrow, pinned local patches under [`patches/`](../patches/) to support Phase 2 direct HTTP/3 over `noq` without weakening Shaman's post-quantum mutual TLS 1.3 policy, stalling established traffic during signing, or exceeding QUIC's 3× pre-validation send budget (ADRs 0108, 0115–0118, 0121; #1168, #1181, #1182, #1183).

Upstream fixes are used whenever available. **No upstream pull requests are opened as part of this work**; Shaman maintains these patches, including security updates and regression coverage, until suitable upstream releases meet the retirement conditions below.

## Isolation, CI, and Rune pin rules

- `crates/shaman-quic` is an **isolated standalone Cargo workspace** with its own `crates/shaman-quic/Cargo.lock` and `[patch.crates-io]`, listed in the root `Cargo.toml`'s `[workspace].exclude` alongside `patches/rustls`, `patches/noq-proto`, and `patches/noq`.
- Root `Cargo.toml`'s `[patch.crates-io]` contains Rune's pinned entries alone, and root `Cargo.lock` is untouched. Every shipping binary (`shaman`, `shaman-relay`, `shaman-thin-client`, `shaman-desktop`) continues to link crates.io `rustls 0.23.49` with zero QUIC crates until direct HTTP/3 integration.
- Cross-platform CI (`.github/workflows/build.yml`) explicitly runs `cargo fmt`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo nextest run --locked --tests`, and an explicit `--no-tests=fail` dependency-regression gate (`stock_failures_and_validation`, `security_and_facts`, `strategy_suite_matrix`, `suspended_signing_and_admission`, and `pre_validation_budget_and_loss`) on `crates/shaman-quic/Cargo.toml` across Linux (`x86_64` & `aarch64`), macOS (`aarch64`), and Windows (`x86_64` & `aarch64`).
- When direct HTTP/3 integration promotes these patches into the root workspace and shipping binaries in a later Phase 2 slice, update `.github/workflows/desktop.yml`, `.github/workflows/ios.yml`, `.github/workflows/relay-build.yml`, `scripts/relay-changed.sh`, and the root `[patch.crates-io]` / Rune pin documentation together in that integration change.

## Inventory

| Local crate | Upstream crate & version | Upstream repository | Pinned upstream commit SHA | Owner / maintainer |
| --- | --- | --- | --- | --- |
| `patches/rustls` | `rustls` `0.23.49` | `https://github.com/rustls/rustls` (`rustls/`) | `b2228364e2f5165f81be82d9d1e8f871a22cf190` | Shaman maintainers (`jake-tucker`) |
| `patches/noq-proto` | `noq-proto` `1.7.0` | `https://github.com/n0-computer/noq` (`noq-proto/`) | `192aa482b8f4cdbf39f97b757cebb6b4a787f023` | Shaman maintainers (`jake-tucker`) |
| `patches/noq` | `noq` `1.7.0` | `https://github.com/n0-computer/noq` (`noq/`) | `192aa482b8f4cdbf39f97b757cebb6b4a787f023` | Shaman maintainers (`jake-tucker`) |

---

## 1. `patches/rustls` (`rustls` 0.23.49)

### Source and pinned revision

- Upstream crate: `rustls` `0.23.49` (crates.io release tarball)
- Upstream repository: `https://github.com/rustls/rustls`, subdirectory `rustls`
- Upstream commit: `b2228364e2f5165f81be82d9d1e8f871a22cf190` (recorded in `patches/rustls/.cargo_vcs_info.json`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

1. **Separate QUIC Initial protection (#1181):** Shaman's pairing and relay TLS providers (`shaman-tls`) offer only 256-bit TLS 1.3 AEAD suites (`TLS13_AES_256_GCM_SHA384` and `TLS13_CHACHA20_POLY1305_SHA256`) and omit `TLS13_AES_128_GCM_SHA256` from `CryptoProvider::cipher_suites` so AES-128 is never offered or negotiated for traffic. In stock `rustls 0.23.49`, `ClientConfig::check_quic()`, `ServerConfig::quic_initial_suite()`, `quic::ClientConnection::new()`, and `quic::ServerConnection::new()` all call `CryptoProvider::quic_initial()`, which rejects any provider whose negotiated `cipher_suites` list omits `TLS13_AES_128_GCM_SHA256`.
2. **Non-blocking TLS 1.3 signing suspension (#1182):** In stock `rustls 0.23.49`, `rustls::sign::Signer::sign(&self, message: &[u8])` is strictly synchronous. Inside `noq`, a blocking server signature runs while `EndpointInner::state` or `ConnectionInner::state` is locked on the async runtime thread, stalling established connections, ACKs, timers, cancellation, and unrelated sockets on the same endpoint and runtime. Allowing TLS 1.3 `CertificateVerify` on both server and client to suspend in an explicit handshake state (`AwaitServerSignature` / `AwaitClientSignature`) and resume via `quic::Connection::poll_signing` lets `shaman-identity`'s `ScheduledSigner` execute hardware, hybrid, and software jobs off the runtime without holding any shared lock.

### Exact narrow diff

Only existing synchronous APIs remain intact so stock configuration and synchronous-blocking regressions remain reproducible in tests:

1. `patches/rustls/src/crypto/mod.rs`:
   - Added `CryptoProvider::has_quic_cipher_suite(&self) -> bool` and `CryptoProvider::validate_quic_initial_suite(initial: quic::Suite) -> Result<quic::Suite, Error>`.
2. `patches/rustls/src/client/client_conn.rs` and `patches/rustls/src/server/server_conn.rs`:
   - Added `ClientConfig::check_quic_with_initial` and `ServerConfig::check_quic_with_initial` validating TLS 1.3, >= 1 negotiated QUIC cipher suite, `max_fragment_size`, `max_early_data_size`, and `initial` without requiring AES-128 in `cipher_suites`.
3. `patches/rustls/src/crypto/signer.rs` and `patches/rustls/src/lib.rs`:
   - Added `PendingSign`, `SignOperation`, and defaulted `Signer::start_sign(&self, message: &[u8]) -> SignOperation`, re-exported under `rustls::sign`.
4. `patches/rustls/src/common_state.rs` and `patches/rustls/src/conn.rs`:
   - Added `PollSigningOutcome<Data>`, defaulted `State::poll_signing` and `State::is_awaiting_signing`, `HandshakeFlight::{from_parts, into_body}`, and `ConnectionCore::{is_awaiting_signing, poll_signing, cancel_signing}`.
5. `patches/rustls/src/server/tls13.rs` and `patches/rustls/src/client/tls13.rs`:
   - Added `AwaitServerSignature` and `AwaitClientSignature` states suspended when `Signer::start_sign` returns `SignOperation::Pending`, resuming `CertificateVerify`, `Finished`, and traffic-key derivation in `poll_signing` (and sending fatal `AlertDescription::InternalError` on signing failure in QUIC).
6. `patches/rustls/src/quic.rs`:
   - Added `ClientConnection::new_with_initial`, `ClientConnection::new_with_alpn_and_initial`, `ServerConnection::new_with_initial`, and `quic::Connection::{is_awaiting_signing, poll_signing, cancel_signing}` (and matching methods on `quic::ConnectionCommon`).
   - Updated `ConnectionCommon::read_hs` to reject any non-empty or trailing partial `CRYPTO` bytes while suspended in `is_awaiting_signing()` with fatal `AlertDescription::UnexpectedMessage` (dropping/cancelling the pending signer immediately) and to keep `common_state.aligned_handshake` synchronized with `hs_deframer.is_aligned()`.

### Regression coverage

Covered in `crates/shaman-quic/tests/`:

- `stock_failures_and_validation::reproduces_stock_client_quic_configuration_failures`
- `stock_failures_and_validation::reproduces_stock_server_quic_configuration_failures`
- `stock_failures_and_validation::fallible_validation_rejects_every_policy_violation_without_panicking`
- `stock_failures_and_validation::standard_provider_omits_aes128_and_single_suite_providers_stay_256bit_only`
- `security_and_facts::rejects_aes128_classical_kx_h2_alpn_downgrades_and_server_leaf_token`
- `strategy_suite_matrix::all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets`
- `suspended_signing_and_admission::dependency_regression_sync_callback_stalls_endpoint_while_suspended_signing_advances`
- `suspended_signing_and_admission::client_side_suspended_signing_preserves_established_streams_timers_and_cancellation`
- `suspended_signing_and_admission::queue_expiry_carried_deadline_late_disposal_and_full_permit_recovery`
- `suspended_signing_and_admission::rejects_partial_and_complete_crypto_while_suspended_in_server_and_client_signing`
- `suspended_signing_and_admission::pre_expired_carried_deadline_at_start_sign_returns_timed_out_and_recovers_permits`

### Conditions for retiring this patch

Retire `patches/rustls` and remove the `rustls` line from `crates/shaman-quic/Cargo.toml`'s `[patch.crates-io]` once a released upstream `rustls` version:

1. Allows validating and constructing both `rustls::quic::ClientConnection` and `rustls::quic::ServerConnection` with a caller-supplied RFC 9001 Section 5.2 Initial `quic::Suite` without including `TLS13_AES_128_GCM_SHA256` in `CryptoProvider::cipher_suites`;
2. Validates `max_fragment_size` and `max_early_data_size` fallibly on both sides;
3. Supports non-blocking suspension, wakeup polling, and cancellation of TLS 1.3 `CertificateVerify` signing on both client and server QUIC connections without blocking the caller or holding locks; and
4. Passes all `shaman-tls`, `shaman-pairing`, `shaman-quic`, and workspace tests without enabling AES-128 for negotiated traffic.

---

## 2. `patches/noq-proto` (`noq-proto` 1.7.0)

### Source and pinned revision

- Upstream crate: `noq-proto` `1.7.0` (crates.io release tarball)
- Upstream repository: `https://github.com/n0-computer/noq`, subdirectory `noq-proto`
- Upstream commit: `192aa482b8f4cdbf39f97b757cebb6b4a787f023` (recorded in `patches/noq-proto/.cargo_vcs_info.json`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

1. **Exact QUIC encryption-level forwarding (#1181):** In stock `noq-proto 1.7.0`, `crypto::Session::read_handshake(&mut self, buf: &[u8])` does not receive the incoming QUIC packet number space (`SpaceId`), forcing `rustls` adapters to call the deprecated space-unaware `rustls::quic::Connection::read_hs` instead of `read_hs_in_space`.
2. **External multipath packet-key nonce derivation (#1181):** External `crypto::PacketKey` implementations receive `path_id: PathId`, but `PathId::as_u32` was `pub(crate)`.
3. **Async handshake polling and close-time cancellation (#1182):** Stock `noq-proto::crypto::Session` has no `poll_handshake` or `cancel_handshake` hook, so a QUIC connection cannot resume suspended TLS 1.3 signing upon wakeup, emit `CONNECTION_CLOSE` on async signing failure, or cancel queued signing jobs immediately when closed.
4. **Full pre-validation 3× send budget enforcement and PQ loss recovery (#1183):**
   - Stock `noq-proto 1.7.0` checks `anti_amplification_blocked(transmit.len() + 1)` and allows a full MTU datagram if even 1 byte remains, overspending the 7,200-byte ceiling after two 1,200-byte arrivals (emitting 7,248 bytes in the live-h3 lab).
   - Stock `Endpoint::accept` decrypts the first Initial packet in place (stripping the 16-byte AEAD tag) before `Connection::handle_first_packet` computes `total_recvd`, undercounting a 1,200-byte first Initial as 1,184 bytes; it also omits inserting Initial PN 0 into `dedup`, allowing replayed Initial #1 packets to mint additional credit.
   - Stock `Connection::handle_event` and `handle_coalesced` credit `total_recvd` unconditionally—even for unauthenticated, duplicate, malformed coalesced-tail, or mismatched-remote packets—and `send_off_path_path_response` / `send_prev_path_challenge` pad to 1,200 bytes without checking unvalidated budgets.
   - Stock `pto_time_and_space` and `was_anti_amplification_blocked` test a 1-byte threshold instead of the actual minimum datagram size, and when a multi-packet post-quantum `ServerHello` loses Initial PN 0 while PN 1 is ACKed, `loss_time` shrinks `cwnd` below the in-flight ML-DSA-87 Handshake packets, starving the lost Initial retransmission because `Initial` has no remaining in-flight packets for PTO.
   - Stock `Connection` offers no way to release pre-validation send reservations when a `Transmit` fails before leaving the local sender.

### Exact narrow diff

Only nine files are modified (`crypto.rs`, `crypto/rustls.rs`, `endpoint.rs`, `lib.rs`, `connection/mod.rs`, `connection/paths.rs`, `connection/packet_builder.rs`, `connection/transmit_buf.rs`, `tests/util.rs`):

1. `patches/noq-proto/src/crypto.rs`:
   - Added `pub enum EncryptionLevel { Initial, Handshake, ApplicationData }`.
   - Added defaulted `Session::read_handshake_in_space`, `Session::poll_handshake`, and `Session::cancel_handshake`.
2. `patches/noq-proto/src/crypto/rustls.rs`:
   - Implemented `TlsSession::read_handshake_in_space` forwarding to `read_hs_in_space`.
   - Kept stock `QuicClientConfig` / `QuicServerConfig` constructors untouched so tests reproduce both stock configuration failures directly.
3. `patches/noq-proto/src/endpoint.rs` and `patches/noq-proto/src/tests/util.rs`:
   - Captured `Incoming::first_packet_len` before AEAD decryption strips the tag and forwarded it to `Connection::handle_first_packet`.
   - Initialized `Transmit::pre_validation_reservation` to `None` on endpoint-generated and split-test transmits that do not debit any `PathData`.
4. `patches/noq-proto/src/connection/paths.rs`:
   - Changed `PathId::as_u32` visibility from `pub(crate)` to `pub const fn as_u32(self) -> u32`.
   - Added `pub struct PreValidationBudget`, `PathData::anti_amplification_remaining`, `PathData::release_sent`, and `PathData::pre_validation_budget`.
   - Tracked authenticated `recvd_bytes` on `PathResponse` (crediting each packet number at most once) so off-path `PATH_RESPONSE` respects 3× anti-amplification for unvalidated remotes.
5. `patches/noq-proto/src/connection/transmit_buf.rs` and `patches/noq-proto/src/connection/packet_builder.rs`:
   - Added `TransmitBuf::datagram_capacity()`.
   - Updated `PacketBuilder::finish_and_track` so `PadDatagram::ToSegmentSize` clamps to `datagram_capacity` and `PadDatagram::ToMinMtu` omits 1,200-byte padding when anti-amplification caps a non-Initial datagram (e.g. `PATH_CHALLENGE` / `PATH_RESPONSE` per RFC 9000 §8.2.1–8.2.2) below 1,200 bytes.
6. `patches/noq-proto/src/connection/mod.rs` and `patches/noq-proto/src/lib.rs`:
   - Updated `Connection::read_crypto` to map `SpaceId` to `crypto::EncryptionLevel` and invoke `read_handshake_in_space`.
   - Added `Connection::poll_crypto(&mut self, now: Instant, cx: &mut core::task::Context<'_>) -> bool` driving `poll_handshake`, `write_crypto`, `complete_handshake`, and `fail_handshake_transport`, and invoked `cancel_handshake()` in `Connection::close_common`.
   - Replaced the 1-byte `anti_amplification_blocked(transmit.len() + 1)` check in `poll_transmit_path_space` with exact full-datagram reservation and clamping against `anti_amplification_remaining(path_id, transmit.len())` (enforcing `MIN_INITIAL_SIZE` for ack-eliciting server Initials and smaller minimum packet bounds for Handshake/1-RTT/Close packets so smaller eligible counts make progress without deadlock), plus GSO tail-padding and `CONNECTION_CLOSE` guards and a `debug_assert!` in `build_transmit`.
   - Enforced unvalidated server budgets in `send_off_path_path_response` (crediting each packet's `wire_len` at most once across multiple `PATH_CHALLENGE` frames in `process_payload`) and `send_prev_path_challenge`.
   - Updated `handle_first_packet` to record exact pre-decrypt `wire_len` and insert Initial PN 0 into `dedup`; updated `handle_event`, `handle_coalesced`, `handle_decode`, `handle_packet`, and `process_decrypted_packet` to credit `total_recvd` only for authenticated, non-duplicate, accepted (not discarded for mismatched `remote_cid` or rejected with a `TransportError`) active-path packets matching `path.network_path`.
   - Updated `pto_time_and_space` and `was_anti_amplification_blocked` to use real minimum datagram thresholds, and updated `on_loss_detection_timeout` so a Handshake PTO probe prioritizes pending `Initial` CRYPTO frames when Initial keys and anti-amplification budget allow.
   - Added `Transmit::pre_validation_reservation` (internal `Option<NonZeroU64>` tied to `(PathId, PathData::generation)`) and re-exported `PreValidationBudget`, `Connection::pre_validation_budget`, and `Connection::on_transmit_failed` so only transmits that actually debited a specific unvalidated `PathData` generation can release that reservation (idempotently, never over-releasing uncharged off-path transmits) and re-arm loss detection after failed sends.

### Regression coverage

Covered in `crates/shaman-quic/tests/`:

- `stock_failures_and_validation::read_hs_in_space_enforces_exact_encryption_levels_and_rejects_misaligned_splits`
- `stock_failures_and_validation::rejects_handshake_flight_in_initial_before_write_handshake_on_both_client_and_server`
- `stock_failures_and_validation::noq_proto_forwards_actual_encryption_levels_over_live_sockets`
- `stock_failures_and_validation::live_quic_v1_retry_completes_under_separate_initial_and_retry_protection`
- `security_and_facts::tampered_server_finished_aborts_before_client_identity_or_token_disclosure`
- `strategy_suite_matrix::all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets`
- All 10 tests in `suspended_signing_and_admission.rs`
- All 14 tests in `pre_validation_budget_and_loss.rs` (3×1,200 opening target with/without Retry, 7,248-byte regression / 7,200 & 10,800 caps, eligible inner byte counting excluding relay framing/login/echo/corrupt/duplicate/spoofed, discarded mismatched-SCID & rejected `TransportError` packets, multi-`PATH_CHALLENGE` single-packet off-path credit, smaller eligible counts and changed-address migration, Retry per-arrival screening before expensive work, individual flight loss + 24-seed loss/delay/reordering + deadlock recovery, failed-send reservation release including uncharged off-path non-release on same 4-tuple and idempotency, cancellation, and real UDP loopback)

### Conditions for retiring this patch

Retire `patches/noq-proto` and remove the `noq-proto` line from `crates/shaman-quic/Cargo.toml`'s `[patch.crates-io]` once a released upstream `noq-proto` version:

1. Passes the actual incoming QUIC encryption level (`SpaceId`) through `crypto::Session` and into `rustls::quic::Connection::read_hs_in_space`;
2. Exposes `PathId` as `u32` (or equivalent) for external `crypto::PacketKey` multipath implementations;
3. Drives asynchronous `crypto::Session` handshake wakeup/polling and close-time cancellation cleanly;
4. Enforces strict full-datagram 3× pre-validation send budgets per unvalidated path (counting only eligible inner bytes, supporting smaller eligible counts, coalescing, retransmits, off-path responses, failed-send reservation release, and deadlock-free PQ Initial loss recovery); and
5. Passes the full `shaman-quic` and Phase 2 regression suites.

---

## 3. `patches/noq` (`noq` 1.7.0)

### Source and pinned revision

- Upstream crate: `noq` `1.7.0` (crates.io release tarball)
- Upstream repository: `https://github.com/n0-computer/noq`, subdirectory `noq`
- Upstream commit: `192aa482b8f4cdbf39f97b757cebb6b4a787f023` (recorded in `patches/noq/.cargo_vcs_info.json`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

1. **Async crypto polling (#1182):** In stock `noq 1.7.0`, `ConnectionDriver::poll` drives `process_conn_events`, `drive_transmit`, `drive_timer`, `forward_endpoint_events`, and `forward_app_events`, but never polls `proto::Connection` for asynchronous crypto handshake progress with the driver task's `Context`. Without polling `conn.inner.poll_crypto(now, cx)` in `ConnectionDriver::poll`, a suspended TLS signing job cannot register the connection driver's waker or advance handshake transmission/completion upon scheduler wakeup.
2. **Failed-send reservation release and cancellation cleanup (#1183):** In stock `noq 1.7.0`, when a custom `UdpSender::poll_send` (such as a simulated or relayed packet route) returns `Poll::Ready(Err(_))`, `State::drive_transmit` propagates the error out of `ConnectionDriver`, killing the driver permanently without releasing the failed transmit's pre-validation anti-amplification reservation. Likewise, closing a connection while `buffered_transmit` is held retains an obsolete pre-close reservation instead of freeing budget for `CONNECTION_CLOSE`.

### Exact narrow diff

Only two files are modified:

1. `patches/noq/src/connection.rs`:
   - In `ConnectionDriver::poll`, added `let now = conn.runtime.now(); let mut keep_going = conn.inner.poll_crypto(now, cx);` immediately after `process_conn_events` and before `drive_transmit(cx)`.
   - In `State::drive_transmit`, handled `Poll::Ready(Err(e))` by calling `self.inner.on_transmit_failed(now, &t)`, logging the transient send failure, and returning `Ok(false)` so the connection driver stays alive and retransmissions progress within the restored pre-validation budget.
   - In `State::close`, released any unsent `self.buffered_transmit` via `self.inner.on_transmit_failed(now, &t)` before closing.
   - Added `Connecting::pre_validation_budget` and `Connection::pre_validation_budget` forwarding to `proto::Connection::pre_validation_budget`.
2. `patches/noq/src/lib.rs`:
   - Re-exported `proto::PreValidationBudget`.

### Regression coverage

Covered in `crates/shaman-quic/tests/suspended_signing_and_admission.rs` and `crates/shaman-quic/tests/pre_validation_budget_and_loss.rs`:

- `dependency_regression_sync_callback_stalls_endpoint_while_suspended_signing_advances`
- `client_side_suspended_signing_preserves_established_streams_timers_and_cancellation`
- `shared_64_serving_slots_across_tcp_and_quic_with_overload_shedding_and_recovery`
- `local_reservations_2_to_1_fairness_and_inbound_relay_classification`
- `bounded_software_workers_and_hybrid_jobs_as_one_over_live_quic`
- `one_reopen_on_handle_loss_and_zero_weaker_retries_on_permanent_invalidation`
- `queue_expiry_carried_deadline_late_disposal_and_full_permit_recovery`
- `dropping_in_flight_quic_handshake_future_cancels_queued_signing_and_recovers_permits`
- `rejects_partial_and_complete_crypto_while_suspended_in_server_and_client_signing`
- `pre_expired_carried_deadline_at_start_sign_returns_timed_out_and_recovers_permits`
- `retry_screens_every_arrival_including_interleaved_unvalidated_before_expensive_work`
- `live_noq_simulated_route_recovers_from_failed_sends_and_pending_backpressure`
- `cancellation_while_unvalidated_and_backpressured_releases_reservations_and_slots`
- `direct_udp_loopback_completes_with_3_datagram_target_2_datagram_extra_rtt_and_retry`

### Conditions for retiring this patch

Retire `patches/noq` and remove the `noq` line from `crates/shaman-quic/Cargo.toml`'s `[patch.crates-io]` once a released upstream `noq` version polls asynchronous `noq-proto` crypto handshakes in `ConnectionDriver`, releases failed/cancelled pre-validation transmit reservations without terminating `ConnectionDriver`, and passes the full `shaman-quic` and Phase 2 regression suites.

---

## Security-update procedure

Because Shaman maintains and tests these local patched crates in `crates/shaman-quic` (and will link them in shipping builds upon direct HTTP/3 integration), maintainers treat them with the same urgency as upstream security advisories:

1. **Monitor advisories**: Track RustSec (`RUSTSEC-*`), `rustls` security advisories (`https://github.com/rustls/rustls/security/advisories`), and `noq` / `quinn` security advisories (`https://github.com/n0-computer/noq/security/advisories`).
2. **Fetch clean upstream base**: Download the new crates.io release (or verified upstream tag) into a temporary directory and inspect `diff -ru` between the old upstream base and the local `patches/<crate>` directory to confirm the exact narrow patch set before rebasing.
3. **Re-apply narrow diff**: Copy the new upstream crate into `patches/<crate>` (removing `.cargo-ok` and any nested `Cargo.lock`), re-apply only the documented narrow changes (dropping any piece upstream now provides), and bump the version requirement in `crates/shaman-quic/Cargo.toml` (and root manifests once integrated).
4. **Update lockfile and pin records**: Run `cargo update --manifest-path crates/shaman-quic/Cargo.toml -p <crate>` (never hand-edit `Cargo.lock`), and update the version and upstream `.cargo_vcs_info.json` commit SHA in this document.
5. **Run full verification**:
   - `cargo fmt --check` and `cargo fmt --manifest-path crates/shaman-quic/Cargo.toml --check`
   - `cargo clippy --locked --all-targets -- -D warnings`
   - `cargo clippy --locked --manifest-path crates/shaman-quic/Cargo.toml --all-targets -- -D warnings`
   - `cargo nextest run --locked --tests`
   - `cargo nextest run --locked --manifest-path crates/shaman-quic/Cargo.toml --tests`
   - `crates/shaman-desktop/ci/check-rune-pins.sh`
   - Confirm shipping crates (`shaman`, `shaman-thin-client`, `shaman-relay`, `shaman-desktop`) stay on crates.io `rustls` and link zero unreleased QUIC crates via `cargo tree` until integration.
