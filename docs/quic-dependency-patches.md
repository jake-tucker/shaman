# Maintained QUIC dependency patches

Shaman carries three narrow, pinned local patches under [`patches/`](../patches/) plus a maintained in-crate `h3-quinn` adaptation (`crates/shaman-quic/src/h3_noq.rs`) to support Phase 2 direct HTTP/3 over `noq` without weakening Shaman's post-quantum mutual TLS 1.3 policy, stalling established traffic during signing, exceeding QUIC's 3× pre-validation send budget, emitting code-zero cancellations on pending reads, or losing replacement path credit and scheduler coordination across route changes (ADRs 0108, 0115–0118, 0121–0122; #1168, #1181, #1182, #1183, #1184, #1186).

Upstream fixes are used whenever available. **No upstream pull requests are opened as part of this work**; Shaman maintains these patches, including security updates and regression coverage, until suitable upstream releases meet the retirement conditions below.

## Workspace integration, CI, and Rune pin rules

- `crates/shaman-quic` is a **root workspace default member** (promoted in #1190) linked by `shaman` and `shaman-thin-client`. The three narrow local upstream patches (`patches/rustls`, `patches/noq-proto`, `patches/noq`) remain in root `[workspace].exclude` and are wired via root `Cargo.toml`'s `[patch.crates-io]` alongside Rune's git pins.
- `crates/shaman-desktop/ci/check-rune-pins.sh` continues to validate Rune's exact git patch list (empty where Rune patches nothing) and revision in root `Cargo.toml` and `Cargo.lock` while permitting ADR-0121's three maintained local path patches (`rustls`, `noq-proto`, `noq`).
- `shaman-relay` carries byte and packet joins over `unstable-3` with zero QUIC/`h3` dependencies; because it shares root `Cargo.lock`'s patched `rustls`, `.github/workflows/relay-build.yml` and `scripts/relay-changed.sh` track `patches/rustls/**`.
- Cross-platform CI (`.github/workflows/build.yml`) runs `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo nextest run --locked --tests`, iOS target checks including `shaman-quic`, and an explicit `--no-tests=fail` dependency-regression gate (`stock_failures_and_validation`, `security_and_facts`, `strategy_suite_matrix`, `suspended_signing_and_admission`, `pre_validation_budget_and_loss`, `h3_streams_and_cancellation`, `h3_pairing_application`, `multipath_coordination`, and `direct_udp_and_racing`) across Linux (`x86_64` & `aarch64`), macOS (`aarch64`), and Windows (`x86_64` & `aarch64`). `.github/workflows/desktop.yml` and `.github/workflows/ios.yml` trigger on `crates/shaman-quic/**` and `patches/{rustls,noq-proto,noq}/**`.

## Inventory

| Local crate | Upstream crate & version | Upstream repository | Pinned upstream commit SHA | Owner / maintainer |
| --- | --- | --- | --- | --- |
| `patches/rustls` | `rustls` `0.23.49` | `https://github.com/rustls/rustls` (`rustls/`) | `b2228364e2f5165f81be82d9d1e8f871a22cf190` | Shaman maintainers (`jake-tucker`) |
| `patches/noq-proto` | `noq-proto` `1.7.0` | `https://github.com/n0-computer/noq` (`noq-proto/`) | `192aa482b8f4cdbf39f97b757cebb6b4a787f023` | Shaman maintainers (`jake-tucker`) |
| `patches/noq` | `noq` `1.7.0` | `https://github.com/n0-computer/noq` (`noq/`) | `192aa482b8f4cdbf39f97b757cebb6b4a787f023` | Shaman maintainers (`jake-tucker`) |
| `crates/shaman-quic/src/h3_noq.rs` | `h3-quinn` `0.0.12` (paired with crates.io `h3` `0.0.9`) | `https://github.com/hyperium/h3` (`h3-quinn/`, `h3/`) | `911f34cd5240f2b581d2fce6c5a5fc27ce23af2b` (`h3`: `e67c8802a56c3763a42ffdd888d30506580b4a24`) | Shaman maintainers (`jake-tucker`) |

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

Retire `patches/rustls` and remove the `rustls` line from root `Cargo.toml`'s `[patch.crates-io]` once a released upstream `rustls` version:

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
5. **Local send-stream reset cleanup for `stopped()` watchers (#1184):** In stock `noq-proto 1.7.0`, `SendStream::stopped()` returns `Ok(None)` while a locally reset stream sits in `SendState::ResetSent` awaiting `RESET_STREAM` acknowledgement, and `noq-proto` emits no `StreamEvent::Finished` when that acknowledgement arrives, preventing `noq` from clearing `State::stopped` watchers on locally reset streams.
6. **Multipath credit replenishment, backup-path PTO recovery, and coordinated status visibility (#1186):**
   - In stock `noq-proto 1.7.0`, `open_path(..., PathStatus::Backup)` updates `local_status` without inserting `path_id` into `pending.path_status`, and the `PATH_CHALLENGE` sender clears `path.pending_challenge = false` right before checking `if ... && path.pending_challenge` to queue `PATH_STATUS_BACKUP`, so standby openings never inform the peer of `Backup` status.
   - Receiving `Frame::PathAbandon` for a valid path ID whose initial packets never reached the server (e.g., a client abandoning a blackholed validation attempt) falls into `ClosePathError::ClosedPath` and skips echoing `PATH_ABANDON`, retiring unused local CIDs, and advancing `MAX_PATH_ID`, permanently leaking a path-ID slot and peer CID set on every failed validation.
   - Server-accepted multipath paths default to `PathStatus::Available`, creating a race where the server scheduler can emit application data on an unpromoted standby path before the server coordinator handles `PathEvent::Established`.
   - A server can finish validating a backup while the previous primary has lost its return direction. A shared status queue lets the primary send the confirmation first, leaving the client waiting for proof that both ends validated the new route.
   - Receiving stale/reordered `PATH_STATUS_*` frames still emits `PathEvent::RemoteStatus` even when `remote_update` ignores the stale sequence number.
   - When a silently dead primary path is demoted to `PathStatus::Backup` (keeping it open for later switch-back rather than abandoning it) while another validated `Available` path exists, in-flight `STREAM` packets stuck in the dead path's packet number space hit PTO forever without being declared lost (no higher packet on the dead path can be ACKed), head-of-line stalling streams on the healthy promoted path.
   - Stock `noq-proto` does not expose path-ID + peer-CID replacement capacity (`MultipathCapacity`), transport-level per-path progress (`PathProgress`), explicit status confirmation (`announce_path_status`), or on-path `PATH_CHALLENGE` probing (`probe_path`) for bidirectional revalidation before switching back.
7. **Actual per-path smoothed RTT sample presence/age and rolling 30-second sending-path loss attribution (#1252, #1282):**
   - Stock `noq-proto`'s `PathStats::rtt` returns `RttEstimator::get()`, which falls back to the initial RTT estimate (or inherited pre-migration RTT) before any actual ACK-derived RTT sample exists and carries no sample timestamp.
   - Stock `noq-proto`'s `PathStats::{sent_packets, lost_packets}` are cumulative counters that include probes (`PING`-only, `PATH_CHALLENGE`/`PATH_RESPONSE`, PLPMTUD) and attribute losses at declaration time rather than original send time. Exposing `smoothed_rtt`, `rtt_sample_at`, `eligible_sent_packets_30s`, `eligible_lost_packets_30s`, `Connection::path_stats_at`, and `Connection::{reset_path_measurements, reset_all_path_measurements}` lets Shaman show honest measured latency with age, exclude probes from the rolling 30 s sending-path loss window, attribute late loss declarations to original send timestamps (undoing spurious losses), and restart measurements cleanly on wake, roam, migration, or relay carrier changes without disturbing QUIC recovery state.
8. **Stream recovery after a relay transport change.** Once a relay switches from UDP to WebSocket, a sender can spend most of a backed-off probe interval waiting for an ACK. An ordinary ping can postpone that deadline if lost. A connection-wide network change resets unrelated paths. The [relay measurements](iroh-connectivity.md#can-quic-recover-sooner-when-a-relay-switches-to-websocket) explain the tradeoff.

### Exact narrow diff

Only fourteen files are modified (`config/transport.rs`, `crypto.rs`, `crypto/rustls.rs`, `endpoint.rs`, `lib.rs`, `connection/mod.rs`, `connection/paths.rs`, `connection/packet_builder.rs`, `connection/spaces.rs`, `connection/stats.rs`, `connection/streams/mod.rs`, `connection/streams/state.rs`, `connection/transmit_buf.rs`, `tests/util.rs`):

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
7. `patches/noq-proto/src/connection/streams/mod.rs`:
   - Updated `SendStream::stopped` to return `Err(ClosedStream)` when `SendState::ResetSent` has no peer `stop_reason`, matching the terminal state after `RESET_STREAM` is acknowledged while preserving `Ok(Some(stop_reason))` when the peer previously sent `STOP_SENDING`.
8. `patches/noq-proto/src/config/transport.rs`, `patches/noq-proto/src/connection/paths.rs`, `patches/noq-proto/src/connection/mod.rs`, `patches/noq-proto/src/connection/spaces.rs`, and `patches/noq-proto/src/lib.rs` (#1186):
   - Added `TransportConfig::default_incoming_path_status` (default `PathStatus::Available`) applied to newly received server multipath paths (`path_id != PathId::ZERO`) in `create_path`.
   - Queued `pending.path_status` in `open_path` whenever `local_update(initial_status)` changes from `Available` to `Backup`, and made `PathStatusState::remote_update` return `bool` so `on_path_status` drops stale/reordered `PATH_STATUS_*` frames instead of emitting stale `PathEvent::RemoteStatus`.
   - Handled `Frame::PathAbandon` for valid unopened path IDs (`path_id <= local_max_path_id`, not in `paths` or `abandoned_paths`) by recording abandonment, echoing `PATH_ABANDON`, retiring unused local CIDs/reset tokens, and advancing `MAX_PATH_ID` + issuing new CIDs (without emitting spurious `PathEvent::Abandoned`).
   - Updated `on_loss_detection_timeout` so when a demoted `PathStatus::Backup` path hits PTO in `SpaceId::Data` while another validated `Available` path exists (`!status_allows_data`), unacknowledged in-flight packets on the demoted path are declared lost via `handle_lost_packets`, immediately retransmitting stuck `STREAM` and control frames over the active path without discarding the backup path.
   - Allowed a validated `Backup` path to transmit its own pending `PATH_STATUS_*` control frame (`can_send_1rtt` / `populate_packet`). When `announce_path_status` confirms an existing validated backup, `PathStatusState::confirm_on_path` reserves the first transmission for that path. The shared queue drops an older entry for that path. Loss recovery and tail-loss probes skip any superseded status before deciding whether there is data to send. This prevents scheduling an empty packet on the primary. A status change clears the pending confirmation. Demotions and loss retransmissions still use the shared queue. This does not enable application data on a backup while a validated primary exists.
   - Added `MultipathCapacity`, `PathProgress` (including `largest_ack_eliciting_sent`, `is_probing`, and `has_unacked_ack_eliciting`), `PathStatusState::{with_initial, announce}`, `PathData::on_path_responses`, and `Connection::{announce_path_status, probe_path, cancel_path_probe, multipath_capacity, path_progress}`.
9. `patches/noq-proto/src/connection/stats.rs`, `patches/noq-proto/src/connection/paths.rs`, `patches/noq-proto/src/connection/spaces.rs`, `patches/noq-proto/src/connection/packet_builder.rs`, and `patches/noq-proto/src/connection/mod.rs` (#1252, #1282):
   - Extended `PathStats` with `smoothed_rtt: Option<Duration>`, `rtt_sample_at: Option<Instant>`, `eligible_sent_packets_30s: u64`, and `eligible_lost_packets_30s: u64` (ignored in `ConnectionStats` addition like `rtt`/`cwnd`).
   - Extended `RttEstimator` with `last_sample_at: Option<Instant>`, `measured_smoothed()`, `last_sample_at()`, `update_at(now, ack_delay, rtt)`, and `clear_display_sample()` (called in `PathData::from_previous` on migration and on explicit measurement reset).
   - Added per-path `PathLossWindow` (100 ms buckets over a rolling 30 s window) on `PathData` with `record_send`, `record_loss(time_sent, now)`, `undo_spurious_loss`, `snapshot(now)`, and `reset()`.
   - Tracked `SentFrames::has_non_probe_frame` (excluding `Ack`, `PathAck`, `Ping`, `ImmediateAck`, `PathChallenge`, `PathResponse`, `Close`) and `loss_eligible: bool` on `SentPacket` and `LostPacket`; `PacketBuilder::finish_and_track` records eligible non-probe ack-eliciting sends, `handle_lost_packets` attributes losses to `info.time_sent`, and `detect_spurious_loss` undoes spurious losses.
   - Added `Connection::path_stats_at(&mut self, path_id, now)`, `Connection::reset_path_measurements(&mut self, path_id)`, and `Connection::reset_all_path_measurements(&mut self)`.
10. Stream recovery in `patches/noq-proto/src/connection/` (rationale 8)
   - `mod.rs` adds `Connection::probe_stalled_streams`. Both the request and `poll_transmit_on_path` check `needs_stream_probe`. The path must be established, confirmed, validated and available, with outstanding stream work, congestion credit and a backed-off timeout over one base interval away. A pending loss decision or ordinary probe takes priority. `can_send_1rtt` schedules the request under normal pacing and congestion control.
   - `streams/state.rs` adds `StreamsState::has_live_sender` to exclude cancelled streams even while their packets remain in flight.
   - `paths.rs` keeps `PathData::stream_probe` on the current path generation. `StreamProbe` tracks one request between ACKs. A new ACK or a network reset clears it. Demotion and cancellation can discard a queued request without consuming a regular ping.
   - `packet_builder.rs` adds `PacketBuilder::write_stream_probe` for a ping with an immediate ACK request where negotiated. It marks the packet in `SentFrames::stream_probe`, defined in `mod.rs`. `finish_and_track` preserves the previous timeout only for a supplemental probe without ordinary data. The packet number, actual send time, bytes in flight, pacing and congestion accounting are all recorded normally.

### Regression coverage

Covered in `crates/shaman-quic/tests/`:

- `stock_failures_and_validation::read_hs_in_space_enforces_exact_encryption_levels_and_rejects_misaligned_splits`
- `stock_failures_and_validation::rejects_handshake_flight_in_initial_before_write_handshake_on_both_client_and_server`
- `stock_failures_and_validation::noq_proto_forwards_actual_encryption_levels_over_live_sockets`
- `stock_failures_and_validation::live_quic_v1_retry_completes_under_separate_initial_and_retry_protection`
- `security_and_facts::tampered_server_finished_aborts_before_client_identity_or_token_disclosure`
- `strategy_suite_matrix::all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets`
- All 10 tests in `suspended_signing_and_admission.rs`
- The tests in `pre_validation_budget_and_loss.rs` (3×1,200 opening target with/without Retry, 7,248-byte regression / 7,200 & 10,800 caps, eligible inner byte counting excluding relay framing/login/echo/corrupt/duplicate/spoofed, discarded mismatched-SCID & rejected `TransportError` packets, multi-`PATH_CHALLENGE` single-packet off-path credit, smaller eligible counts and changed-address migration, Retry per-arrival screening before expensive work, individual flight loss + 24-seed loss/delay/reordering + deadlock recovery, failed-send reservation release including uncharged off-path non-release on same 4-tuple and idempotency, cancellation, and real UDP loopback)
- `h3_streams_and_cancellation::locally_reset_streams_do_not_leak_noq_stopped_watchers`
- The transport change cases in `pre_validation_budget_and_loss.rs` exercise two paths and virtual time. A peer ACK recovers data before timeout while the backup stays idle. Demotion, cancellation and a late ACK each suppress an unsent probe. The tests also cover an exhausted congestion window, pacing, duplicate notifications, a lost ping, delayed delivery and normal retry deadlines for stream data sent with or after the ping.
- `pre_validation_budget_and_loss::loss_of_an_older_status_cannot_schedule_an_empty_primary_packet` and `a_tail_loss_probe_leaves_the_confirmation_on_the_backup` expire earlier packets on each path while a newer backup confirmation is pending. They check the selected destination and probe frames using virtual time.
- `multipath_coordination::a_new_backup_carries_its_own_validation_confirmation` checks per-path frame counts with a healthy primary eligible to send first. The backup carries the confirmation and no stream data. `queued_status_cannot_take_a_new_confirmation_from_its_path` covers an older queued status. `lost_backup_confirmation_can_retry_on_the_live_primary` drops the confirmation and checks delivery over the primary.
- All tests in `multipath_coordination.rs` (3-slot vs 4th-spare reservation, `open_standby` spare protection vs `open_replacement`, peer CID exhaustion vs path-ID headroom, retiring dead/unreached routes + 6-round replenishment without reusing retired IDs or abandoning validated survivors, silent downlink/uplink/two-way failure coordination independently of agent output, organic primary-doubt standby probing, ACK-only no-false-silence control, on-path revalidation + probe-timer cancellation on timeout + new tuple handoff, both-ends validation gate + emergency non-premature promotion + `AllRoutesLostValidationFailed` + late validation rejection, active-primary relay generation supersession + no-credit preservation, reordered `RemoteStatus` failover, server sole-suspect survivor policy cut, `PeerRemoved`/`ServingShutdown`, and total-loss explicit `FreshRecoveryNeed`)
- `patches/noq-proto/src/connection/paths.rs` (`rtt_estimator_distinguishes_initial_estimate_from_real_sample`, `path_loss_window_attributes_late_losses_to_original_send_time`) and `crates/shaman-quic/src/lib.rs` (`performance_tests::quic_path_stats_exposes_real_smoothed_rtt_and_excludes_probe_only_traffic`)

### Conditions for retiring this patch

Retire `patches/noq-proto` and remove the `noq-proto` line from root `Cargo.toml`'s `[patch.crates-io]` once a released upstream `noq-proto` version:

1. Passes the actual incoming QUIC encryption level (`SpaceId`) through `crypto::Session` and into `rustls::quic::Connection::read_hs_in_space`;
2. Exposes `PathId` as `u32` (or equivalent) for external `crypto::PacketKey` multipath implementations;
3. Drives asynchronous `crypto::Session` handshake wakeup/polling and close-time cancellation cleanly;
4. Enforces strict full-datagram 3× pre-validation send budgets per unvalidated path (counting only eligible inner bytes, supporting smaller eligible counts, coalescing, retransmits, off-path responses, failed-send reservation release, and deadlock-free PQ Initial loss recovery);
5. Replenishes `MAX_PATH_ID` and peer CIDs on unopened-path `PATH_ABANDON`, sends initial `PATH_STATUS_BACKUP`, filters stale `RemoteStatus`, recovers demoted-backup in-flight packets on PTO, supports server default incoming `Backup` status, confirms a validated backup on its own path, and supports on-path probing and capacity/progress inspection;
6. Can probe stalled stream data on one path while preserving congestion control, backoff and the original retry deadline.
7. Exposes actual measured smoothed RTT sample presence/timestamp separately from initial/migrated estimates, rolling 30-second probe-excluding sending-path loss attribution keyed by original send time, and non-destructive display-measurement reset hooks; and
8. Passes the full `shaman-quic` and Phase 2 regression suites.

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
3. **Bounded `State::stopped` watcher cleanup on locally reset streams (#1184):** In stock `noq 1.7.0`, `SendStream::stopped()` inserts an `Arc<Notify>` into `State::stopped` that is only removed on `StreamEvent::Finished`/`Stopped` or connection close, never on local `SendStream::reset()`. Locally reset streams (handler errors, header timeouts, `GOAWAY` rejections, cancelled uploads) therefore leak entries in `State::stopped` for the connection lifetime, and calling `stopped()` on an already-terminal stream inserts an orphan entry.
4. **Multipath capacity, progress, probing, and status announcement wrappers (#1186):** Stock `noq 1.7.0` does not expose `noq-proto`'s `multipath_capacity`, `path_progress`, `path_ids`, `remote_status`, `announce_path_status`, `probe_path`, or `cancel_path_probe` on `noq::Connection` / `noq::Path`, and `Path::close` passed wall-clock `Instant::now()` instead of `state.runtime.now()`.
5. **Runtime-clocked path stats and measurement reset wrappers (#1252, #1282):** `State::path_stats` must evaluate the rolling 30-second sending-path loss window against `self.runtime.now()` via `path_stats_at`, and `Connection::{reset_path_measurements, reset_all_path_measurements}` must forward wake/roam/carrier-change measurement resets into `noq-proto`.
6. **Per-path live remote socket address accessor (#1288):** Stock `noq 1.7.0` exposes `Connecting::remote_address` only during the handshake (`PathId::ZERO`), not the current live remote `SocketAddr` for an arbitrary active `PathId` on an established multipath `Connection`. Exposing `Connection::path_remote_address(&self, path_id: PathId) -> Option<SocketAddr>` lets Shaman correlate the actual live outer QUIC socket (including after multipath path handoffs) passively against local Tailscale status without relying on saved addresses or hostnames.
7. **Network changes on one connection.** Stock `Endpoint::handle_network_change` wakes every connection sharing that socket. A foreground viewer can share an endpoint with other remotes. The coordinator needs to notify its own connection once, with a hint that preserves path IDs. It owns the route permissions, replacement credit and relay associations (ADRs 0121–0123).
8. **Path-scoped stream recovery.** The runtime checks the expected remote under the connection lock, supplies the current instant and wakes the driver for the probe.

### Exact narrow diff

Only four files are modified:

1. `patches/noq/src/connection.rs`:
   - In `ConnectionDriver::poll`, added `let now = conn.runtime.now(); let mut keep_going = conn.inner.poll_crypto(now, cx);` immediately after `process_conn_events` and before `drive_transmit(cx)`.
   - In `State::drive_transmit`, handled `Poll::Ready(Err(e))` by calling `self.inner.on_transmit_failed(now, &t)`, logging the transient send failure, and returning `Ok(false)` so the connection driver stays alive and retransmissions progress within the restored pre-validation budget.
   - In `State::close`, released any unsent `self.buffered_transmit` via `self.inner.on_transmit_failed(now, &t)` before closing.
   - Updated `State::path_stats` to pass `self.runtime.now()` into `self.inner.path_stats_at(path_id, now)` and added `Connection::{reset_path_measurements, reset_all_path_measurements}`.
   - Added `Connection::path_remote_address(&self, path_id: PathId) -> Option<SocketAddr>` reading `self.0.lock_without_waking("path_remote_address").inner.network_path(path_id).ok().map(|p| p.remote())` (#1288).
   - Added `Connection::handle_network_change` to call the existing protocol handler with the runtime clock and a required hint. Retire this wrapper when upstream provides a per-connection notification. The source-loss test in `multipath_coordination.rs` verifies stream continuity and stable path IDs.
   - Added `Connecting::pre_validation_budget`, `Connection::pre_validation_budget`, `Connection::stopped_watcher_count`, `Connection::multipath_capacity`, `Connection::path_progress`, and `Connection::path_ids`.
2. `patches/noq/src/path.rs`:
   - Added `Path::{announce_status, remote_status, progress, probe, cancel_probe, probe_stalled_streams}` and updated `Path::close` to use `state.runtime.now()`. `probe_stalled_streams` matches the active virtual remote before passing the runtime clock and path ID to the protocol.
3. `patches/noq/src/send_stream.rs`:
   - In `SendStream::reset`, removed `self.stream` from `conn.blocked_writers` and `conn.stopped` and woke any awaiting `Stopped` futures via `notify_waiters()`.
   - In `SendStream::stopped`, skipped inserting into `conn.stopped` when `send_stream_stopped` already reports a terminal state (`ClosedStream`, peer `Stopped`, or connection error).
   - In `SendStream::drop`, cleaned up any residual `conn.stopped` entry on `FinishError::Stopped` or `FinishError::ClosedStream`.
4. `patches/noq/src/lib.rs`:
   - Re-exported `proto::{MultipathCapacity, PathProgress, PreValidationBudget}`.

### Regression coverage

Covered in `crates/shaman-quic/tests/suspended_signing_and_admission.rs`, `crates/shaman-quic/tests/pre_validation_budget_and_loss.rs`, `crates/shaman-quic/tests/h3_streams_and_cancellation.rs`, and `crates/shaman-quic/tests/multipath_coordination.rs`:

- The `framed_fallback` cases in `h3_pairing_application::packet_udp` check a real UDP grant rotation, withdrawal, UDP recovery and both send directions on an authenticated connection. They exercise a backgrounded caller, a quiet receiver and a second relay association whose fallback must leave the primary alone, including after revocation or a generation change.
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
- `locally_reset_streams_do_not_leak_noq_stopped_watchers`
- All tests in `multipath_coordination.rs`
- `crates/shaman-quic/src/lib.rs` (`performance_tests::quic_path_stats_exposes_real_smoothed_rtt_and_excludes_probe_only_traffic`, `performance_tests::quic_path_remote_address_reports_live_path_socket_and_none_for_unknown_path`)
- `crates/shaman-server/src/serving/peer_activity.rs` (`incoming_direct_quic_socket_correlates_and_updates_across_handoff`, `#1288`)

### Conditions for retiring this patch

Retire `patches/noq` and remove the `noq` line from root `Cargo.toml`'s `[patch.crates-io]` once a released upstream `noq` version polls asynchronous `noq-proto` crypto handshakes in `ConnectionDriver`, releases failed/cancelled pre-validation transmit reservations without terminating `ConnectionDriver`, cleans up `State::stopped` entries on local `SendStream::reset` / terminal streams, exposes multipath capacity/progress/probing/status-announcement controls, runtime-clocked path stats / measurement resets, per-path live remote `SocketAddr` lookup (`path_remote_address`) per-connection network-change notifications and path-scoped probes for stalled streams, and passes the full `shaman-quic` and Phase 2 regression suites.

---

## 4. `crates/shaman-quic/src/h3_noq.rs` (`h3-quinn` 0.0.12 adapted for `noq` 1.7.0) and `http3` bridge (#1184)

### Source and pinned revision

- Upstream adapter base: `h3-quinn` `0.0.12` (crates.io release tarball, MIT License)
- Upstream repository: `https://github.com/hyperium/h3`, subdirectory `h3-quinn`
- Upstream commit: `911f34cd5240f2b581d2fce6c5a5fc27ce23af2b` (from `h3-quinn-0.0.12/.cargo_vcs_info.json`)
- Paired HTTP/3 protocol crate: stock crates.io `h3` `=0.0.9` (`default-features = false`; upstream commit `e67c8802a56c3763a42ffdd888d30506580b4a24`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

1. **`noq` multipath transport integration (ADR-0121, #1184):** Upstream `h3-quinn 0.0.12` targets single-path `quinn 0.11.7` (`quinn::Chunk`, `read_chunk(usize::MAX, true)`, `ReadError::IllegalOrderedRead`, and `quinn/futures-io`). Shaman uses `noq 1.7.0` for negotiated multipath and maintains its own narrow `h3::quic` trait adapter (`h3_noq`) directly in `crates/shaman-quic` without linking `quinn` or `h3-quinn`.
2. **Elimination of the prototype lab's code-zero cancellation failure (#1166, #1184):** In stock `h3-quinn 0.0.12`, `RecvStream::poll_data` moves `quinn::RecvStream` out of `Option<RecvStream>` into a `ReusableBoxFuture` while a read is pending. Calling `stop_sending(H3_REQUEST_CANCELLED)` during a pending read can only record `pending_stop`, so `STOP_SENDING` is never transmitted while the peer is silent and dropping the stream falls through to `noq::RecvStream::drop`, which emits QUIC error code zero (`0`) instead of `H3_REQUEST_CANCELLED` (`0x10c`).
3. **Unfinished send resets and immediate producer exit:** `noq::SendStream::drop` implicitly calls `finish()` (`FIN`), which turns an aborted upload, timed-out header resolution, or mid-stream handler failure into a clean EOF or connection-closing `H3_FRAME_UNEXPECTED`. Furthermore, `h3`'s traits expose no `stopped()` poll on `SendStream`, so idle SSE/NDJSON producers would remain parked after a client's `STOP_SENDING`.
4. **Bounded HTTP/3 bridge behind standard HTTP body interfaces:** Stock `h3 0.0.9` defaults `max_field_section_size` to `VarInt::MAX` and `max_buffered_extension_streams` to `usize::MAX`. Shaman's `http3` bridge (`crates/shaman-quic/src/http3/`) enforces explicit bounds (`H3Limits`) matching Shaman's HTTP/2 pairing windows (`STREAMS_IN_ALL = 101`, `STREAM_WINDOW = 256 KiB`, `CONNECTION_WINDOW = 101 * 256 KiB`, `16 KiB` header limit, `0` buffered extension streams), drives client and server HTTP/3 control loops independently of stalled streams, and bridges directly to `http::Request`, `http::Response`, `http_body::Body<Data = Bytes>`, and `tower_service::Service`.

### Exact adaptations vs upstream `h3-quinn` `0.0.12`

1. Replaced `quinn 0.11.7` (`features = ["futures-io"]`) and `tokio-util` (`ReusableBoxFuture`) with `noq 1.7.0` (`default-features = false`, using inherent `noq::SendStream::poll_write` and cancel-safe `noq::RecvStream::read_chunk(usize::MAX)` returning `Option<Bytes>`).
2. Removed the unreachable `ReadError::IllegalOrderedRead` branch (ordered and unordered receive streams are distinct types in `noq`) and replaced `VarInt::from_u64(...).expect(...)` / `poll_send` panics with saturating `VarInt` conversion and `ConnectionErrorIncoming::InternalError`.
3. Kept `noq::RecvStream` directly owned in `h3_noq::RecvStream` and polled `pin!(self.stream.read_chunk(usize::MAX)).poll(cx)` under a single-poll mutable borrow so `stop_sending(code)` transmits `STOP_SENDING(code)` immediately during pending reads.
4. Added bidirectional unfinished-drop guards: dropping an unfinished bidirectional `h3_noq::RecvStream` emits `STOP_SENDING(H3_REQUEST_CANCELLED)` (`0x10c`) instead of code zero; dropping an unwritten or mid-frame (`!wrote_any_bytes || writing.is_some()`) bidirectional `h3_noq::SendStream` emits `RESET_STREAM(H3_REQUEST_CANCELLED)` instead of an empty or truncated-frame `FIN` (`H3_FRAME_UNEXPECTED` / `H3_FRAME_ERROR`); and `http3`'s `ClientSendGuard` / `ServerSendGuard` reset any unfinished send half with `H3_REQUEST_CANCELLED` on cancellation or error.
5. Added a leak-free, drop-cleaned `StreamStopRegistry` recording `noq::SendStream::stopped()` per bidirectional `StreamId` so server response pumps and client upload pumps wake immediately on peer `STOP_SENDING` even while idle, and so graceful `GOAWAY` server drains wait for QUIC acknowledgement of the final response before closing.

### Measured dependency and feature costs

Measured via `cargo tree --manifest-path crates/shaman-quic/Cargo.toml -e normal` against base commit `7311dde41a2e989464a9a3bd2229849d231e4639`:

| Dimension | Measurement | Notes |
| --- | --- | --- |
| Net new crates in `crates/shaman-quic/Cargo.lock` | **+1** (`h3 v0.0.9`) | Normal dependency graph grew from **236 → 237** unique crates (#1184); in #1185 `http-body-util`, `serde_json`, and `shaman-protocol` (all already transitive via `shaman-pairing`) became direct `[dependencies]` for `pairing` with **0** net new crates, while `shaman` stays strictly under `[dev-dependencies]`. |
| Enabled features on `h3` | `[]` (`default-features = false`) | `tracing` and `i-implement-a-third-party-backend-and-opt-into-breaking-changes` remain off. |
| Enabled features on `noq` / `noq-proto` | `noq`: `[bloom, ring, runtime-tokio]`; `noq-proto`: `[bloom, ring]` | Unchanged; `noq/futures-io` is **not** enabled. |
| Newly activated transitive feature | `futures-util/io` (`futures-io v0.3.34`) | Required unconditionally by `h3 v0.0.9`; `memchr`, `fastrand`, `bytes`, `http`, `http-body`, `pin-project-lite`, `tokio`, and `tower-service` were already in `shaman-pairing`. |
| Crates avoided vs stock `h3-quinn` / framework bridge | `h3-quinn`, `quinn`, `h3-datagram`, `tokio-util` (adapter), `axum` (lib) | Zero duplicate QUIC stacks; server bridges via `tower-service`. |
| New duplicate dependencies (`cargo tree -d`) | **0** | Pre-existing duplicates (`base64`, `cpufeatures`, `getrandom`, `rand`, `rand_core`, `smallvec`, `syn`) unchanged. |
| Shipping binary impact (`Cargo.lock`, `shaman`, `shaman-thin-client`, `shaman-desktop`, `shaman-relay`) | Integrated in #1190 | Root `Cargo.lock` links the 3 local patches (`rustls`, `noq-proto`, `noq`) and `h3` for direct HTTP/3 in `shaman` and `shaman-thin-client` (`shaman-quic` promoted to root workspace default members). `shaman-relay` still links zero QUIC/`h3` crates and stays on `unstable-2` byte join. |

### Regression coverage

Covered in `crates/shaman-quic/src/h3_noq.rs`, `crates/shaman-quic/src/http3/limits.rs`, and `crates/shaman-quic/tests/h3_streams_and_cancellation.rs`:

- Unit tests: `h3_noq::tests::{connection_closed_maps_to_structured_variant, types_satisfy_send_bounds}` and `http3::limits::tests::{default_limits_are_valid_and_bounded, rejects_invalid_bounds_fallibly}`.
- `h3_streams_and_cancellation::code_zero_failure_regression_stock_h3_quinn_vs_shaman_h3_noq` (direct negative control reproducing stock `h3-quinn 0.0.12`'s code-zero failure vs immediate `0x10c` in `h3_noq::RecvStream` and drop-safety).
- `h3_streams_and_cancellation::streaming_sse_ndjson_and_partial_uploads_without_whole_body_buffering` (barrier-gated SSE, NDJSON, and full-duplex partial upload echoing).
- `h3_streams_and_cancellation::request_and_response_trailers_stream_cleanly`.
- `h3_streams_and_cancellation::bounds_enforce_max_headers_streams_flow_control_and_backpressure` (oversized request/response headers, `max_concurrent_bidi_streams`, per-stream/connection flow-control stalling & resumption, and `header_read_timeout` without connection death).
- `h3_streams_and_cancellation::immediate_cancellation_during_pending_read_restores_credit_exits_producers_and_preserves_siblings` (peer-visible `H3_REQUEST_CANCELLED` on silent + backpressured streams, immediate producer exit, restored stream & byte credit, and uninterrupted sibling NDJSON revisions).
- `h3_streams_and_cancellation::unfinished_send_reset_on_client_upload_cancel_and_server_abort` (client upload cancel -> server sees `RESET_STREAM(0x10c)` not `FIN`; server early `413` drop -> client upload exits with `STOP_SENDING(0x10c)`; mid-stream server body error -> client sees `0x10c`; pre-header request abort cancels both handler and upload).
- `h3_streams_and_cancellation::peer_resets_with_distinct_codes_and_independent_control_driver`.
- `h3_streams_and_cancellation::graceful_server_goaway_shutdown_drains_inflight_and_rejects_new_streams`.
- `h3_streams_and_cancellation::abrupt_connection_close_terminates_active_streams_and_producers_promptly`.
- `h3_streams_and_cancellation::independent_control_driver_advances_while_all_streams_stalled_and_stop_registry_cleans_up`.
- `h3_streams_and_cancellation::graceful_goaway_drain_exits_promptly_without_lost_wakeup`.
- `h3_streams_and_cancellation::mid_write_send_stream_drop_under_flow_control_resets_without_h3_frame_error`.
- `h3_streams_and_cancellation::locally_reset_streams_do_not_leak_noq_stopped_watchers`.

### Conditions for retiring this maintained adaptation

Retire `crates/shaman-quic/src/h3_noq.rs` only once a maintained upstream `h3` transport adapter for `noq`:

1. Targets Shaman's supported `noq` and `h3` versions without pulling `quinn`, `noq/futures-io`, or unnecessary runtime dependencies;
2. Keeps `noq::RecvStream` accessible across pending reads so `stop_sending(code)` emits `STOP_SENDING(code)` immediately (never deferring or falling back to code zero on drop);
3. Resets unwritten/unfinished bidirectional streams safely rather than sending empty `FIN` frames on drop, and exposes peer `STOP_SENDING` wakeups for idle producers; and
4. Passes the full `shaman-quic` and Phase 2 regression suites across Linux, macOS, Windows, and iOS.

---

## Security-update procedure

Because Shaman maintains, tests, and links these local patched crates and `h3_noq` adapter in shipping builds (`crates/shaman-quic`, `shaman`, and `shaman-thin-client`), maintainers treat them with the same urgency as upstream security advisories:

1. **Monitor advisories**: Track RustSec (`RUSTSEC-*`), `rustls` security advisories (`https://github.com/rustls/rustls/security/advisories`), `noq` / `quinn` security advisories (`https://github.com/n0-computer/noq/security/advisories`), and `hyperium/h3` security advisories (`https://github.com/hyperium/h3/security/advisories`).
2. **Fetch clean upstream base**: Download the new crates.io release (or verified upstream tag) into a temporary directory and inspect `diff -ru` between the old upstream base and the local `patches/<crate>` directory to confirm the exact narrow patch set before rebasing.
3. **Re-apply narrow diff**: Copy the new upstream crate into `patches/<crate>` (removing `.cargo-ok` and any nested `Cargo.lock`), re-apply only the documented narrow changes (dropping any piece upstream now provides), and bump the version requirement in root `Cargo.toml` and `crates/shaman-quic/Cargo.toml`.
4. **Update lockfile and pin records**: Run `cargo update -p <crate>` (never hand-edit `Cargo.lock`), and update the version and upstream `.cargo_vcs_info.json` commit SHA in this document.
5. **Run full verification**:
   - `cargo fmt --check`
   - `cargo clippy --locked --all-targets -- -D warnings`
   - `cargo clippy --locked -p shaman-desktop --all-targets -- -D warnings`
   - `cargo nextest run --locked --tests`
   - `crates/shaman-desktop/ci/check-rune-pins.sh`
   - `scripts/build-ios-core.sh` (on macOS)
   - Confirm `shaman-relay` links zero QUIC/`h3` crates via `cargo tree -p shaman-relay`.
