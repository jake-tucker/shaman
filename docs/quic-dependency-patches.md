# Maintained QUIC dependency patches

Shaman carries two narrow, pinned local patches under [`patches/`](../patches/) to support Phase 2 direct HTTP/3 over `noq` without weakening Shaman's post-quantum mutual TLS 1.3 policy (ADRs 0108, 0115–0118, 0121; #1168, #1181).

Upstream fixes are used whenever available. **No upstream pull requests are opened as part of this work**; Shaman maintains these patches, including security updates and regression coverage, until suitable upstream releases meet the retirement conditions below.

## Isolation, CI, and Rune pin rules

- `crates/shaman-quic` is an **isolated standalone Cargo workspace** with its own `crates/shaman-quic/Cargo.lock` and `[patch.crates-io]`, listed in the root `Cargo.toml`'s `[workspace].exclude` alongside `patches/rustls` and `patches/noq-proto`.
- Root `Cargo.toml`'s `[patch.crates-io]` contains Rune's pinned entries alone, and root `Cargo.lock` is untouched. Every shipping binary (`shaman`, `shaman-relay`, `shaman-thin-client`, `shaman-desktop`) continues to link crates.io `rustls 0.23.49` with zero QUIC crates until direct HTTP/3 integration.
- Cross-platform CI (`.github/workflows/build.yml`) explicitly runs `cargo fmt`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo nextest run --locked --tests` on `crates/shaman-quic/Cargo.toml` across Linux, macOS, and Windows.
- When direct HTTP/3 integration promotes these patches into the root workspace and shipping binaries in a later Phase 2 slice, update `.github/workflows/desktop.yml`, `.github/workflows/ios.yml`, `.github/workflows/relay-build.yml`, `scripts/relay-changed.sh`, and the root `[patch.crates-io]` / Rune pin documentation together in that integration change.

## Inventory

| Local crate | Upstream crate & version | Upstream repository | Pinned upstream commit SHA | Owner / maintainer |
| --- | --- | --- | --- | --- |
| `patches/rustls` | `rustls` `0.23.49` | `https://github.com/rustls/rustls` (`rustls/`) | `b2228364e2f5165f81be82d9d1e8f871a22cf190` | Shaman maintainers (`jake-tucker`) |
| `patches/noq-proto` | `noq-proto` `1.7.0` | `https://github.com/n0-computer/noq` (`noq-proto/`) | `192aa482b8f4cdbf39f97b757cebb6b4a787f023` | Shaman maintainers (`jake-tucker`) |

---

## 1. `patches/rustls` (`rustls` 0.23.49)

### Source and pinned revision

