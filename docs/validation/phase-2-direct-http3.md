# Phase 2 Physical Validation Plan: Direct HTTP/3 and Native QUIC Signers

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Automated CI checks, loopback rehearsals, and closed implementation issues never grant Phase 2 release approval.
> Physical installed-build observations across real macOS, Linux, Windows, and iPhone devices and explicit maintainer ratification under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192) are required before shipping Phase 2.
>
> Spec: [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · Verification matrix: [Decision #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · Signing suspension: [`#1182`](https://github.com/jake-tucker/shaman/issues/1182) · Pre-validation budget: [`#1183`](https://github.com/jake-tucker/shaman/issues/1183) · HTTP/3 streams & cancellation: [`#1184`](https://github.com/jake-tucker/shaman/issues/1184) · Physical release hold: [`#1192`](https://github.com/jake-tucker/shaman/issues/1192) · Hardware identity custody baseline: [0987-hardware-identity.md](0987-hardware-identity.md)

---

## 1. Publication privacy checklist

Confirm every item before committing recorded physical observations:

- [x] Public source revision(s) and toolchain versions only.
- [x] Anonymous environment categories only (`macOS arm64`, `Linux x86_64`, `Linux aarch64`, `Windows 11 x86_64`, `Windows 11 arm64`, `physical iPhone`).
- [x] All commands use placeholders (`<TARGET>`, `<DISPOSABLE_CHANNEL>`, `<DEVICE_UDID>`).
- [x] Synthetic fixtures only (RFC 5737 `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`, `.example`/`.example.com`, synthetic keys and invites).
- [x] Excluded: real names, hostnames, private/public IPs, stable device identifiers, real 64-hex fingerprints, credentials, tokens, secrets, personal paths, and private payloads.
- [x] Raw traces/captures kept private outside this repository.
- [x] Checked with `cargo run --locked --example release_baselines -- check-public-safe docs/validation/phase-2-direct-http3.md`.

---

## 2. Separation of automated CI evidence from physical release sign-off

| Evidence class | What it proves | Can it sign off Phase 2? |
| --- | --- | --- |
| **Isolated CI regression gate** (`.github/workflows/build.yml` on `crates/shaman-quic`) | Fallible QUIC mutual TLS 1.3 startup without AES-128 negotiation; exact `read_hs_in_space` encryption-level enforcement; all 16 ordered strategy pairs across AES-256-GCM and ChaCha20-Poly1305; non-blocking server and client signing suspension on a single-threaded Tokio runtime; negative control proving stock synchronous callbacks stall established connections; shared 64-slot serving admission across TCP and QUIC; 4/16 local reservations and 2:1 fairness; inbound relay classification; one worker per hardware identity; bounded software workers; hybrid composite jobs as one; single reopen on `HandleLost`; queue expiry, queued cancellation, late-result disposal, full permit recovery, and zero weaker retries; strict 3× pre-validation send budget enforcement under loss, Retry, migration, and failed sends; maintained `h3-noq` adapter and `http_body::Body` / `tower_service::Service` bridge with bounded headers/streams/flow control/queues, zero-buffering SSE/NDJSON/partial uploads, trailers, independent control drivers, graceful `GOAWAY`/abrupt close, immediate peer-visible `H3_REQUEST_CANCELLED` (`0x10c`) on pending reads and unfinished send resets, producer exit, restored stream/byte credit, sibling progress, and negative-control regression of the lab's code-zero failure. | **No.** Synthetic signers and loopback sockets never prove physical hardware custody latency, OS lock/suspend behavior, or real-network path migration. |
| **Physical native signer & HTTP/3 validation** (Sections 3–4 below) | Real Apple Secure Enclave (macOS 26+ and physical iPhone), real Windows 11 TPM 2.0 + KSP/DPAPI, and real Linux `/dev/tpmrm0` executing suspended QUIC TLS 1.3 signing under concurrent TCP + QUIC arrivals while established HTTP/3 streams, ACKs, timers, and cancellations continue unimpeded, plus physical network handoffs and fallback under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192). | **Yes — required before Phase 2 release.** |

---

## 3. Native signer physical checks for QUIC / direct HTTP/3 (#1182, #1192)

Always use installed release builds on isolated disposable channels (`<DISPOSABLE_CHANNEL>`), never `cargo run` or debug builds (which default to software ML-DSA-87 in a private file). Mark each row `passed`, `failed`, `unavailable (<reason>)`, or `not yet performed`.

### 3.1 Cross-platform native signing progress under load (all serving OSes + physical iPhone)

| # | Check | How (installed release build on `<DISPOSABLE_CHANNEL>`) | Status |
| ---: | --- | --- | --- |
| QN1 | Established HTTP/3 stream progress during native hardware signing burst | Keep an active HTTP/3 session stream and sibling request open on a paired server using its native hardware identity, then trigger a burst of concurrent QUIC Initials and direct TCP PQ mTLS handshakes (including invalid/unauthenticated arrivals) competing for the single hardware signing thread. Record sibling HTTP/3 p95/worst latency, QUIC ACK continuity, and zero stream stalls while new handshakes queue. | not yet performed |
| QN2 | Shared 64-slot serving admission & overload recovery across TCP + QUIC | Saturate serving handshake slots using mixed TCP and QUIC openings against the real native signer until excess arrivals shed transiently. Confirm established HTTP/3 and HTTP/2 streams stay responsive, zero trust/pairing/key state is modified, all 64 slots return when load clears, and fresh QUIC and TCP connections establish cleanly. | not yet performed |
| QN3 | Local priority reservation & inbound relay classification | While inbound QUIC/TCP handshakes saturate the 16-place waiting queue of the native signer, initiate a local pairing / outbound remote connection (`SignOrigin::Local`) and a relay-requested join (`SignOrigin::Inbound`). Confirm local work reclaims waiting capacity and completes promptly while relay-requested joins remain classified as inbound. | not yet performed |
| QN4 | Queued cancellation, carried deadline & zero weaker retries | Cancel queued QUIC and TCP handshakes and expire carried deadlines under native hardware load; confirm waiting capacity frees immediately, late native results are discarded without spawning a second worker, and every completed handshake preserves the exact loaded hardware/hybrid strategy with zero fallback to software or weaker algorithms. | not yet performed |

### 3.2 Platform-specific native signer checks over QUIC

| # | Platform | Strategy & native custody | What to verify over direct QUIC / HTTP/3 | Status |
| ---: | --- | --- | --- | --- |
| QN-M1 | Apple silicon Mac (`macOS 26+`) | Secure Enclave `hardware` ML-DSA-87 (`0x0906`) | Serving and client QUIC mutual TLS 1.3 over Secure Enclave ML-DSA-87; zero Keychain prompts across bare `shaman` and `Shaman.app`; sibling HTTP/3 stream advances while concurrent QUIC/TCP arrivals queue on the single SE worker. | not yet performed |
| QN-M2 | Apple silicon Mac (`macOS 26+`) | Secure Enclave `hardware` ML-DSA-65 (`0x0905`) and `hybrid` (SE P-256 + keychain ML-DSA-65, `0xFE45`) | Verify both ML-DSA-65 and hybrid composite proofs execute as one job per hardware worker over QUIC; verify locked keychain over SSH fails transiently with remediation and zero software downgrade, then resumes cleanly after `security unlock-keychain`. | not yet performed |
| QN-I1 | Physical iPhone (`iOS 26+`, thin client) | Secure Enclave `hardware` ML-DSA-87 (`0x0906`) and ML-DSA-65 (`0x0905`) | Client-side suspended QUIC signing during direct HTTP/3 reconnect and lock/unlock transitions; confirm established streams/UI cancellation remain responsive, zero weaker retries occur, and background/scene recovery respects the shared signing budget. | not yet performed |
| QN-W1 | Windows 11 (`x86_64` & `arm64`, physical TPM 2.0) | `hybrid` (TPM 2.0 `PCPKSP` P-256 + Software KSP / DPAPI ML-DSA-65, `0xFE45`) | Both halves execute as one job on the single hardware worker over QUIC with zero UAC/`NTE_BAD_FLAGS` prompts; sleep/resume triggers at most one handle reopen (`reopens == 1`) with no key loss; sibling HTTP/3 streams advance while new QUIC/TCP handshakes queue behind TPM signing. | not yet performed |
| QN-L1 | Linux (`x86_64` & `aarch64`, physical `/dev/tpmrm0`) | `hybrid` (`/dev/tpmrm0` P-256 + TPM-sealed ML-DSA-65, `0xFE45`) | Headless `systemd --user` QUIC serving over `/dev/tpmrm0`; suspend and resume the host while serving and confirm single handle reopen recovers QUIC and TCP handshakes without trust loss or software fallback; record exact observed TPM error code (`TPM_RC_HANDLE` / `EIO` / `ENODEV`) anonymously. | not yet performed |
| QN-SW1 | All desktop serving OSes | `software` ML-DSA-87 (`system` and `file` tiers, explicit consent) | Bounded parallel CPU software workers enforce the exact same 16-place waiting queue, 4 local reservations, 2:1 fairness, cancellation, and shared 64-slot admission across TCP and QUIC without saturating all host cores or stalling established streams. | not yet performed |

---

## 4. Reproducible automated regression commands (placeholders)

```sh
# 1. Isolated QUIC workspace formatting & strict lints
cargo fmt --manifest-path crates/shaman-quic/Cargo.toml --check
cargo clippy --locked --manifest-path crates/shaman-quic/Cargo.toml --all-targets -- -D warnings

# 2. Full isolated QUIC TLS, signing, pre-validation budget, and HTTP/3 adapter regression gate
cargo nextest run --locked --manifest-path crates/shaman-quic/Cargo.toml --tests --no-fail-fast --target <TARGET> --no-tests=fail \
  -E 'binary(stock_failures_and_validation) | binary(security_and_facts) | binary(strategy_suite_matrix) | binary(suspended_signing_and_admission) | binary(pre_validation_budget_and_loss) | binary(h3_streams_and_cancellation)'

# 3. Public-safety scan on validation plans
cargo run --locked --example release_baselines -- check-public-safe docs/validation/phase-2-direct-http3.md
```

---

## 5. Recorded measurements (pending physical runs)

| Metric | Target / Expectation | macOS arm64 | Linux x86_64/arm64 | Windows 11 x64/arm64 | Physical iPhone | Status |
| --- | --- | --- | --- | --- | --- | --- |
| Sibling HTTP/3 p95 / worst latency during signing burst | Unstalled (bounded by RTT, not hardware queue depth) | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Native signing queue delay / execution max (`local` vs `inbound`) | Within 5 s cap; local prioritised 2:1 with 4 reserved slots | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Handle reopen count on suspend/resume | `<= 1` per job, zero weaker retries | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Permit recovery after overload / cancel / expiry | `active_handshakes == 0`, `available_slots == 64`, `waiting == 0` | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
