# Post-quantum identity custody, QR scanning, and benchmark validation (#1147, #987)

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Agent implementation completion and CI / virtual / loopback rehearsals do **not** constitute physical release sign-off.
> A documented physical pass across all four device rows, the five-acquisition iPhone QR scanner pass, and the physical
> benchmark suite — followed by a separate decision ratifying or revising the provisional latency thresholds — are required
> before the first post-quantum release (Spec [#1130](https://github.com/jake-tucker/shaman/issues/1130),
> Decision [#1129](https://github.com/jake-tucker/shaman/issues/1129#issuecomment-7670386649),
> Decision [#1124](https://github.com/jake-tucker/shaman/issues/1124#issuecomment-7669457853),
> Decision [#1127](https://github.com/jake-tucker/shaman/issues/1127#issuecomment-7670248270),
> ADRs 0115–0118).

This document supersedes the pre-post-quantum P-256 hardware-identity checklist (#987). Superseded expectations — keeping
legacy P-256 pairings and relay logins across upgrade, `SHAMAN_IDENTITY_STORE=hardware`, and single-algorithm P-256 keys —
have been replaced by the clean post-quantum cutover at pairing floor `147` (ADR-0117), the four canonical strategies,
`shaman-v2-` invites, mutual TLS 1.3 (`X25519MLKEM768` only), and `unstable-2` relay proofs.

- **Phase 2 direct HTTP/3 & native QUIC signer checks**: see [phase-2-direct-http3.md](phase-2-direct-http3.md) for physical native Secure Enclave, TPM 2.0, and software-worker QUIC signing suspension, shared 64-slot admission, and suspend/resume reopen checks (`#1182`, `#1192`).

---

## 1. Separation of virtual/CI evidence from physical release sign-off

| Evidence class | What it proves | Can it sign off the release? |
| --- | --- | --- |
| **Deterministic CI & platform emulation** (`.github/workflows/build.yml`, `.github/workflows/ios.yml`) | Independent vectors for all 4 strategies; all 16 direct and carried (`unstable-2`) pair & reconnect combinations; all `unstable-2` relay proofs; pre-26 Mac (`macos-15`) hybrid coverage; required `macos-26` Secure Enclave capability probe for ML-DSA-87 & ML-DSA-65; iOS simulator ML-DSA-87 & ML-DSA-65 bridge, Keychain, and pairing; Windows KSP/DPAPI + fake CNG; Linux `swtpm` (`x86_64` & `aarch64`) sealing, parent mismatch, and recovery; bounded admission, scheduling, and recovery under fault injection. | **No.** Virtual Macs, iOS simulators, Windows runners without a TPM, and Linux `swtpm` provide API and integration evidence only. |
| **Loopback / local workload rehearsal** (`examples/pq_workload_harness.rs`) | Harness readiness, zero-failure execution of 100-repetition ordinary workloads and 64 / 256 stress workloads with genuine distributed proofs, and full resource metric collection. | **No.** Software loopback timings never ratify physical hardware latency targets. |
| **Physical release validation** (Sections 3–6 below) | Real Secure Enclave (Apple silicon macOS 26+ and iPhone), real Windows 11 TPM 2.0 + KSP/DPAPI, real Linux kernel `/dev/tpmrm0` + `systemd --user` + suspend/resume, real iPhone VisionKit terminal QR scanning, and physical-network benchmark timings. | **Yes — required before release.** Repeat affected checks whenever the implementation changes. |

---

## 2. Preparation: installed release builds & disposable channels

1. **Always use installed release builds** (`shaman`, `Shaman.app`, `shaman-relay`, and the installed Release iPhone app),
   never `cargo run`, `cargo test`, or debug builds, for physical custody checks: debug and Cargo runs quietly use software
   ML-DSA-87 in an owner-only file and never exercise release hardware selection.
2. **Never disturb everyday identities, pairings, relays, TPMs, or phones.** Run every desktop/server check on a fresh
   disposable channel and keep destructive checks (clearing a TPM, copying keys between machines) strictly in disposable
   VMs or scratch directories:

   ```sh
   # macOS / Linux — generate an isolated disposable channel and teardown commands:
   scripts/pq-physical-validation.sh channel
   ```

   ```powershell
   # Windows PowerShell — isolated disposable channel:
   $env:SHAMAN_CHANNEL = "pq-val-$(Get-Date -Format 'yyyyMMddTHHmmss')-$PID"
   Remove-Item Env:SHAMAN_IDENTITY_STORE -ErrorAction SilentlyContinue
   ```

   Tear down each disposable channel when finished:

   ```sh
   shaman server stop || true
   shaman server identity reset --yes || true
   unset SHAMAN_CHANNEL SHAMAN_IDENTITY_STORE
   ```

3. **Distinguish unavailable checks from passes.** Record every check as `passed`, `failed`, `unavailable (<reason>)`, or
   `not yet performed`. Never mark an unrun or virtual-only check as passed.

---

## 3. Physical validation matrix (all four platforms)

One physical device per platform row is the minimum. For each applicable strategy on each platform, prove **creation,
load/reopen, signing, pairing (`shaman-v2-`), `unstable-2` relay login, and reconnect after restart**.

### 3.1 Cross-platform custody, cutover, and recovery checks (every serving platform)

| # | Check | How (installed release build on disposable channel) | Status |
| ---: | --- | --- | --- |
| E1 | Local-only startup touches no hardware | Start a client and run a local session without `/serve`, `/pair`, `/connect`, or `/relay`: `shaman server status` shows no identity created yet, no hardware prompt/error appears, and logs mention no Secure Enclave or TPM. | not yet performed |
| E2 | Clean cutover retires scratch legacy state once | Seed a scratch disposable channel with pre-cutover legacy P-256 state (legacy identity, peers, remotes, relay login, ordinary session, settings). Start the new release: legacy pairings/remotes/grants/revocations/invites/local relay logins are cleared once, ordinary sessions/history/settings/relay addresses remain, identity creation is deferred to first use, and no network call is made under the legacy key. | not yet performed |
| E3 | Explicit strategy flags & `SHAMAN_IDENTITY_STORE` rules | Verify `--identity hardware`, `--identity hybrid`, and `--identity software` select only the requested strategy; verify `SHAMAN_IDENTITY_STORE=hardware` is rejected with bad command line; verify `SHAMAN_IDENTITY_STORE=system` and `=file` apply only to software alone and require explicit per-tier consent. | not yet performed |
| E4 | Unattended software refusal & exit code `6` | On a machine/VM with no usable hardware or with `--identity software` before tier consent, run an unattended serving command (no TTY): fails cleanly with exit status `6`, names the remedy, creates no key, and leaves local sessions usable. | not yet performed |
| E5 | First-use chooser, full pins & protection copy | Trigger `/serve` on a fresh channel: chooser folds probe status to one line, displays actual storage and algorithm, shows persistent protection warning only for software alone, and displays copyable full 64-hex pins in `/serve`, `shaman server identity status --json`, peer details, and remote details. | not yet performed |
| E6 | Voluntary upgrade & live rotation | From a weaker strategy (e.g. software or hybrid on a hardware-capable Mac), trigger an upgrade / live `rotate --yes` with an active peer, remote, and `unstable-2` relay login while a local turn runs: confirmation lists exact counts, live turn finishes, server PID stays unchanged, old peers/relays receive best-effort parallel withdrawal (≤ 2 s), local trust is cleared before the new marker installs, and fresh pairing & relay login succeed under the new fingerprint. | not yet performed |
| E7 | `rotate` / `reset` guardrails & permanent failure preservation | Verify `rotate` and `reset` without `--yes` print exact peer/remote/relay counts and exit nonzero without changes. Verify permanent key loss invalidates the loaded identity immediately, stops new authentication, preserves existing relationships until explicit recovery, and recovers cleanly via `reset --yes` / UI recovery. | not yet performed |

### 3.2 Apple silicon Mac on macOS 26+

Device target: physical Apple silicon Mac running macOS 26+, using Developer ID-signed and notarized bare `shaman` and
`Shaman.app`.

| # | Check | How | Status |
| ---: | --- | --- | --- |
| M1 | Secure Enclave ML-DSA-87 (default hardware) | On a fresh disposable channel, start `/serve` (or `--identity hardware`): creates `hardware` / `ML-DSA-87` in the Secure Enclave, shows `In the Secure Enclave (ML-DSA-87)`, writes strict `server-identity.json` with validated `AppleKeyEnvelope` in login keychain, completes direct & `unstable-2` relayed pairing, relay login, and reconnect after `shaman server stop` + restart. | not yet performed |
| M2 | Dedicated Apple ML-DSA-65 harness | Because ML-DSA-87 wins automatically on macOS 26+, run `scripts/pq-physical-validation.sh apple-65 --keychain` (and optionally `apple-both --keychain`): proves Secure Enclave ML-DSA-65 creation, `AppleKeyEnvelope` login keychain persistence, reopen, signing, independent `libcrux-ml-dsa` verification, fresh PQ mTLS 1.3 (`0x0905`), `unstable-2` relay login/proof, and clean Keychain teardown. | not yet performed |
| M3 | Hybrid (SE P-256 + login keychain ML-DSA-65 seed) | On a fresh disposable channel, run with `--identity hybrid`: creates hybrid key (`P-256 with ML-DSA-65`), verifies no plaintext seed file exists, completes pairing, relay login, and reconnect after restart. | not yet performed |
| M4 | Software alone (`system` and `file` tiers) | On disposable channels, grant per-tier consent and exercise `--identity software` under `SHAMAN_IDENTITY_STORE=system` (login keychain) and `=file` (owner-only file): confirm persistent software warning, pairing, relay login, and restart reconnect. | not yet performed |
| M5 | Signed CLI & `Shaman.app` helper Keychain sharing | Serve from signed bare `shaman`, stop it, serve from `Shaman.app/Contents/Helpers/shaman`, and upgrade each with a freshly signed build at the same path: all open the same login keychain item with zero Keychain prompts. | not yet performed |
| M6 | Locked login keychain over SSH (retry, no fallback) | Reboot, do not log in at the screen, connect via SSH: `/serve` and `shaman serve invite` direct the user to run `security unlock-keychain`, offer no software fallback, preserve trust, and start serving under the existing key once unlocked. | not yet performed |
| M7 | Cross-Mac blob refusal (`CryptoTokenKit -3` / `AKSError -536362989`) | Copy disposable channel data dir + login keychain envelope to a second Mac: first use classifies the refusal as permanent loss (record exact domain & code from log), makes no replacement key automatically, preserves relationships, and recovers via explicit reset/recovery. | not yet performed |
| M8 | Renamed login keychain & `launchd` login start | Verify a renamed login keychain (`login_renamed_1.keychain-db`) reports missing item with remediation and no forced reset. Verify `shaman server install` brings serving and `unstable-2` relay up across logout/login with no prompt. | not yet performed |

### 3.3 Physical iPhone (iOS 26+, redeeming-only thin client)

Device target: physical iPhone running iOS 26+ with installed Release build of Shaman (confirming zero debug/fake strings
in the Release binary).

| # | Check | How | Status |
| ---: | --- | --- | --- |
| I1 | Secure Enclave ML-DSA-87 creation, Keychain persistence & relaunch | Install Release app on fresh state, inspect This device (no key minted on passive view), pair with a serving Mac via `shaman-v2-` invite (direct LAN and `unstable-2` relay): confirms `In the Secure Enclave (ML-DSA-87)`, prompt-free signing, full 64-hex pin, survives app force-quit + relaunch and device lock/unlock, and reconnects cleanly. | not yet performed |
| I2 | Dedicated iPhone ML-DSA-65 harness | Because ML-DSA-87 wins automatically on physical iPhone, run the hosted physical-device harness (zero test overrides in Release): `xcodebuild test -project ios/Shaman.xcodeproj -scheme Shaman -destination 'id=<DEVICE_UDID>' -only-testing:ShamanTests/PostQuantumKeychainTests`. Confirms real physical Secure Enclave ML-DSA-87 and ML-DSA-65 creation, Keychain `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` non-synchronizable persistence, restart reload, `LiveCore` invite reading, signing, independent verification, and cleanup. | not yet performed |
| I3 | Guarded explicit recovery on refusal | Using a scratch/debug isolated container with a spoiled Keychain envelope, verify permanent refusal preserves device name, remotes, relays, and drafts until explicit recovery commits a verified replacement key; after commit, device name is kept, relationships/drafts are cleared, and `pair_again` guidance with lingering-authority warning is shown. | not yet performed |
| I4 | Legacy phone state retirement | On a scratch container holding legacy pre-cutover P-256 phone state, launch the new app: legacy remotes, drafts, and old Keychain item are retired cleanly once while keeping device name; fresh `shaman-v2-` pairing succeeds. | not yet performed |

### 3.4 Windows 11 with physical TPM 2.0

Device target: physical Windows 11 machine with hardware TPM 2.0 (plus a disposable Hyper-V / QEMU VM with vTPM for
destructive `Clear-Tpm` checks).

| # | Check | How | Status |
| ---: | --- | --- | --- |
| W1 | Hybrid custody (TPM 2.0 P-256 + Software KSP / DPAPI ML-DSA-65) | From an unelevated shell on a disposable channel, start `/serve`: creates hybrid identity using Platform Crypto Provider (`PCPKSP`) for P-256 and non-exportable Microsoft Software KSP for ML-DSA-65 where the Windows build supports ML-DSA (or DPAPI-protected seed otherwise — record which store was selected!). Zero UAC or silent-flag (`NTE_BAD_FLAGS`) prompts; completes pairing, `unstable-2` relay login, and reconnect after restart. | not yet performed |
| W2 | Software alone (`system` KSP/DPAPI and `file`) | On disposable channels, grant consent and exercise `--identity software` with `SHAMAN_IDENTITY_STORE=system` (verifying KSP or DPAPI store) and `=file` (ACL-restricted owner-only file): verify pairing, relay login, and restart reconnect. | not yet performed |
| W3 | Physical TPM developer smoke test | Run `cargo nextest run --locked --lib --run-ignored only -E 'test(windows_pq_hybrid_physical_tpm)'`: passes end-to-end against real `/PCPKSP` TPM 2.0 and cleans up its throwaway key afterwards. | not yet performed |
| W4 | Scheduled task login start & Win32-OpenSSH logon | With `shaman server install`, log out and back in: `InteractiveToken` / `LeastPrivilege` task serves and reconnects to relay silently. Over Win32-OpenSSH public-key logon, confirm `ERROR_NO_SUCH_LOGON_SESSION` reports remediation without offering forced reset. | not yet performed |
| W5 | Disposable vTPM clear (`Clear-Tpm`) | In a disposable VM with vTPM, create a hybrid identity, run `Clear-Tpm`, and reboot: record exact status (`NTE_BAD_KEYSET` or `TPM_20_E_INTEGRITY`), confirm permanent loss without auto-minting, trust preserved until explicit recovery, and recovery succeeds. | not yet performed |

### 3.5 Linux with physical TPM 2.0

Device target: physical Linux host with hardware TPM 2.0 (`/dev/tpmrm0`) under real `systemd --user` (plus a disposable
vTPM VM for destructive `tpm2_clear` / firmware-off checks).

| # | Check | How | Status |
| ---: | --- | --- | --- |
| L1 | Non-`tss` user permission remediation | As a user without `/dev/tpmrm0` access (`EACCES`): `/serve` leads with `sudo usermod -aG tss "$USER"` (and udev guidance for `0600 root:root`), offering software fallback beside it without silent descent. | not yet performed |
| L2 | Hybrid custody via kernel `/dev/tpmrm0` (headless, no keyring) | As a `tss` member over SSH with no D-Bus / Secret Service session, start `/serve` on a disposable channel: creates hybrid identity with P-256 in TPM and ML-DSA-65 seed sealed inline under the exact same TPM storage parent; completes pairing, `unstable-2` relay login, and reconnect after restart with no keyring prompt. | not yet performed |
| L3 | Software alone (Secret Service and file) | On disposable channels with consent, exercise `--identity software` with `SHAMAN_IDENTITY_STORE=system` (Secret Service) and `=file` (`0600` owner-only file): verify pairing, relay login, and restart reconnect. | not yet performed |
| L4 | Physical `/dev/tpmrm0` developer smoke test | Run `cargo nextest run --locked --lib --run-ignored only -E 'test(dev_tpmrm0)'`: passes on real `/dev/tpmrm0`, verifies sealed hybrid create/reload/sign, and records which storage parent (persistent SRK vs derived transient) was used. | not yet performed |
| L5 | Headless `systemd --user` lingering | Run `loginctl enable-linger "$USER"` and `shaman server install`, reboot without logging in: serving and `unstable-2` relay come up cleanly under the TPM hybrid key. | not yet performed |
| L6 | Suspend and resume survival | While serving, suspend and resume the machine: new pairings, fresh PQ mTLS handshakes, and `unstable-2` relay proofs keep signing. Record exact TPM error observed (`TPM_RC_HANDLE`, `EIO`, `ENODEV`, etc.) and confirm single handle reload with no key loss. | not yet performed |
| L7 | Disposable TPM clear / moved data dir & firmware-off | Clear a disposable TPM (`tpm2_clear`) or copy data dir to another host: first use reports `TPM_RC_INTEGRITY` as permanent loss, mints no key automatically, and explicit recovery succeeds. Turn TPM off in firmware: reports unavailable without offering forced reset, and serves under the existing key once TPM is re-enabled. | not yet performed |

---

## 4. Physical iPhone terminal QR scanner validation (#1127, #1142)

Automated software decoding (`rqrr`, simulated glyph-gap raster, Core Image `CIDetector`) does **not** substitute for the
physical iPhone VisionKit scanner against a real terminal.

### 4.1 Synthetic scan fixtures (zero real secrets)

Generated deterministically via `scripts/pq-physical-validation.sh qr-fixtures` (source:
`crates/shaman-tui/examples/invite_qr_fixtures.rs`; full details in [1142-qr-scanner-fixtures.md](1142-qr-scanner-fixtures.md)):

| # | Fixture | Hostname & offered ways | Bytes | Chars | Symbol | Cells (with caption) | Expected 80 × 24 behaviour |
| ---: | --- | --- | ---: | ---: | --- | ---: | --- |
| 1 | LAN + relay | `office-workstation`, `192.168.1.20:7777`, `https://relay.example.com` | 110 | 186 | 6-L (41 mod) | 45 × 24 | Fits and scans |
| 2 | LAN only | `desk`, `192.168.1.20:7777` | 77 | 134 | 5-L (37 mod) | 41 × 22 | Fits and scans |
| 3 | Multi-address | `office-workstation`, 3 IPv4 + 1 IPv6 + `https://relay.example.com` | 146 | 244 | 8-L (49 mod) | 53 × 28 | Shows required size (`53 × 28`) + copy fallback; enlarge to ≥ 80 × 28 |
| 4 | Above QR capacity | Multi-address + 15 long relays | 3,467 | 5,558 | Beyond 40-L | Copy only | Shows capacity fallback + `c` copies all 5,558 chars |

### 4.2 Five-acquisition physical scanner protocol

1. Run software sanity check first: `scripts/pq-physical-validation.sh qr-fixtures --report`.
2. Open a real terminal sized to **80 × 24** and launch `scripts/pq-physical-validation.sh qr-fixtures`.
3. Using the **installed Release iPhone app's scanner**:
   - **Fixture 1 (`LAN + relay`, 45 × 24)** at 80 × 24: perform **5 fresh acquisitions**, pointing the phone away between
     attempts, with no zoom or manual adjustment. Require **5/5 exact reads** matching `office-workstation`, full pin
     `9cd6556dbc60a710d378a3011d01d7ed1579705742bce1dc9daaac79dfe006b0`, and both ways.
   - **Fixture 2 (`LAN only`, 41 × 22)** at 80 × 24: perform **5 fresh acquisitions** under the same rules. Require **5/5
     exact reads** matching `desk` and the LAN way.
   - **Fixture 3 (`Multi-address`, 53 × 28)**: first confirm at **80 × 24** that the required size (`53 × 28`) and copy
     fallback are shown and `c` copies the exact 244-char string; then enlarge the terminal to at least **80 × 28** and
     perform **5 fresh acquisitions**, requiring **5/5 exact reads** with all 5 ways.
   - **Fixture 4 (`Above QR capacity`, 5,558 chars)**: confirm copy fallback appears and `c` copies all 5,558 characters.
4. Repeat with a second terminal emulator or font where available. Record all setups, latencies, and any misses in Section 6.

---

## 5. Physical benchmark & stress protocol and ratification checkpoint (#1124, #1129)

Measure every physical platform row in its actual role and supported strategies (each serving platform as burst
destination; physical iPhone as peer). Use existing logins, a healthy controlled network, and **simultaneous starts**.
Time from the first attempt until the paired connection is usable, **including retries**, taking the **last usable
connection** per burst.

### 5.1 Required workloads & provisional targets

| Workload | Category | Repetitions | Failures allowed | Provisional p95 target |
| --- | --- | ---: | ---: | --- |
| One direct LAN reconnect | Ordinary | 100 | **0** | `< 500 ms` (provisional) |
| Ten direct LAN reconnects to one server | Ordinary | 100 | **0** | `< 2,000 ms` (provisional) |
| Ten carried (`unstable-2` relay) reconnects to one server | Ordinary | 100 | **0** | `< 5,000 ms` (provisional) |
| 64 distributed carried (`unstable-2` relay) reconnects across multiple serving machines & accounts within limits (genuine proofs) | Ordinary | 100 | **0** | `< 5,000 ms` (provisional) |
| 64 reconnects to one serving machine (with live established traffic + recovery) | Stress | ≥ 1 | Report explicitly | No latency gate; verify boundedness, live traffic & recovery |
| 256 distributed carried (`unstable-2` relay) reconnects across multiple serving machines & accounts (genuine proofs + recovery) | Stress | ≥ 1 | Report explicitly | No latency gate; verify boundedness & recovery |

### 5.2 Required metrics for every workload

Record all of the following (keeping **relay proof verification** strictly separated from **endpoint signing**):

- **Completion timings**: `p50`, `p95`, `p99`, `worst` (`max`), `min`, `mean` (last usable connection per burst, including retries), plus `failed_reconnects` and `retries`.
- **Queue, signing & verification timings**: serving/client signing `queue_delay_max` & `execution_duration_max` (`local` vs `inbound`), relay `verification_queue_delay_max` & `verification_duration_max`.
- **Admission & flight sizes**: `peak_active_handshakes`, `established`, `shed`, `timed_out`, `refused_auth`, `cancelled`, `server_flight_bytes_max`, `client_flight_bytes_max`.
- **Relay verification & joins**: `verifications_submitted`, `verifications_succeeded`, `verifications_invalid_proof`, `verifications_shed`, `verifications_timed_out`, `peak_active_verifications`, `peak_waiting_verifications`, `joins_succeeded`, `joins_busy_destination`, `joins_account_capped`, `peak_active_joins`.
- **Process resource usage**: CPU (`user_cpu_ms` + `system_cpu_ms`), RSS / process-wide peak memory (`rss_before_bytes`, `rss_after_bytes`, `process_peak_rss_bytes` — invoke one workload per process when measuring isolated peak RSS), threads (`threads_before` → `threads_after`), open FDs / handles (`open_fds_before` → `open_fds_after`).
- **Live traffic & recovery**: `established_traffic_succeeded`, `established_traffic_failed`, `recovery_duration_ms`, `trust_records_intact`.

### 5.3 Single-host loopback rehearsal vs physical multi-host benchmark collection

**Loopback rehearsal & relay-verification sizing (`pq_workload_harness`)**:
The built-in harness (`examples/pq_workload_harness.rs`) runs single-host loopback workloads with genuine PQ mTLS 1.3
and `unstable-2` relay proofs — using single-thread hardware scheduling (`ScheduledSigner::try_spawn_hardware`) for
`hardware-87`, `hardware-65`, and `hybrid` strategies and multi-worker software scheduling for `software-87` — to
rehearse collection, check zero-failure bursts, exercise live established traffic and recovery during both `64` and
`256` stresses, and size relay proof verification capacity. It does **not** substitute for physical multi-host
measurements.

```sh
# Full 100-repetition ordinary + 64/256 stress loopback rehearsal (default strategy software-87):
scripts/pq-physical-validation.sh workloads --workload all --reps 100

# Sweep all four canonical strategies (JSON output for archiving):
scripts/pq-physical-validation.sh workloads --workload all --strategy all --reps 100 --json > pq-workloads.json

# Tune relay proof verification concurrency/queue when sizing relay capacity:
scripts/pq-physical-validation.sh workloads --workload sixty-four-distributed-carried \
  --reps 100 --relay-verifications-at-once 64 --relay-verification-queue 64
```

**Physical multi-host / LAN / relay benchmark collection (required for release ratification)**:
For Section 6.4 sign-off and threshold ratification, run installed release builds (`shaman`, `shaman-relay`, and the
installed Release iPhone app) across real physical machines on a controlled LAN and against a real deployed
`shaman-relay` (behind its production TLS terminator):

1. Measure each serving platform row (Apple silicon Mac on macOS 26+, Windows 11 with physical TPM 2.0, Linux with
   physical TPM 2.0) as the burst destination under its real hardware / hybrid / software keys, and measure a physical
   iPhone as a peer over LAN and relay.
2. For `64 distributed carried` and `256 distributed carried`, run multiple independent load-generator processes,
   independent identities, multiple serving processes, and multiple relay accounts within relay limits so relay CPU
   verification is measured independently from any single machine's hardware signing thread.
3. Capture every metric in Section 5.2 (timing from simultaneous start to last usable connection including retries, plus
   per-process CPU, RSS, threads, open FDs/handles, flight bytes, signing vs relay verification delays, and recovery)
   and record all physical hardware/network metadata in Section 6.4.

### 5.4 Threshold ratification checkpoint (required before release)

Security, correctness, bounded resource use, local/established progress, and automatic recovery are **unconditional**
release gates. The p95 latency targets in Section 5.1 remain **provisional** until physical measurements are recorded in
Section 6. Investigate any missed target, use the distributed relay evidence to ratify or resize relay verification
capacity, and record a separate ratification decision before shipping.

---

## 6. Physical release validation results template

Copy and fill every table below during the physical release validation pass. Do **not** mix virtual/CI/rehearsal data into
these tables.

### 6.1 Run metadata & CI evidence

| Field | Value |
| --- | --- |
| Validation date (UTC) | `not yet performed` |
| Commit SHA | `not yet performed` |
| Shaman version & build provenance | `not yet performed` |
| Relay version & TLS terminator | `not yet performed` |
| CI workflow run (`build.yml`, incl. `macos-26` probe, `macos-15`, Windows KSP/DPAPI, Linux `swtpm` x86_64 & aarch64) | `not yet performed` |
| CI workflow run (`ios.yml`, simulator ML-DSA-87 & ML-DSA-65 bridge, Keychain & pairing) | `not yet performed` |
| Ratification decision link (latency thresholds & relay verification sizing) | `not yet performed` |

### 6.2 Physical hardware inventory & custody results

| Platform row | Device / CPU | OS & build | Firmware / TPM / Secure Enclave | Network conditions | Checks run (IDs) | Outcome (`pass` / `fail` / `unavailable`) | Observations |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Apple silicon Mac (macOS 26+) | — | — | — | — | E1–E7, M1–M8 | `not yet performed` | — |
| Physical iPhone (iOS 26+) | — | — | — | — | I1–I4 | `not yet performed` | — |
| Windows 11 (physical TPM 2.0) | — | — | — | — | E1–E7, W1–W5 | `not yet performed` | — |
| Linux (physical TPM 2.0) | — | — | — | — | E1–E7, L1–L7 | `not yet performed` | — |

### 6.3 Physical iPhone QR scanner results (five-acquisition protocol)

| Terminal emulator | Font & size | Display scaling | Window size | Phone model & iOS | Fixture 1 (5/5) | Fixture 2 (5/5) | Fixture 3 (80×24 fallback + ≥80×28 5/5) | Fixture 4 (copy 5,558 chars) | Latencies / misses / observations |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Primary terminal | — | — | 80 × 24 (enlarged for #3) | — | `not yet performed` | `not yet performed` | `not yet performed` | `not yet performed` | — |
| Secondary terminal / font | — | — | 80 × 24 (enlarged for #3) | — | `not yet performed` | `not yet performed` | `not yet performed` | `not yet performed` | — |

### 6.4 Physical benchmark & stress results

| Date & commit | Platform / role & hardware | Network | Workload | Strategy | Reps × Burst | Failed | Retries | p50 / p95 / p99 / Worst (ms) | Srv / Cli flight (B) | Sign / Relay verify max (ms) | CPU u+s (ms) | Peak RSS (MiB) | Threads / FDs | Live traffic / Recovery (ms) | Observations |
| --- | --- | --- | --- | --- | --- | ---: | ---: | --- | --- | --- | ---: | ---: | --- | --- | --- |
| — | — | — | One direct LAN | — | 100 × 1 | — | — | `not yet performed` | — | — | — | — | — | — | — |
| — | — | — | Ten direct LAN | — | 100 × 10 | — | — | `not yet performed` | — | — | — | — | — | — | — |
| — | — | — | Ten carried (1 server) | — | 100 × 10 | — | — | `not yet performed` | — | — | — | — | — | — | — |
| — | — | — | 64 distributed carried | — | 100 × 64 | — | — | `not yet performed` | — | — | — | — | — | — | — |
| — | — | — | Stress 64 (1 server) | — | 1 × 64 | — | — | `not yet performed` | — | — | — | — | — | — | — |
| — | — | — | Stress 256 distributed | — | 1 × 256 | — | — | `not yet performed` | — | — | — | — | — | — | — |

---

## 7. Virtual / CI and local rehearsal log (non-sign-off)

> Entries in this section are **virtual, CI, or local loopback rehearsal evidence only**. They do not satisfy Section 6
> physical release sign-off.

### 7.1 Historical pre-cutover CI observations (superseded by post-quantum cutover at floor 147)

- 2026-12-06 (commit `37d82d55`, CI run `47659610931`): pre-PQ `macos-15` Secure Enclave P-256 tests + linkage check and
  Linux `swtpm` (`ubuntu-24.04` & `ubuntu-24.04-arm`) tests passed. Superseded by post-quantum matrix checks in
  `.github/workflows/build.yml` (`macos-15` hybrid, `macos-26` Secure Enclave ML-DSA-87/65 probe, Windows KSP/DPAPI,
  Linux `swtpm` hybrid sealing/parent-mismatch/recovery, 16-combination direct & carried matrix, and `unstable-2` proofs).

### 7.2 Post-quantum harness rehearsal (#1147, non-sign-off)

Recorded 2026-12-14 on a local development Apple silicon Mac (`macOS 27.2.1 26B131`, `aarch64`, 10 cores, Xcode/SDK `27.2`,
loopback/in-memory harness — **NOT physical release sign-off**).

#### Unavailable physical checks during agent rehearsal

- Physical installed Release binary + Developer ID-signed/notarized macOS Keychain sharing, SSH locked-keychain, cross-Mac refusal, renamed keychain, and `launchd` checks (`E1–E7`, `M1–M8`): **not yet performed** (requires installed signed Release builds and a second Mac).
- Physical iPhone (iOS 26+) Release app custody, Keychain persistence, physical ML-DSA-65 `xcodebuild` device run, and five-acquisition VisionKit terminal QR scanner pass (`I1–I4`, Section 4.2): **not yet performed** (no physical iPhone attached).
- Physical Windows 11 with hardware TPM 2.0 & disposable Hyper-V/QEMU vTPM (`W1–W5`): **unavailable in this environment** (macOS host).
- Physical Linux with hardware `/dev/tpmrm0`, `systemd --user` lingering, and suspend/resume (`L1–L7`): **unavailable in this environment** (macOS host).
- Multi-host physical LAN & physical hardware benchmark ratification (Section 6.4): **not yet performed** (loopback rehearsal only; latency thresholds remain provisional).

#### Local rehearsal outcomes

1. **Synthetic Compact QR fixtures** (`scripts/pq-physical-validation.sh qr-fixtures --report`):
   - Fixture 1 (`LAN + relay`, 110 B / 186 chars, 41 modules, `45 × 24` cells): software decode exact.
   - Fixture 2 (`LAN only`, 77 B / 134 chars, 37 modules, `41 × 22` cells): software decode exact.
   - Fixture 3 (`Multi-address`, 146 B / 244 chars, 49 modules, `53 × 28` cells): software decode exact.
   - Fixture 4 (`Above QR capacity`, 3,467 B / 5,558 chars): copy-only fallback confirmed.
2. **Apple Secure Enclave capability probe & ML-DSA-65/87 harness** (`scripts/pq-physical-validation.sh apple-probe` and `apple-both`, `keychain=false` in-memory store):
   - `P-256`: `supported` (create 42 ms, reopen 0 ms, sign 7 ms, independently verified).
   - `ML-DSA-87`: `supported` (create 13–21 ms, reopen 0–1 ms, sign 14–27 ms, independently verified via `libcrux-ml-dsa`, fresh PQ mTLS 1.3 + `unstable-2` relay proof passed).
   - `ML-DSA-65`: `supported` (create 5–25 ms, reopen 0–1 ms, sign 13–32 ms, independently verified via `libcrux-ml-dsa`, fresh PQ mTLS 1.3 `0x0905` + `unstable-2` relay proof passed).
3. **Full 100-repetition ordinary + 64 / 256 stress loopback rehearsal** (`cargo run --locked --example pq_workload_harness -- --workload all --reps 100`, `software-ml-dsa-87`):

   | Workload | Reps × Burst | Failed | Retries | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Srv flight (B) | CPU u+s (ms) | Peak RSS (MiB) | Threads | FDs | Relay verify ok/shed | Recovery (ms) |
   | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- | ---: |
   | `one-direct-lan` | 100 × 1 | 0 | 0 | 2.4 | 4.5 | 5.4 | 5.8 | 8,757 | 244 | 15.5 | 11→24 | 17→17 | — | — |
   | `ten-direct-lan` | 100 × 10 | 0 | 0 | 3.7 | 4.6 | 5.1 | 11.4 | 8,757 | 1,782 | 26.3 | 14→61 | 17→17 | — | — |
   | `ten-carried-one-server` | 100 × 10 | 0 | 0 | 10.3 | 16.1 | 16.9 | 17.9 | 8,757 | 5,151 | 43.3 | 46→60 | 23→23 | 2,012 / 0 | — |
   | `sixty-four-distributed-carried` | 100 × 64 | 0 | 0 | 54.6 | 75.3 | 78.4 | 79.3 | 8,757 | 31,327 | 152.9 | 116→262 | 37→37 | 12,880 / 0 | — |
   | `stress-64-one-server` | 1 × 64 | 0 | 0 | 16.3 | 16.3 | 16.3 | 16.3 | 8,757 | 124 | 152.9 | 103→175 | 19→17 | — | 1.6 |
   | `stress-256-distributed` | 1 × 256 | 0 | 0 | 209.9 | 209.9 | 209.9 | 209.9 | 8,757 | 1,290 | 341.6 | 390→716 | 53→53 | 802 / 0 | 4.9 |

4. **All-four-strategy 5-rep sweep** (`--workload all --strategy all --reps 5`): zero failed reconnects across all 24 strategy × workload cells, measured server TLS flight sizes `8,757 B` (`hardware-ml-dsa-87` / `software-ml-dsa-87`), `6,799 B` (`hardware-ml-dsa-65`), and `6,935 B` (`hybrid-p256-ml-dsa-65`); all trust records and handshake slots remained intact after every burst including jittered-backoff retries under `stress-256-distributed`.