- Upstream crate: `rustls` `0.23.49` (crates.io release tarball)
- Upstream repository: `https://github.com/rustls/rustls`, subdirectory `rustls`
- Upstream commit: `b2228364e2f5165f81be82d9d1e8f871a22cf190` (recorded in `patches/rustls/.cargo_vcs_info.json`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

Shaman's pairing and relay TLS providers (`shaman-tls`) offer only 256-bit TLS 1.3 AEAD suites (`TLS13_AES_256_GCM_SHA384` and `TLS13_CHACHA20_POLY1305_SHA256`) and omit `TLS13_AES_128_GCM_SHA256` from `CryptoProvider::cipher_suites` so AES-128 is never offered or negotiated for traffic.

In stock `rustls 0.23.49`, `ClientConfig::check_quic()`, `ServerConfig::quic_initial_suite()`, `quic::ClientConnection::new()`, and `quic::ServerConnection::new()` all call `CryptoProvider::quic_initial()`, which rejects any provider whose negotiated `cipher_suites` list omits `TLS13_AES_128_GCM_SHA256`. Even when `noq-proto`'s `QuicClientConfig::with_initial` or `QuicServerConfig::with_initial` supplies the fixed RFC 9001 Section 5.2 Initial suite separately, `start_session` panics when stock `rustls` re-checks the negotiated list.

### Exact narrow diff

Only four files are modified, exclusively by adding new QUIC-specific methods (existing APIs remain unchanged so stock configuration failures remain reproducible in tests):

1. `patches/rustls/src/crypto/mod.rs`:
   - Added `CryptoProvider::has_quic_cipher_suite(&self) -> bool` (verifies at least one negotiated TLS 1.3 cipher suite supports QUIC).
   - Added `CryptoProvider::validate_quic_initial_suite(initial: quic::Suite) -> Result<quic::Suite, Error>` (verifies the separately supplied Initial suite is a QUIC-compatible `TLS13_AES_128_GCM_SHA256`).
2. `patches/rustls/src/client/client_conn.rs`:
   - Added `ClientConfig::check_quic_with_initial(&self, initial: quic::Suite) -> Result<quic::Suite, Error>` validating TLS 1.3, >= 1 negotiated QUIC cipher suite, `max_fragment_size`, and `initial` without requiring AES-128 in `cipher_suites`.
3. `patches/rustls/src/server/server_conn.rs`:
   - Added `ServerConfig::check_quic_with_initial(&self, initial: quic::Suite) -> Result<quic::Suite, Error>` validating TLS 1.3, >= 1 negotiated QUIC cipher suite, `max_fragment_size`, QUIC `max_early_data_size` (`0` or `u32::MAX`), and `initial` without requiring AES-128 in `cipher_suites`.
4. `patches/rustls/src/quic.rs`:
   - Added `ClientConnection::new_with_initial`, `ClientConnection::new_with_alpn_and_initial`, and `ServerConnection::new_with_initial` delegating to `check_quic_with_initial`.

### Regression coverage

Covered in `crates/shaman-quic/tests/`:

- `stock_failures_and_validation::reproduces_stock_client_quic_configuration_failures`
- `stock_failures_and_validation::reproduces_stock_server_quic_configuration_failures`
- `stock_failures_and_validation::fallible_validation_rejects_every_policy_violation_without_panicking`
- `stock_failures_and_validation::standard_provider_omits_aes128_and_single_suite_providers_stay_256bit_only`
- `security_and_facts::rejects_aes128_classical_kx_h2_alpn_downgrades_and_server_leaf_token`
- `strategy_suite_matrix::all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets`

### Conditions for retiring this patch

Retire `patches/rustls` and remove the `rustls` line from `crates/shaman-quic/Cargo.toml`'s `[patch.crates-io]` once a released upstream `rustls` version:

1. Allows validating and constructing both `rustls::quic::ClientConnection` and `rustls::quic::ServerConnection` with a caller-supplied RFC 9001 Section 5.2 Initial `quic::Suite` without including `TLS13_AES_128_GCM_SHA256` in `CryptoProvider::cipher_suites`;
2. Validates `max_fragment_size` and `max_early_data_size` fallibly on both sides; and
3. Passes all `shaman-tls`, `shaman-pairing`, `shaman-quic`, and workspace tests without enabling AES-128 for negotiated traffic.

---

## 2. `patches/noq-proto` (`noq-proto` 1.7.0)

### Source and pinned revision

- Upstream crate: `noq-proto` `1.7.0` (crates.io release tarball)
- Upstream repository: `https://github.com/n0-computer/noq`, subdirectory `noq-proto`
- Upstream commit: `192aa482b8f4cdbf39f97b757cebb6b4a787f023` (recorded in `patches/noq-proto/.cargo_vcs_info.json`)
- Owner: Shaman maintainers (`jake-tucker`)

### Rationale

1. In stock `noq-proto 1.7.0`, `crypto::Session::read_handshake(&mut self, buf: &[u8])` does not receive the incoming QUIC packet number space (`SpaceId`), forcing `rustls` adapters to call the deprecated space-unaware `rustls::quic::Connection::read_hs` instead of `read_hs_in_space`.
2. External `crypto::PacketKey` implementations receive `path_id: PathId` for multipath nonce derivation (`encrypt_in_place_for_path` / `decrypt_in_place_for_path`), but `PathId::as_u32` was `pub(crate)`.

### Exact narrow diff

Only four files are modified:

1. `patches/noq-proto/src/crypto.rs`:
   - Added `pub enum EncryptionLevel { Initial, Handshake, ApplicationData }`.
   - Added `Session::read_handshake_in_space(&mut self, buf: &[u8], level: EncryptionLevel) -> Result<bool, TransportError>` (defaulting to `read_handshake` for compatibility with third-party trait impls).
2. `patches/noq-proto/src/connection/mod.rs`:
   - Updated `Connection::read_crypto` to map the actual incoming `space: SpaceId` (`Initial` / `Handshake` / `Data`) to `crypto::EncryptionLevel` and invoke `self.crypto_state.session.read_handshake_in_space(&chunk.bytes, level)?`.
3. `patches/noq-proto/src/crypto/rustls.rs`:
   - Implemented `TlsSession::read_handshake_in_space` forwarding the mapped `rustls::quic::Space` directly to `self.inner.read_hs_in_space(buf, space)`.
   - Kept stock `QuicClientConfig` / `QuicServerConfig` constructors untouched so tests reproduce both stock configuration failures directly.
4. `patches/noq-proto/src/connection/paths.rs`:
   - Changed `PathId::as_u32` visibility from `pub(crate)` to `pub const fn as_u32(self) -> u32` so Shaman's `crypto::PacketKey` wrapper derives multipath nonces cleanly without `noq-proto/rustls`.

### Regression coverage

Covered in `crates/shaman-quic/tests/`:

- `stock_failures_and_validation::read_hs_in_space_enforces_exact_encryption_levels_and_rejects_misaligned_splits`
- `stock_failures_and_validation::rejects_handshake_flight_in_initial_before_write_handshake_on_both_client_and_server`
- `stock_failures_and_validation::noq_proto_forwards_actual_encryption_levels_over_live_sockets`
- `stock_failures_and_validation::live_quic_v1_retry_completes_under_separate_initial_and_retry_protection`
- `security_and_facts::tampered_server_finished_aborts_before_client_identity_or_token_disclosure`
- `strategy_suite_matrix::all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets`

### Conditions for retiring this patch

Retire `patches/noq-proto` and remove the `noq-proto` line from `crates/shaman-quic/Cargo.toml`'s `[patch.crates-io]` once a released upstream `noq-proto` version:

1. Passes the actual incoming QUIC encryption level (`SpaceId`) through `crypto::Session` and into `rustls::quic::Connection::read_hs_in_space`;
2. Exposes `PathId` as `u32` (or equivalent) for external `crypto::PacketKey` multipath implementations;
3. Satisfies any subsequent Phase 2 transport requirements (non-blocking signing suspension in #1182 and full pre-validation send budget enforcement in #1183); and
4. Passes the full `shaman-quic` and Phase 2 regression suites.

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
