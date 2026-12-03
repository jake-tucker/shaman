# macOS Secure Enclave signing mechanics for bare CLI and app-carried `shaman`

Research for [#975](https://github.com/jake-tucker/shaman/issues/975), part of map
[#974](https://github.com/jake-tucker/shaman/issues/974) and blocking design tickets
[#978](https://github.com/jake-tucker/shaman/issues/978) and
[#979](https://github.com/jake-tucker/shaman/issues/979).

- **Primary sources inspected (2026-12-03):**
  - Repository files on `jake-tucker/shaman`:
    - `src/serving/identity.rs`, `src/serving/identity_store.rs`,
      `src/serving/identity_store/login_keychain.rs`, `src/login_start/launchd.rs`,
      `crates/shaman-pairing/src/signer.rs`, `ios/ShamanUI/Sources/ShamanUI/IdentityKey.swift`,
      `.github/workflows/build.yml`, `scripts/package-desktop.sh`,
      `crates/shaman-desktop/macos/minimum-version.sh`, `Cargo.toml`, `rust-toolchain.toml`,
      `docs/adr/0050-*`, `docs/adr/0063-*`, `docs/adr/0081-*`, `docs/adr/0083-*`.
  - macOS SDK headers & interfaces on host (`Xcode.app` `MacOSX.sdk` / macOS 27.2, Swift 6.4.2):
    - `CryptoKit.framework/Versions/A/Modules/CryptoKit.swiftmodule/arm64e-apple-macos.swiftinterface`
    - `Security.framework/Headers/{SecItem.h,SecKey.h,SecAccessControl.h,SecKeychain.h}`
    - `Security.framework/Versions/A/Security.tbd`
    - `CryptoTokenKit.framework/Headers/TKError.h`
  - Apple official documentation (all URLs verified live):
    - [TN3137: On Mac keychain APIs and implementations](https://developer.apple.com/documentation/technotes/tn3137-on-mac-keychains) (full DocC JSON inspected, including the 2026-09-24 revision)
    - [TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles) (full DocC JSON inspected)
    - [TN3127: Inside Code Signing: Requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements)
    - [CryptoKit `SecureEnclave`](https://developer.apple.com/documentation/cryptokit/secureenclave),
      [`SecureEnclave.isAvailable`](https://developer.apple.com/documentation/cryptokit/secureenclave/isavailable),
      [`SecureEnclave.P256.Signing.PrivateKey`](https://developer.apple.com/documentation/cryptokit/secureenclave/p256/signing/privatekey), and
      [Storing CryptoKit Keys in the Keychain](https://developer.apple.com/documentation/cryptokit/storing-cryptokit-keys-in-the-keychain)
    - [Protecting keys with the Secure Enclave](https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave),
      [`kSecUseDataProtectionKeychain`](https://developer.apple.com/documentation/security/ksecusedataprotectionkeychain),
      [`SecKeyCreateRandomKey(_:_:)`](https://developer.apple.com/documentation/security/seckeycreaterandomkey(_:_:)),
      [`SecKeyCreateWithData(_:_:_:)`](https://developer.apple.com/documentation/security/seckeycreatewithdata(_:_:_:)),
      [`SecKeyCopyExternalRepresentation(_:_:)`](https://developer.apple.com/documentation/security/seckeycopyexternalrepresentation(_:_:)),
      [`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`](https://developer.apple.com/documentation/security/ksecattraccessibleafterfirstunlockthisdeviceonly),
      [Hardened Runtime](https://developer.apple.com/documentation/security/hardened-runtime), and
      [Notarizing macOS software before distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)
    - [CryptoTokenKit `TKError.Code`](https://developer.apple.com/documentation/cryptotokenkit/tkerror/code)
    - Apple Platform Security Guide:
      [Secure Enclave](https://support.apple.com/guide/security/secure-enclave-sec59b0b31ff/web) and
      [Keybags for Data Protection](https://support.apple.com/guide/security/keybags-for-data-protection-sec6483d5760/web)
  - GitHub Actions runner image specification:
    - [`actions/runner-images` `macos-15-arm64-Readme.md`](https://github.com/actions/runner-images/blob/main/images/macos/macos-15-arm64-Readme.md) (OS 15.8.2, default Xcode 16.4, CLT 16.4)
  - Empirical verification on host hardware:
    - Apple M1 Max (`MacBookPro18,2`, `arm64`), macOS 27.2.1 (`26B131`), Apple Swift 6.4.2, Rust 1.99.1 (`aarch64-apple-darwin`, default `MACOSX_DEPLOYMENT_TARGET=11.0`).
    - All temporary test binaries, staticlibs, and throwaway file-based keychains ran in `/tmp` and were deleted on exit; the user's real login keychain was untouched.

---

## Surprises and blockers (heaviest first)

1. **`SecureEnclave.P256.Signing.PrivateKey(dataRepresentation:)` does NOT talk to the Secure Enclave — a foreign Mac's blob succeeds at load time and fails only on the first `signature(for:)` call.**
   Empirically verified: `init(dataRepresentation:)` takes ~0.14 ms and only parses the outer ASN.1 DER TLV structure in userspace (extracting the cleartext 65-byte uncompressed public key embedded at bytes `40..<105`). Flipping bits in the wrapped private key payload (`flippedMid` / `flippedEnd`) **succeeds** at `init(dataRepresentation:)` and returns the original public key (which still matches `server-identity.json`'s fingerprint!). The Secure Enclave rejects it only on the first `signature(for:)` call with `NSError(domain: "CryptoTokenKit", code: -3)` (`TKErrorCodeCorruptedData`) carrying `userInfo["AKSError"] = -536362989` (`0xE007C013`).
   - **Design consequence for #979:** Any hardware-key load path MUST perform a real signing operation (which Shaman's `IdentityMaterial::minted` already does when self-signing the identity certificate) before treating a loaded key as usable, and must classify signing-time `CryptoTokenKit` / `AKSError` failures as "chip refused this blob", not only `init(dataRepresentation:)` failures.
   - **Bonus CryptoKit quirk discovered:** Flipping a bit inside the cleartext 65-byte public key embedded in `dataRepresentation` (so the point is off-curve) triggers an internal `try!` inside Apple's `CryptoKit/SEP_P256.swift:64` and **aborts the process (`SIGTRAP`)** rather than throwing! A real foreign Mac's blob has a valid on-curve public key and will never trigger this, and blobs come from the ACL-protected login keychain, not untrusted input — still, Shaman should never pass arbitrary untrusted bytes to `init(dataRepresentation:)`.

2. **`dataRepresentation` is hardware-bound, NOT process-bound — storing it in `LoginKeychain` is essential to prevent same-user signing oracles.**
   Empirically verified: a completely separate hardened-runtime bare Mach-O binary (`ai.shaman.probe.b`, distinct binary and code-signing identifier) loaded the `dataRepresentation` file produced by `ai.shaman.probe.a` and **successfully signed with it**. The Secure Enclave itself enforces hardware non-extractability (private key never enters CPU memory; blob is useless on any other Mac), while the file-based `LoginKeychain` ACL (`ai.shaman.cli` + Team ID designated requirement) is what stops other same-user processes (such as an agent's shell) from reading the blob and turning the local Secure Enclave into a signing oracle.

3. **`dataRepresentation` is NOT a fixed 324 bytes.**
   Empirically verified:
   - Default `SecureEnclave.P256.Signing.PrivateKey()` (`SecAccessControl` flags `[]`) produces a **284-byte** blob.
   - `SecureEnclave.P256.Signing.PrivateKey(accessControl:)` with `[.privateKeyUsage]` produces a **324-byte** blob (the extra 40 bytes encode the `od` access-control constraint in the DER blob).
   - Treat `dataRepresentation` as an opaque variable-length `Vec<u8>` (e.g., allocate a generous FFI output buffer such as 4096 bytes or heap-return it).

4. **`SecKeyCreateRandomKey` with `kSecUseDataProtectionKeychain: false` silently downgrades to an extractable software key, while omitting it fails with `-34018` (`errSecMissingEntitlement`).**
   Empirically verified:
   - `SecKeyCreateRandomKey` + `kSecAttrTokenIDSecureEnclave` + `kSecAttrIsPermanent: true` (with `kSecUseDataProtectionKeychain` omitted or `true`) fails on a bare Mach-O binary with `OSStatus -34018` (`errSecMissingEntitlement`).
   - Passing `kSecUseDataProtectionKeychain: false` with `kSecAttrIsPermanent: true` **silently ignores `kSecAttrTokenIDSecureEnclave`** and creates an extractable software P-256 key (`extr = 1`, `SecKeyCopyExternalRepresentation` returns 97 bytes of raw key material) in the file-based login keychain!
   - The ephemeral-key workaround (`kSecAttrIsPermanent: false`, reading `"toid"` from `SecKeyCopyAttributes`, and reloading via `SecKeyCreateWithData`) works on macOS 27.2 today, **but relies on private, undocumented SPI** (`_kSecAttrTokenOID` is exported in `Security.tbd` but absent from all public SDK headers, and `SecKey.h` documents `SecKeyCreateWithData` only for raw RSA / ANSI X9.63 EC keys, not Secure Enclave token OIDs). **Use CryptoKit via a small Swift staticlib instead.**

5. **Linking a `swiftc`-compiled staticlib targeting `arm64-apple-macos11.0` requires passing Swift's toolchain `runtimeLibraryPaths` to Cargo, after which the output binary has zero `LC_RPATH` entries and only +23 KB overhead under `--profile dist`.**
   Empirically verified: targeting macOS 11.0 causes `swiftc` to emit `LC_LINKER_OPTION` auto-link directives for `-lswiftCompatibility56`, `-lswiftCompatibilityConcurrency`, and `-lswiftCompatibilityPacks` (static `.a` archives living in `<Xcode-or-CLT>/usr/lib/swift/macosx/`). Without that `-L` search path, `ld` fails with undefined `__swift_FORCE_LOAD_$_swiftCompatibility56`. Querying `xcrun swiftc -target arm64-apple-macos11.0 -print-target-info` yields `paths.runtimeLibraryPaths` portably for both Xcode.app and Command Line Tools installs. Once linked, the resulting `--profile dist` (`lto = "fat"`, `strip = true`, `codegen-units = 1`) binary has **zero `LC_RPATH`s**, links only `/System/Library/Frameworks/*` and `/usr/lib/swift/libswift*.dylib` (dyld shared cache), adds **~23 KB** total binary size, and passes `codesign --options runtime`.

6. **The Secure Enclave strictly serializes P-256 signing at ~147 sigs/sec (~6.9 ms/sign) on Apple M1 Max.**
   Empirically verified across 1,240 concurrent signatures on a single shared `SecureEnclave.P256.Signing.PrivateKey` (Swift 6 `Sendable`, 1–16 threads): **zero errors, zero invalid signatures**, flat aggregate throughput (~147 sigs/sec), and linear p50 latency scaling (`6.9 ms` at 1 thread → `13.5 ms` at 2 → `27.0 ms` at 4 → `54.1 ms` at 8 → `108.5 ms` at 16). Under a burst of simultaneous TLS 1.3 handshakes, synchronous `rustls::sign::Signer::sign` calls would block Tokio worker threads for 50–110 ms each — a direct input to #978.

---

## 1. CryptoKit `dataRepresentation` in `LoginKeychain` vs Data Protection Keychain

### Why Data Protection Keychain (`kSecUseDataProtectionKeychain`) is incompatible with Shaman's single-binary model

Per Apple's [TN3137: On Mac keychain APIs and implementations](https://developer.apple.com/documentation/technotes/tn3137-on-mac-keychains) and [TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles):

- The Data Protection Keychain uses **keychain access groups** derived from code-signing entitlements (`keychain-access-groups`, `com.apple.application-identifier`, or `com.apple.security.application-groups`).
- `keychain-access-groups` and `com.apple.application-identifier` are **restricted entitlements** on macOS. Per TN3125:
  > "In contrast, restricted entitlements must be authorized by a provisioning profile."
  > "Some macOS products, like daemons and command-line tools, ship as a standalone executable. A standalone executable can't claim a restricted entitlement because there's no place to embed the provisioning profile that authorizes that claim."
- **AMFI enforcement:** If a bare Mach-O executable claims a restricted entitlement without an embedded provisioning profile in a bundle (`Contents/embedded.provisionprofile`), AMFI kills the process on launch (`SIGKILL` / Code Signature Invalid). If it omits the entitlement and calls `SecItemAdd` with `kSecUseDataProtectionKeychain: true`, `secd` rejects the call with **`OSStatus -34018` (`errSecMissingEntitlement`)** — verified empirically on this Mac.
- **Impact on Shaman's binary layout (ADR-0050 & ADR-0083):**
  - Bare `shaman` (installed via `install.sh` / Homebrew / `.tar.gz`) is a standalone Mach-O executable signed as `ai.shaman.cli` with `--options runtime --timestamp` and zero entitlements (`.github/workflows/build.yml:353`).
  - `Shaman.app/Contents/Helpers/shaman` (`scripts/package-desktop.sh:365,384`) is copied **byte-for-byte untouched** from the bare release binary and is itself a standalone Mach-O helper (not a nested `.app` bundle). Even if wrapped in a dummy `.app`, that would break ADR-0083's single-signed-binary invariant and still wouldn't work for the bare CLI tarball.

### How CryptoKit `dataRepresentation` + file-based `LoginKeychain` avoids every restriction

Apple's [Storing CryptoKit Keys in the Keychain](https://developer.apple.com/documentation/cryptokit/storing-cryptokit-keys-in-the-keychain) documents the exact pattern iOS Shaman already uses (`ios/ShamanUI/Sources/ShamanUI/IdentityKey.swift:91–98,126–170`):

1. Generate an ephemeral hardware-backed key via `CryptoKit.SecureEnclave.P256.Signing.PrivateKey(accessControl:)`:
   - Uses `SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly, [.privateKeyUsage], &error)` (matches iOS `KeyPolicy`).
   - Does **not** write to the Data Protection Keychain or require any entitlement or provisioning profile.
   - Verified empirically: succeeds in a bare Mach-O binary signed ad hoc with `--options runtime` and zero entitlements.
2. Read `key.dataRepresentation` (opaque encrypted token blob — **324 bytes** with `[.privateKeyUsage]`, **284 bytes** with default `[]`).
3. Persist `dataRepresentation` as a `kSecClassGenericPassword` item in Shaman's existing file-based `LoginKeychain` (`src/serving/identity_store/login_keychain.rs`) under service `ai.shaman.server-identity` (or a sibling/versioned service or format decided in #979).
4. On subsequent starts, read the bytes back from `LoginKeychain`, reconstruct with `SecureEnclave.P256.Signing.PrivateKey(dataRepresentation:)`, and verify liveness with a real sign (which `IdentityMaterial::minted` already performs when self-signing the TLS identity certificate).

### Exact security guarantees (two layered boundaries)

| Threat / property | Software key in `LoginKeychain` (today, ADR-0050) | `dataRepresentation` in 0600 file | `dataRepresentation` in `LoginKeychain` (proposed) |
|---|---|---|---|
| **Private key extraction from disk/backup/image** | Vulnerable if keychain unlocked or cracked | Protected (SEP UID-wrapped; useless off-Mac) | **Protected** (SEP UID-wrapped; useless off-Mac) |
| **Private key extraction from `shaman` process memory** | Vulnerable (PKCS#8 bytes live in `SoftwareSigner`) | Protected (private key never leaves SEP) | **Protected** (private key never leaves SEP) |
| **Same-user process acting as local signing oracle** (e.g. an agent's shell) | Vulnerable if ACL allows or memory read; blocked from keychain read by `ai.shaman.cli` ACL | **Vulnerable** (empirically verified: any other binary reading the blob can call `PrivateKey(dataRepresentation:)` and sign!) | **Protected** by file-based `LoginKeychain` ACL bound to Developer ID `ai.shaman.cli` + Team ID designated requirement (other same-user processes trigger a macOS Keychain authorization prompt) |
| **Attacker with root / debugger attached to running `shaman` process** | Can extract raw key and clone identity off-Mac | Cannot extract raw key; can invoke SEP as local oracle while on Mac | Cannot extract raw key; can invoke SEP as local oracle while on Mac |
| **Entitlements / provisioning profile needed** | None | None | **None** |
| **Works identically bare and in `Shaman.app/Contents/Helpers/shaman`** | Yes | Yes | **Yes** |

**Key takeaway:** Neither half alone is sufficient. The Secure Enclave provides **non-extractability and hardware binding**; `LoginKeychain`'s `ai.shaman.cli` + Team ID ACL provides **process-identity gating against same-user local signing oracles**.

---

## 2. Rust ↔ CryptoKit FFI and build pipeline vs `Security.framework` C APIs

### Option A (Recommended): Small Swift static library compiled via `swiftc` in `build.rs`

#### API availability vs macOS 11.0 deployment target

Checked directly in `CryptoKit.framework/.../arm64e-apple-macos.swiftinterface`:
- `SecureEnclave`, `SecureEnclave.isAvailable`, `SecureEnclave.P256.Signing.PrivateKey`, `init(compactRepresentable:accessControl:authenticationContext:)`, `init(dataRepresentation:authenticationContext:)`, `dataRepresentation`, `signature(for:)`, and `ECDSASignature.derRepresentation`: **`@available(macOS 10.15, *)`**.
- `P256.Signing.PublicKey.derRepresentation`: **`@available(macOS 11.0, *)`** — matches Shaman's exact minimum deployment target (`crates/shaman-desktop/macos/minimum-version.sh` = `11.0`, matching `rustc --print deployment-target --target aarch64-apple-darwin` = `MACOSX_DEPLOYMENT_TARGET=11.0`).
- `SecureEnclave.P256.Signing.PrivateKey` conforms to **`Swift.Sendable`**.

#### Compilation and linking recipe (empirically verified)

A ~120-line Swift file exposing a flat C ABI via `@_cdecl` (`shaman_se_is_available`, `shaman_se_generate`, `shaman_se_load`, `shaman_se_public_key_der`, `shaman_se_sign`, `shaman_se_free`) compiles in `build.rs` (`#[cfg(target_os = "macos")]` only, or inside a small macOS-only helper crate) with:

```text
xcrun swiftc -emit-library -static -parse-as-library \
  -module-name ShamanSEBridge \
  -target arm64-apple-macos11.0 \
  -swift-version 6 \
  [-O when PROFILE == "release"] \
  -o "$OUT_DIR/libshaman_se_bridge.a" \
  swift/se_bridge.swift
```

**Critical linker discovery:** Inspecting `otool -l` and `nm -u` on `libshaman_se_bridge.a` (13 KB) showed that targeting `arm64-apple-macos11.0` causes `swiftc` to embed `LC_LINKER_OPTION` auto-link directives including:
- `-lswiftCompatibility56` (`__swift_FORCE_LOAD_$_swiftCompatibility56`)
- `-lswiftCompatibilityConcurrency` (`__swift_FORCE_LOAD_$_swiftCompatibilityConcurrency`)
- `-lswiftCompatibilityPacks`

Those static `.a` archives live in `<toolchain>/usr/lib/swift/macosx/`, present in **both** Xcode (`/Applications/Xcode.app/.../Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/macosx`) and standalone Command Line Tools (`/Library/Developer/CommandLineTools/usr/lib/swift/macosx`). Without adding that directory to `cargo:rustc-link-search=native=...`, linking fails with undefined `__swift_FORCE_LOAD_$_swiftCompatibility56`.

`build.rs` can query the exact directories portably without hardcoding Xcode vs CLT paths via:
```text
xcrun swiftc -target arm64-apple-macos11.0 -print-target-info
```
and emitting `cargo:rustc-link-search=native=<dir>` for each entry in `paths.runtimeLibraryPaths`, plus:
- `cargo:rustc-link-lib=static=shaman_se_bridge`
- `cargo:rustc-link-lib=framework=CryptoKit`
- `cargo:rustc-link-lib=framework=Security`
- `cargo:rustc-link-lib=framework=Foundation`

(Respecting `MACOSX_DEPLOYMENT_TARGET` if set, defaulting to `11.0` to match `rustc`.)

#### Resulting Mach-O binary inspection under `[profile.dist]`

Built a prototype Rust crate with Shaman's exact `[profile.dist]` (`inherits = "release"`, `strip = true`, `lto = "fat"`, `codegen-units = 1`):

- **Binary size overhead:** `296 KB` (plain Rust) → `319 KB` (Rust + Swift CryptoKit staticlib) = **+23 KB** total.
- **`LC_BUILD_VERSION`:** `platform 1 (macOS)`, `minos 11.0`.
- **`LC_RPATH`:** **none** (0 entries).
- **`otool -L` dependencies (100% OS dyld shared cache):**
  - `/System/Library/Frameworks/CryptoKit.framework/Versions/A/CryptoKit`
  - `/System/Library/Frameworks/Security.framework/Versions/A/Security`
  - `/usr/lib/libSystem.B.dylib`, `/usr/lib/libc++.1.dylib`, `/usr/lib/libobjc.A.dylib`
  - `/usr/lib/swift/libswiftCore.dylib`, `/usr/lib/swift/libswiftFoundation.dylib`
  - weak links to `/usr/lib/swift/libswift{CoreFoundation,Darwin,Dispatch,IOKit,ObjectiveC,XPC,os}.dylib`
  - All of `/usr/lib/swift/libswift*.dylib` and `CryptoKit.framework` ship in the macOS dyld shared cache on every Apple Silicon Mac (macOS 11.0+).
- **Fat LTO + `strip = true`:** No interference. Rust's LTO optimizes Rust bitcode while keeping the external C-ABI archive `libshaman_se_bridge.a` intact; `strip = true` preserves required Swift metadata sections and Mach-O link tables.
- **`cargo nextest`:** Every test binary links `libshaman_se_bridge.a` statically and resolves `/usr/lib/swift/*` from the OS dyld shared cache with no `DYLD_LIBRARY_PATH` or `@rpath` setup.
- **`macos-15` CI runners:** Per `actions/runner-images` `macos-15-arm64-Readme.md`, `macos-15` ships Xcode 16.4 (default) + Command Line Tools 16.4 (`xcrun swiftc` and macOS 15.5 SDK ready out of the box, no extra CI install step).
- **`codesign --options runtime` & `notarytool`:** Empirically verified `codesign --force --sign - --identifier ai.shaman.cli --options runtime` + `codesign --verify --strict --verbose=2` and execution succeeded cleanly. Under Hardened Runtime, Library Validation allows all Apple-signed `/System/Library/Frameworks/*` and `/usr/lib/swift/*` libraries without any `disable-library-validation` entitlement. Actual Developer ID + `notarytool` acceptance is high-confidence (standard Swift CLI linkage) and flagged for a CI release-signing spike below.

### Option B (Rejected): Pure-C `Security.framework` (`SecKeyCreateRandomKey` + `"toid"`)

| Aspect | CryptoKit Swift staticlib (Option A) | `Security.framework` C APIs + `"toid"` (Option B) |
|---|---|---|
| **Public vs private API** | **100% public, documented API** (`CryptoKit.SecureEnclave`) | **Private/undocumented SPI:** `_kSecAttrTokenOID` (`"toid"`) is in `Security.tbd` (line 913) but declared in **zero public SDK headers** (`SecItemPriv.h` only); `SecKey.h` documents `SecKeyCreateWithData` only for raw RSA / ANSI X9.63 EC keys, not token OIDs |
| **Silent downgrade footgun** | None (`SecureEnclave` only creates SEP keys) | **Severe:** `kSecUseDataProtectionKeychain: false` with `kSecAttrIsPermanent: true` silently ignores `kSecAttrTokenIDSecureEnclave` and writes an extractable 97-byte software private key to the login keychain |
| **Permanent keychain path** | N/A (opaque blob stored via existing `LoginKeychain`) | Fails with `OSStatus -34018` (`errSecMissingEntitlement`) on bare Mach-O binaries |
| **Public key DER SPKI** | `key.publicKey.derRepresentation` (91 bytes, matches `signer.rs` directly) | `SecKeyCopyExternalRepresentation` returns 65-byte raw X9.63 point; caller must hand-wrap the 26-byte DER SPKI prefix |
| **Availability check** | `SecureEnclave.isAvailable` (public, cheap) | No public boolean; must probe via key generation or `TKTokenWatcher` |
| **Parity with iOS Shaman** | Identical API & blob format to `ios/ShamanUI/Sources/ShamanUI/IdentityKey.swift` | Divergent C/CFDictionary code |
| **Build complexity** | ~40-line `build.rs` invoking `xcrun swiftc` (+23 KB binary) | Zero Swift compilation (already links `Security.framework`) |

**Verdict:** Option A (small Swift staticlib) is strictly superior. Option B's only way to avoid `-34018` on bare binaries is to rely on undocumented private SPI (`"toid"` + `SecKeyCreateWithData`), which Apple can break in any macOS update without notice.

---

## 3. Runtime and failure behavior

### Hardened runtime (`--options runtime`) + Developer ID
- **Ad-hoc + `--options runtime`:** Empirically verified on macOS 27.2.1 — keygen, `dataRepresentation`, reload, and signing all succeed with zero entitlements.
- **Developer ID + `--options runtime`:** Hardened Runtime does not restrict `CryptoKit`, `Security.framework`, or `com.apple.setoken` XPC calls, and `LoginKeychain` binds item ACLs to the Developer ID designated requirement (`identifier "ai.shaman.cli" and anchor apple generic and ... leaf[subject.OU] = "<TEAM_ID>"`, already proven on release binaries per ADR-0050 & #781). Still flagged as a real-certificate CI/staging verification item below because this machine did not run with the maintainer's Developer ID `.p12`.
- **Nested inside `Shaman.app/Contents/Helpers/shaman`:** Because the nested binary is byte-for-byte identical to the bare `shaman` release binary and keeps its `ai.shaman.cli` signature (`scripts/package-desktop.sh:383–392`), both launch paths share the exact same `LoginKeychain` ACL and the exact same Secure Enclave identity key with zero prompts.

### LaunchAgent (`shaman server install`, ADR-0063)
- `src/login_start/launchd.rs:75–76` registers `LimitLoadToSessionType = Aqua` and runs `shaman __keep-server` at GUI login, which spawns detached `shaman __server`.
- At Aqua login, macOS unlocks both the user's `login.keychain-db` and the user keybag (`~/Library/Keychains/<Hardware-UUID>/user.kb`) managed by the Secure Enclave.
- Because the key is created with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` and `[.privateKeyUsage]` (no `.biometryAny` / `.userPresence` / `.devicePasscode`), neither `init(dataRepresentation:)` nor `signature(for:)` ever presents a Touch ID / password UI prompt — and once loaded into memory, **empirically verified**: the in-memory `SecureEnclave.P256.Signing.PrivateKey` continues signing cleanly even after the file-based keychain is locked (e.g., screen lock / idle timeout).
- Actual launchd Aqua login + logout lifecycle with a Secure Enclave key is flagged for a brief validation check (same as `docs/validation/0608-login-start.md`).

### SSH with nobody logged in at the screen (locked vs unlocked login keychain)
Two distinct layers gate a headless / SSH-only Mac:
1. **File-based `login.keychain-db` (verified empirically on a throwaway keychain + ADR-0050):**
   - When locked with no GUI session (`SecKeychainSetUserInteractionAllowed(false)` or non-Aqua SSH session), reading the blob fails immediately with `errSecInteractionNotAllowed` (`-25308`) or `errSecAuthFailed` (`-25293`). Shaman's existing `LoginKeychain` already classifies both as `StoreUnavailable` and refuses to mint a new key.
   - Running `security unlock-keychain` over SSH unlocks `login.keychain-db` so the 324-byte blob can be read.
2. **Secure Enclave user keybag (`~/Library/Keychains/<Hardware-UUID>/user.kb`):**
   - Per Apple's [Keybags for Data Protection](https://support.apple.com/guide/security/keybags-for-data-protection-sec6483d5760/web) and [`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`](https://developer.apple.com/documentation/security/ksecattraccessibleafterfirstunlockthisdeviceonly), class keys for `AfterFirstUnlock` are unwrapped when the user unlocks the Mac for the first time after boot (at login window / FileVault pre-boot unlock).
   - **Important nuance (needs hardware reboot spike):** After a **fresh reboot with nobody ever having logged in at the screen**, unlocking `login.keychain-db` via `security unlock-keychain` over SSH unlocks the legacy file-based keychain, **but may NOT unlock the Secure Enclave's `user.kb` keybag** (in which case `LoginKeychain::get` would return the blob, `init(dataRepresentation:)` would succeed, and `signature(for:)` would fail with `TKErrorCodeAuthenticationNeeded` `-9` or an `AKSError` until someone logs in at the screen once!). Note that ADR-0050 & ADR-0063 already document that a rebooted Mac reached only over SSH stays unreachable until someone logs in at its screen (or unlocks); however, we must confirm whether `security unlock-keychain` alone is sufficient post-reboot for a hardware key, or whether the user-facing error hint (`UNANSWERED_HINT` in `src/serving/identity.rs:681`) needs to distinguish "login keychain locked" from "Secure Enclave locked until first login at this Mac's screen".

### macOS VMs (`SecureEnclave.isAvailable == false`)
- Apple's `Virtualization.framework` does **not** virtualize or pass through the host's physical Secure Enclave Processor (`SEP`).
- Consequently, inside macOS VMs — including **GitHub Actions `macos-15` ARM64 runners** and local UTM/Tart/Parallels/Virtualization.framework VMs — `SecureEnclave.isAvailable` returns **`false`** (and attempting key generation fails).
- **Implications:**
  - Production behavior on a macOS VM (or an Intel Mac without a T2 chip, though Shaman ships `aarch64-apple-darwin` only): cleanly detect `!SecureEnclave.isAvailable` and fall back to the existing ADR-0050 software key in `LoginKeychain` (decision tracked in #979).
  - CI tests on `macos-15`: `cargo nextest run` compiles and links the Swift staticlib, can verify `shaman_se_is_available() == false` (or exercise mocked signers), while real Secure Enclave signing tests must be gated on `is_available()` or `#[ignore]` for bare-metal Mac runs.

### Time Machine / Migration Assistant restore onto another Mac (and forced password resets)
- **Why the blob migrates:** Unlike Data Protection Keychain `*ThisDeviceOnly` items, the file-based `~/Library/Keychains/login.keychain-db` **is** backed up by Time Machine and transferred by Migration Assistant (note also TN3137's 2026-09-24 addition: on macOS 26.4+, file-based keychains may reference a protected entropy file in `/var/db/SystemKeys`, which Time Machine/Migration Assistant handle transparently during full-system migration). Likewise, `server-identity.json` migrates with the data directory.
- **Exact failure sequence on the new Mac (and after a forced/MDM password reset that regenerates `user.kb`):**

| Stage | Input / scenario | Observed behavior | Exact error type & code |
|---|---|---|---|
| `LoginKeychain::get` | Restored Mac (unlocked) | Succeeds; returns original 324-byte blob | — |
| `init(dataRepresentation:)` | Truncated, empty, or random bytes | **Fails immediately** | `CryptoTokenKit` error `-3` (`TKErrorCodeCorruptedData`), `"corrupted objectID detected"` |
| `init(dataRepresentation:)` | Corrupted outer ASN.1 header (`flippedStart`) | **Fails immediately** | `CryptoTokenKit` error `-3` (`TKErrorCodeCorruptedData`), `"objectID of unexpected type"` |
| `init(dataRepresentation:)` | Corrupted cleartext public key (`bytes 40..<105`, off-curve) | **Process abort (`SIGTRAP`)** | `CryptoKit/SEP_P256.swift:64: Fatal error: CryptoKitError.incorrectParameterSize` |
| `init(dataRepresentation:)` | Valid outer TLV + valid pubkey, **wrong SEP UID / corrupted ciphertext** (`flippedMid`/`flippedEnd`) | **Succeeds** (0.14 ms); `publicKey.derRepresentation` returns original public key matching marker fingerprint! | — |
| `signature(for:)` | Same blob as above on first sign | **Fails in `com.apple.setoken` / `AppleKeyStore`** | `CryptoTokenKit` error `-3` (`TKErrorCodeCorruptedData`), `userInfo["AKSError"] = -536362989` (`0xE007C013`), `NSDebugDescription = "<sepk:p256(u) kid=...>: unable to sign digest"`. On macOS 27+, `TKError.h` also defines `TKErrorCodeInvalidatedDeviceKey = -10` (`API_AVAILABLE(macos(27.0))`). |

- **Takeaway for #979:** A restored Mac will pass `LoginKeychain::get`, pass `init(dataRepresentation:)`, and pass the public-key fingerprint check — and fail on the **very first sign** with `CryptoTokenKit` `-3` (or `-10` on macOS 27+). Distinguish this permanent hardware-refusal error from transient keychain/lock errors (`-25308`, `-25293`, `TKErrorCodeAuthenticationNeeded = -9`) so Shaman never silently mints a replacement key, and gives the user an accurate message explaining that the key belonged to another Mac's Secure Enclave and offering explicit reset/re-pair instructions (mirroring ADR-0081's `.refused` state on iOS).

---

## 4. Signing performance and concurrency

Measured empirically on **Apple M1 Max (`MacBookPro18,2`), macOS 27.2.1, Swift 6.4.2 (`-O -swift-version 6`)** using a 130-byte TLS-1.3-like payload and `SecureEnclave.P256.Signing.PrivateKey` with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` + `[.privateKeyUsage]`:

| Operation | Samples (`n`) | Min | p50 | Mean | p95 | p99 | Max | Throughput | Errors / invalid |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Key generation (`init(accessControl:)`) | 30 | 5.51 ms | 5.76 ms | 10.73 ms | 21.45 ms | 27.00 ms | 37.15 ms | — | 0 / 0 |
| Reconstitution (`init(dataRepresentation:)`) | 30 | 0.13 ms | 0.14 ms | 0.16 ms | 0.21 ms | 0.24 ms | 0.28 ms | — | 0 / 0 |
| Single-threaded sign + DER encode | 200 | 6.76 ms | 6.91 ms | 6.94 ms | 7.18 ms | 7.69 ms | 7.86 ms | ~144 sigs/s | 0 / 0 |
| Concurrent sign — 1 thread (shared key) | 40 | 6.80 ms | 6.87 ms | 6.88 ms | 6.95 ms | 6.96 ms | 6.98 ms | 142.6 sigs/s | 0 / 0 |
| Concurrent sign — 2 threads (shared key) | 80 | 6.98 ms | 13.46 ms | 13.38 ms | 13.53 ms | 13.58 ms | 13.73 ms | 147.1 sigs/s | 0 / 0 |
| Concurrent sign — 4 threads (shared key) | 160 | 7.08 ms | 27.04 ms | 26.82 ms | 27.30 ms | 27.52 ms | 27.97 ms | 146.9 sigs/s | 0 / 0 |
| Concurrent sign — 8 threads (shared key) | 320 | 6.98 ms | 54.13 ms | 53.58 ms | 54.68 ms | 54.90 ms | 55.14 ms | 147.3 sigs/s | 0 / 0 |
| Concurrent sign — 16 threads (shared key) | 640 | 6.98 ms | 108.49 ms | 107.29 ms | 109.29 ms | 109.61 ms | 110.37 ms | 147.2 sigs/s | 0 / 0 |

### Thread-safety and Tokio implications (for #978)
1. **Thread-safety:** `SecureEnclave.P256.Signing.PrivateKey` is formally `Sendable` in `CryptoKit.swiftinterface` and passed 1,240 concurrent calls across up to 16 threads on one shared handle with **zero crashes, zero errors, and 100% valid signatures**. An opaque handle (`Unmanaged<KeyBox>`) wrapped in a Rust `Send + Sync` struct needs no outer mutex for safety (though adding a Rust-side mutex or bounded queue is harmless because hardware already serializes FIFO).
2. **Hardware serialization & Tokio worker blocking:**
   - Because aggregate throughput is strictly capped at **~147 sigs/sec**, `N` concurrent TLS 1.3 handshakes queue in the SEP driver and block their calling threads for **`N × ~6.8 ms`** (e.g., 16 simultaneous reconnects stall threads for ~108 ms).
   - `rustls::sign::Signer::sign(&self, message: &[u8])` is synchronous, and `tokio-rustls` invokes it directly on a Tokio worker thread (`crates/shaman-pairing/src/signer.rs:32–34`).
   - For Shaman's typical peer count (1–5 devices + 1 Relay proof), 7–35 ms is imperceptible to users, **provided** concurrent inbound TLS handshakes cannot exhaust the Tokio worker pool (e.g., via `tokio::task::block_in_place` or a handshake concurrency cap — design choice for #978). Note that Relay proof signing (`src/serving/`) is called from async code outside `rustls` and can trivially use `tokio::task::spawn_blocking`.

---

## 5. Verification status: empirically verified vs hardware/CI spikes needed

| Item | Status | Evidence / what remains |
|---|---|---|
| Bare Mach-O + `kSecUseDataProtectionKeychain: true` fails with `-34018` | **Verified empirically** | Tested on macOS 27.2.1; matches TN3137 & TN3125 |
| `SecKeyCreateRandomKey` + `kSecUseDataProtectionKeychain: false` silently creates extractable software key | **Verified empirically** | Tested on macOS 27.2.1 (`extr = 1`, 97-byte raw export) |
| `_kSecAttrTokenOID` (`"toid"`) absent from public macOS SDK headers | **Verified in SDK** | Grepped `MacOSX.sdk` (`Security.framework`, `CryptoTokenKit.framework`); symbol only in `Security.tbd` |
| CryptoKit `SecureEnclave` works in bare Mach-O with `--options runtime` & zero entitlements | **Verified empirically** | Ad-hoc + hardened runtime binary succeeded |
| `dataRepresentation` is variable length (284 B default, 324 B with `[.privateKeyUsage]`) | **Verified empirically** | Measured across 10+ generated keys |
| `dataRepresentation` is hardware-bound, NOT process-bound | **Verified empirically** | Cross-process signing between two distinct signed bare binaries succeeded |
| `init(dataRepresentation:)` succeeds on tampered ciphertext; first `signature(for:)` fails with `CryptoTokenKit -3` / `AKSError -536362989` | **Verified empirically** | Tested 6 blob corruption patterns; also discovered `SEP_P256.swift:64` `SIGTRAP` on off-curve pubkey |
| `swiftc -emit-library -static` targeting `arm64-apple-macos11.0` + `[profile.dist]` fat LTO + `strip = true` | **Verified empirically** | Built & ran cleanly; +23 KB; zero `LC_RPATH`; 100% dyld shared cache libs; `minos 11.0` |
| Signing latency & 1–16 thread concurrency on Apple Silicon | **Verified empirically** | 1,240 concurrent signatures on M1 Max: 6.9 ms/sign, ~147 sigs/s, 0 errors |
| In-memory `PrivateKey` keeps signing after file-based keychain locks | **Verified empirically** | Tested with throwaway file-based keychain in `/tmp` |
| **Developer ID signature + `notarytool` + `Shaman.app/Contents/Helpers/shaman` ACL sharing** | **Needs CI/staging spike** | Ad-hoc + `--options runtime` verified; real Developer ID `.p12` + notarization + cross-upgrade ACL preservation requires a signed release/probe workflow run (like `#781`) |
| **Post-reboot SSH before any GUI login (`security unlock-keychain` vs SEP `user.kb`)** | **Needs hardware spike** | Requires rebooting a real Apple Silicon Mac, SSHing in before any screen login, running `security unlock-keychain`, and testing whether `signature(for:)` succeeds or returns `TKErrorCodeAuthenticationNeeded (-9)` / `AKSError` |
| **Real Time Machine / Migration Assistant restore across two physical Macs** | **Needs hardware spike** | Simulated via ciphertext bit-flip (`CryptoTokenKit -3` / `AKSError -536362989`); confirming whether a genuine cross-Mac blob returns `-3` or macOS 27's `TKErrorCodeInvalidatedDeviceKey (-10)` requires moving a real blob between two physical Apple Silicon Macs |
| **LaunchAgent (`Aqua`) login/logout with Secure Enclave key** | **Needs manual validation** | Expected to work identically to ADR-0050/ADR-0063; add a step to `docs/validation/0608-login-start.md` when implemented |
| **`macos-15` CI runner `SecureEnclave.isAvailable == false` + `build.rs` compile check** | **Needs CI spike** | Confirmed via `actions/runner-images` docs that `macos-15` has Xcode 16.4 and runs virtualized; first PR with `build.rs` will verify both compilation and `is_available() == false` in CI |
