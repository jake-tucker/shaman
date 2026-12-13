# Issue #1131: Post-quantum identity dependencies, advisory review, and binary sizes

Recorded on 2026-12-13 for [issue #1131](https://github.com/jake-tucker/shaman/issues/1131) (part of [Spec #1130](https://github.com/jake-tucker/shaman/issues/1130), ADR-0115).

## Pinned dependency alignment

- `libcrux-ml-dsa` pinned to `=0.0.13` (`default-features = false`, features `["mldsa65", "mldsa87"]`) in `crates/shaman-identity/Cargo.toml`.
- `libcrux-ml-kem` pinned to `=0.0.13` (`default-features = false`, features `["mlkem768"]`) in `crates/shaman-tls/Cargo.toml`.
- Verified via `cargo tree -p shaman-identity -p shaman-tls -i libcrux-sha3` that both crates share a single `libcrux-sha3 v0.0.13` (plus single `libcrux-intrinsics v0.0.11`, `libcrux-platform v0.0.5`, `libcrux-secrets v0.0.9`) with zero duplicate `libcrux-*` versions.
- `rustls` updated from `0.23.47` to `0.23.49` across the workspace (`Cargo.toml`, `crates/shaman-tls`, `crates/shaman-pairing`, `crates/shaman-relay`).
- `rustls-webpki` resolved to `0.103.17` (up from `0.103.14`), and `shaman-tls` constructs its `CryptoProvider` explicitly with `ring` and `rustls-webpki` (`RING_SIG_ALGS` + `RingBackend`) instead of calling the deprecated `rustls::crypto::ring::default_provider()`.

## Advisory review (as of 2026-12-13)

| Crate | Pinned / resolved version | Advisories reviewed | Status |
|---|---|---|---|
| `libcrux-ml-dsa` | `=0.0.13` | `RUSTSEC-2026-0076` (<= 0.0.7, hint-count panic), `RUSTSEC-2026-0077` (<= 0.0.7, signer response norm check), `RUSTSEC-2026-0125` / `GHSA-fhvh-vw7h-9xf3` (< 0.0.9, AVX2 `use_hint` edge case) | All fixed prior to `0.0.13`; no open advisories on `0.0.13`. Because `libcrux-ml-dsa` does not zeroize signing keys on drop, `shaman-identity` wraps `MLDSA65SigningKey` and `MLDSA87SigningKey` in explicit `Drop` zeroizers and wipes temporary seeds and signing randomness. |
| `libcrux-ml-kem` | `=0.0.13` | `RUSTSEC-2026-0331` (< 0.0.10, malformed key deserialization panic) | Fixed prior to `0.0.13`; no open advisories on `0.0.13`. |
| `libcrux-sha3` | `0.0.13` | `RUSTSEC-2026-0074` (incremental portable SHAKE XOF bug in early pre-releases) | Fixed prior to `0.0.13`; single shared version across ML-KEM and ML-DSA. |
| `rustls` | `0.23.49` | `RUSTSEC-2026-0346` (Debug session secret exposure), `RUSTSEC-2026-0347` (ECH buffered data), `RUSTSEC-2026-0348` (Brotli allocation DoS), `RUSTSEC-2026-0349` (ServerHello classical downgrade steering) | All fixed in `0.23.46+`; `0.23.49` is past every affected release, and `shaman-tls` constructs its provider explicitly without the deprecated `ring::default_provider()`. |
| `rustls-webpki` | `0.103.17` | `RUSTSEC-2026-0382` / `CVE-2026-111943` (< 0.103.16, distrusted eMudhra intermediate CA) | Fixed in `0.103.16+`; resolved to `0.103.17` (baseline lockfile was `0.103.14`). |

Note: `libcrux-ml-dsa` remains a pre-release (`0.0.x`) crate with partial formal verification, accepted per ADR-0115 and #1106 behind the replaceable `shaman-identity` facade.

## Release binary size comparison (`aarch64-apple-darwin`, `--release`)

Baseline commit: `9722aa689` (`rustls 0.23.47`, `rustls-webpki 0.103.14`, `libcrux-ml-kem 0.0.12`, `libcrux-sha3 0.0.12`, no `shaman-identity`).

### Staged workspace binaries (before protocol cutover)

| Binary | Baseline (bytes) | Updated (bytes) | Delta |
|---|---:|---:|---:|
| `shaman` (unstripped) | 116,561,872 | 116,606,384 | +44,512 (+43.5 KiB) |
| `shaman` (stripped) | 86,294,376 | 86,328,920 | +34,544 (+33.7 KiB) |
| `shaman-relay` (unstripped) | 15,057,920 | 15,102,592 | +44,672 (+43.6 KiB) |
| `shaman-relay` (stripped) | 11,424,152 | 11,458,360 | +34,208 (+33.4 KiB) |

### Active-linkage footprint of `shaman-identity`

Because `shaman-identity` is staged per Spec #1130 ("Delivery boundary") and not yet invoked on production paths until #1138/#1139/#1146, dead-code elimination removes unused `libcrux-ml-dsa` code from `shaman` and `shaman-relay` above. Compiling a standalone `-O` probe binary calling `shaman-identity` across ML-DSA-65, ML-DSA-87, composite signing/verification, and BLAKE3 fingerprinting measures the upper-bound active-linkage cost:

| Probe binary | Empty `main` (bytes) | Calling `shaman-identity` (bytes) | Delta |
|---|---:|---:|---:|
| Unstripped (`-O`) | 473,240 | 1,054,760 | +581,520 (+567.9 KiB, includes `ring`, `blake3`, `libcrux-sha3`) |
| Stripped (`-O`) | 343,408 | 893,120 | +549,712 (+536.8 KiB, includes `ring`, `blake3`, `libcrux-sha3`) |

Because `shaman`, `shaman-relay`, and `shaman-thin-client` already link `ring`, `blake3`, and `libcrux-sha3` (via `shaman-tls`), the net incremental cost of `shaman-identity` + `libcrux-ml-dsa` once actively wired at cutover is ~350–400 KiB stripped (consistent with #1106's ~347 KiB estimate).
