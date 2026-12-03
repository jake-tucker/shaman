# Windows CNG TPM 2.0 and Linux `/dev/tpmrm0` signing mechanics

Research for [#976](https://github.com/jake-tucker/shaman/issues/976), a ticket on Map [#974](https://github.com/jake-tucker/shaman/issues/974) ("Map: hardware-backed server identity keys"), informing decision tickets [#978](https://github.com/jake-tucker/shaman/issues/978) (platform backend architecture and Tokio signing concurrency) and [#979](https://github.com/jake-tucker/shaman/issues/979) (hardware identity lifecycle, marker format, recovery, and software-to-hardware rotation). Read on 2026-12-03 against Shaman `main` at `7cf9ecac`.

How to read this document:

- Every claim links the primary source that owns it: Microsoft Learn Win32/CNG documentation, `windows-sys` 0.61.2 bindings, TCG TPM 2.0 Library & Provisioning Guidance specifications, Linux kernel TPM driver source (`drivers/char/tpm/`), systemd/udev packaging, crates.io/docs.rs crate sources, Tokio and `tokio-rustls` sources, and Shaman's own ADRs and source files.
- **[inferred]** marks a conclusion drawn from primary sources that none of them states outright.
- **[not determined]** marks behavior that primary documentation alone did not settle and that should be verified on real hardware or CI in a validation spike.

---

## The short answer

1. **Windows (`MS_PLATFORM_CRYPTO_PROVIDER` via CNG)**: Shaman already pins `windows-sys = "0.61.2"` (`Cargo.toml:254`). Adding the single feature `Win32_Security_Cryptography` exposes every needed `ncrypt.dll` function (`NCryptOpenStorageProvider`, `NCryptCreatePersistedKey`, `NCryptFinalizeKey`, `NCryptOpenKey`, `NCryptExportKey`, `NCryptSignHash`, `NCryptDeleteKey`, `NCryptFreeObject`) and `BCRYPT_*` constant, while `Win32_Foundation` (already enabled) already defines `NTE_*`, `TBS_E_*`, `TPM_*`, and `ERROR_NO_SUCH_LOGON_SESSION`. Persisted keys under `MS_PLATFORM_CRYPTO_PROVIDER` are hardware-bound and non-exportable by default, require no admin privileges in the default CurrentUser scope, persist locally under `%LOCALAPPDATA%\Microsoft\Crypto\PCPKSP`, and work under Shaman's existing `InteractiveToken` Scheduled Task (`src/login_start/task_scheduler.rs`). `NCryptSignHash` returns **raw 64-byte `r || s`** (not ASN.1 DER), `NCryptDeleteKey` frees `hKey` on success (must not be followed by `NCryptFreeObject`), and a single `NCRYPT_KEY_HANDLE` should be serialized behind a `Mutex`.
2. **Linux (`/dev/tpmrm0` with zero C libraries)**: Avoid `tss-esapi` (wraps C `libtss2-esys.so`, violating ADR-0050's pure-Rust release-binary discipline). Use either **`tpm2-protocol` (`1.2.x`, zero-dependency `no_std` crate by Linux kernel TPM maintainer Jarkko Sakkinen) + a ~50-line `/dev/tpmrm0` `File` transport**, or a **minimal self-contained ~450-LOC codec** for the 6 commands needed (`ReadPublic`, `CreatePrimary`, `Create`, `Load`, `Sign`, `FlushContext`). Use a **hybrid SRK strategy** matching `systemd` (`src/shared/tpm2-util.c`): probe TCG persistent SRK handle `0x81000001` via `TPM2_ReadPublic` first (faster and works even when `TPM_RH_OWNER` has a non-empty `ownerAuth`), falling back to transient `TPM2_CreatePrimary(TPM_RH_OWNER)` with the TCG ECC P-256 SRK template, and record which parent was used beside the child key's `TPM2B_PRIVATE` + `TPM2B_PUBLIC` blob in an owner-only file in `data_dir` (not Secret Service—the TPM already encrypts `TPM2B_PRIVATE` under the SRK, and storing it in `data_dir` lets headless Linux and `loginctl enable-linger` work with no desktop keyring). **Major operational constraint**: across Ubuntu, Debian, Fedora, and Arch, `/dev/tpmrm0` is `0660 root:tss` / `tss:tss` (or `0600 root:root` without `tpm-udev`/`tpm2-tss`), and **normal users are not in the `tss` group by default**, so unprivileged Shaman servers will hit `EACCES` until the user joins `tss`. `swtpm` + `swtpm-tools` (`0.7.3`) are available in Ubuntu 24.04 `main` for both `amd64` and `arm64` and run unprivileged in GitHub Actions via `swtpm socket`.
3. **TPM latency and Tokio concurrency**: A discrete TPM 2.0 (Infineon SLB9670/9672, Nuvoton NPCT750) takes **~200–350 ms** for `CreatePrimary`, **~15–50 ms** for `Load`, and **~70–120 ms** for ECC P-256 `Sign`, and all TPM commands serialize globally inside the chip/OS driver. Because `tokio-rustls` 0.26.4 invokes `rustls::sign::Signer::sign` synchronously inside `Future::poll` on Tokio worker threads (`tokio-rustls/src/common/mod.rs:109`), Shaman **must**: (a) cache the opened/loaded key handle once in `KeptKey::get()` (already on `spawn_blocking`, `src/serving/identity.rs:219`) so handshakes pay only `Sign`, never `CreatePrimary`+`Load`; (b) guard handle access with a `std::sync::Mutex`; and (c) wrap hardware signing in **runtime-flavor-guarded `tokio::task::block_in_place`** inside the root `shaman` crate (never unconditionally, because `#[tokio::test]` uses `current_thread` where `block_in_place` panics, and `shaman-pairing` does not enable `rt-multi-thread`).
4. **Shared pure-Rust wire conversion**: Both Windows `NCryptSignHash` and Linux `TPM2_Sign` produce raw big-endian `(r, s)` coordinates and raw `(X, Y)` public-key coordinates. Both backends can share one ~40-line zero-dependency helper converting `(X, Y)` → 91-byte RFC 5480 DER SPKI and `(r, s)` → 70–72 byte ASN.1 DER `ECDSA-Sig-Value`.

---

## Codebase context

Shaman's existing identity and signing seams already match hardware-backed signing closely:

- **Signer abstraction (`crates/shaman-pairing/src/signer.rs:35-42`)**: Every TLS 1.3 handshake (`TlsKey` implementing `rustls::sign::SigningKey` + `rustls::sign::Signer`), X.509 self-signed certificate (`CertificateKey` implementing `rcgen::SigningKey`), and Relay proof (`crates/shaman-pairing/src/relay/dial.rs:184`) goes through `IdentitySigner` wrapping `Arc<dyn Signer>`. `Signer` exposes only two methods: `public_key(&self) -> Vec<u8>` (DER SubjectPublicKeyInfo of an uncompressed NIST P-256 point) and `sign(&self, message: &[u8]) -> Result<Vec<u8>>` (ASN.1 DER ECDSA over SHA-256 of `message`).
- **Identity lifecycle (`src/serving/identity.rs`)**: `IdentityKey::material()` loads or creates the identity once via `tokio::sync::OnceCell` on `tokio::task::spawn_blocking` (`src/serving/identity.rs:211-227`), protected by an inner `StdMutex` (`KeptKey::got`) to prevent duplicate key generation if an earlier call is dropped. The non-secret marker `server-identity.json` (`Marker` enum, `src/serving/identity.rs:552-559`) records where the key lives and its public fingerprint; per ADR-0050, once a marker names a key, Shaman **never** silently mints a replacement when the backing store fails.
- **Dependency constraints (`Cargo.toml`)**:
  - Root `Cargo.toml:254` already depends on `windows-sys = "0.61.2"` with `Win32_Foundation`, `Win32_Security`, `Win32_Security_Credentials`, etc.
  - Root `Cargo.toml:130` already depends on `ring = "0.17.14"` (for SHA-256 hashing before passing digests to CNG or TPM 2.0).
  - Linux dependencies (`Cargo.toml:240-245`) intentionally use pure-Rust `zbus` + `secret-service` (`rt-tokio-crypto-rust`) so release binaries link no `libdbus` or extra C libraries (note `.github/workflows/build.yml:235` installs `libssl-dev` only because `copilot-sdk` links OpenSSL via `native-tls`).
  - `crates/shaman-pairing/Cargo.toml:55` enables `tokio` **without** `rt-multi-thread` (and is checked for `aarch64-apple-ios` in CI, `.github/workflows/build.yml:265-271`), whereas the root `shaman` crate uses `#[tokio::main]` with `rt-multi-thread` (`Cargo.toml:164`, `src/main.rs:135`).
- **Login start (`src/login_start/`)**: Windows registers a per-user Scheduled Task with `<LogonType>InteractiveToken</LogonType>` and `<RunLevel>LeastPrivilege</RunLevel>` (`src/login_start/task_scheduler.rs:110-113`); Linux registers a `systemd --user` unit (`src/login_start/systemd.rs:76-93`).

---

## 1. Windows TPM 2.0 via CNG (`MS_PLATFORM_CRYPTO_PROVIDER`)

### 1.1 `windows-sys` 0.61.2 availability

Verified directly in `windows-sys` 0.61.2 (`Cargo.toml:143`, `src/Windows/Win32/Security/Cryptography/mod.rs`, `src/Windows/Win32/Foundation/mod.rs`):

- Enabling feature **`Win32_Security_Cryptography`** (whose only feature dependency is `Win32_Security`, already enabled in Shaman's `Cargo.toml:254`) exposes all required `ncrypt.dll` functions via `windows_link::link!("ncrypt.dll" "system" fn ...)` and all `BCRYPT_*` / `NCRYPT_*` / `MS_PLATFORM_CRYPTO_PROVIDER` constants.
- **`Win32_Foundation`** (already enabled) already defines every `HRESULT` / `WIN32_ERROR` constant needed (`NTE_*`, `TBS_E_*`, `TPM_*`, `ERROR_NO_SUCH_LOGON_SESSION`).
- No additional crate or C build tool is required on either `x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`.

Key verified symbols in `windows_sys::Win32::Security::Cryptography`:

| Symbol | Type / Value in `windows-sys 0.61.2` |
| --- | --- |
| `MS_PLATFORM_CRYPTO_PROVIDER` | `PCWSTR = w!("Microsoft Platform Crypto Provider")` |
| `BCRYPT_ECDSA_P256_ALGORITHM` | `PCWSTR = w!("ECDSA_P256")` |
| `BCRYPT_ECCPUBLIC_BLOB` | `PCWSTR = w!("ECCPUBLICBLOB")` |
| `BCRYPT_ECCKEY_BLOB` | `struct { pub dwMagic: u32, pub cbKey: u32 }` |
| `BCRYPT_ECDSA_PUBLIC_P256_MAGIC` | `0x3153_4345` (`b"ECS1"` little-endian) |
| `NCRYPT_PROV_HANDLE`, `NCRYPT_KEY_HANDLE`, `NCRYPT_HANDLE` | `usize` |
| `NCRYPT_SILENT_FLAG` | `0x0000_0040` (`64u32`) |
| `NCRYPT_MACHINE_KEY_FLAG` | `0x0000_0020` (`32u32`) |
| `NCRYPT_OVERWRITE_KEY_FLAG` | `0x0000_0080` (`128u32`) |
| `NCRYPT_EXPORT_POLICY_PROPERTY` | `PCWSTR = w!("Export Policy")` |
| `NCRYPT_KEY_USAGE_PROPERTY` | `PCWSTR = w!("Key Usage")` |
| `NCRYPT_ALLOW_SIGNING_FLAG` | `0x0000_0002` (`2u32`) |

### 1.2 Exact CNG API call sequence

All `NCrypt*` functions return `HRESULT` (`SECURITY_STATUS`), where `0` (`ERROR_SUCCESS`) indicates success ([CNG Key Storage Functions](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-key-storage-functions)).

1. **Open the TPM Key Storage Provider**:
   ```rust
   let mut h_prov: NCRYPT_PROV_HANDLE = 0;
   // pszProviderName = MS_PLATFORM_CRYPTO_PROVIDER, dwFlags = 0
   let status = NCryptOpenStorageProvider(&mut h_prov, MS_PLATFORM_CRYPTO_PROVIDER, 0);
   ```
   ([`NCryptOpenStorageProvider`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptopenstorageprovider))

2. **Create a persisted P-256 key** (one-time at identity creation):
   ```rust
   let mut h_key: NCRYPT_KEY_HANDLE = 0;
   // pszKeyName = UTF-16 NUL-terminated e.g. "ai.shaman.server-identity/<uuid>"
   // dwLegacyKeySpec = 0 (CNG key, not legacy CAPI AT_SIGNATURE/AT_KEYEXCHANGE)
   // dwFlags = 0 (CurrentUser scope; omit NCRYPT_OVERWRITE_KEY_FLAG so collisions fail with NTE_EXISTS)
   let status = NCryptCreatePersistedKey(
       h_prov,
       &mut h_key,
       BCRYPT_ECDSA_P256_ALGORITHM,
       key_name_wide.as_ptr(),
       0,
       0,
   );
   ```
   - **Non-exportable by default**: Per Microsoft's [Key Storage Property Identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-property-identifiers) (`NCRYPT_EXPORT_POLICY_PROPERTY`), the default export policy is `0` (not exportable). Furthermore, `MS_PLATFORM_CRYPTO_PROVIDER` generates keys inside the TPM with `fixedTPM` and rejects plaintext private-key export altogether.
   - **Optional key usage**: `NCryptSetProperty(h_key, NCRYPT_KEY_USAGE_PROPERTY, &NCRYPT_ALLOW_SIGNING_FLAG.to_le_bytes(), 4, 0)` may be set before finalizing, though `BCRYPT_ECDSA_P256_ALGORITHM` already implies signing.
   - **Never pass `NCRYPT_MACHINE_KEY_FLAG`**: Keeping `dwFlags = 0` scopes the key to the current user without elevation.
   - ([`NCryptCreatePersistedKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptcreatepersistedkey))

3. **Finalize the key** (commits key generation inside the TPM and writes `.PCPKEY` metadata):
   ```rust
   let status = NCryptFinalizeKey(h_key, NCRYPT_SILENT_FLAG);
   ```
   - Always pass `NCRYPT_SILENT_FLAG` so no UI dialog can ever stall an unattended Server ([`NCryptFinalizeKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptfinalizekey)).
   - Until `NCryptFinalizeKey` succeeds, the key is **not persisted**; subsequent `NCryptOpenKey` calls will fail with `NTE_BAD_KEYSET`.

4. **Open an existing persisted key** (on subsequent Server starts):
   ```rust
   let mut h_key: NCRYPT_KEY_HANDLE = 0;
   let status = NCryptOpenKey(h_prov, &mut h_key, key_name_wide.as_ptr(), 0, NCRYPT_SILENT_FLAG);
   ```
   ([`NCryptOpenKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptopenkey))

5. **Export the public key (`BCRYPT_ECCPUBLIC_BLOB` → 91-byte DER SPKI)**:
   ```rust
   let mut cb_result: u32 = 0;
   // Call 1: query required buffer size (expected: size_of::<BCRYPT_ECCKEY_BLOB>() + 64 = 72 bytes)
   NCryptExportKey(h_key, 0, BCRYPT_ECCPUBLIC_BLOB, ptr::null(), ptr::null_mut(), 0, &mut cb_result, 0);
   let mut blob = vec![0u8; cb_result as usize];
   // Call 2: read blob
   NCryptExportKey(h_key, 0, BCRYPT_ECCPUBLIC_BLOB, ptr::null(), blob.as_mut_ptr(), cb_result, &mut cb_result, 0);
   ```
   ([`NCryptExportKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptexportkey), [`BCRYPT_ECCKEY_BLOB`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/ns-bcrypt-bcrypt_ecckey_blob))
   - Binary layout of `BCRYPT_ECCPUBLIC_BLOB` for P-256 (72 bytes total):
     - Bytes `0..4`: `dwMagic` (little-endian `u32`) == `BCRYPT_ECDSA_PUBLIC_P256_MAGIC` (`0x31534345`, `"ECS1"`).
     - Bytes `4..8`: `cbKey` (little-endian `u32`) == `32`.
     - Bytes `8..40`: big-endian 32-byte `X` coordinate.
     - Bytes `40..72`: big-endian 32-byte `Y` coordinate.
   - **Conversion to DER SubjectPublicKeyInfo (91 bytes, RFC 5480 §2.1.1)**: Validate `dwMagic == 0x31534345`, `cbKey == 32`, and `blob.len() == 72`, then concatenate the fixed 26-byte P-256 SPKI DER prefix + uncompressed point tag `0x04` + `X[32]` + `Y[32]`:
     ```rust
     const P256_SPKI_PREFIX: [u8; 26] = [
         0x30, 0x59, // SEQUENCE (89 bytes)
         0x30, 0x13, // SEQUENCE AlgorithmIdentifier (19 bytes)
         0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, // OID 1.2.840.10045.2.1 (id-ecPublicKey)
         0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, // OID 1.2.840.10045.3.1.7 (secp256r1)
         0x03, 0x42, 0x00, // BIT STRING (66 bytes, 0 unused bits)
     ];
     // Followed by 0x04 || X[32] || Y[32] (65 bytes) -> 91 bytes total.
     ```
     This matches `p256_point_at` in `crates/shaman-pairing/src/signer.rs:144-163`.

6. **Sign a SHA-256 digest (`NCryptSignHash`: raw 64-byte `r || s` → ASN.1 DER)**:
   ```rust
   // Compute SHA-256 in software via ring::digest::digest(&ring::digest::SHA256, message)
   // For ECDSA, pPaddingInfo MUST be NULL and dwFlags = NCRYPT_SILENT_FLAG.
   let mut raw_sig = [0u8; 64];
   let mut written: u32 = 0;
   // (Can either size-query first or pass a 64-byte buffer directly; verify written == 64.)
   let status = NCryptSignHash(
       h_key,
       ptr::null(),
       digest.as_ptr(),
       32,
       raw_sig.as_mut_ptr(),
       raw_sig.len() as u32,
       &mut written,
       NCRYPT_SILENT_FLAG,
   );
   ```
   ([`NCryptSignHash`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptsignhash))
   - **Critical format conversion**: `NCryptSignHash` returns **IEEE P1363 raw concatenation `r || s`** (64 bytes: 32-byte big-endian `r` followed by 32-byte big-endian `s`), **NOT** ASN.1 DER. `rustls`, `rcgen`, and `shaman-relay-protocol` (`ring::signature::ECDSA_P256_SHA256_ASN1`) all require ASN.1 DER `SEQUENCE { r INTEGER, s INTEGER }` (RFC 3279 §2.2.3, 70–72 bytes):
     - For each 32-byte slice (`r = &raw_sig[..32]`, `s = &raw_sig[32..64]`): strip leading `0x00` bytes (retaining at least 1 byte), prepend a single `0x00` if the top bit (`byte & 0x80 != 0`) is set, and emit `[0x02, len, ...bytes]`.
     - Wrap both INTEGERs in `[0x30, total_len, ...r_enc, ...s_enc]` (since `total_len <= 70 < 128`, short-form DER length always suffices).

7. **Delete a key (cleanup on failed marker write / rotation)**:
   ```rust
   let status = NCryptDeleteKey(h_key, NCRYPT_SILENT_FLAG);
   ```
   - **Critical handle-lifetime contract**: Per Microsoft's [`NCryptDeleteKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptdeletekey) documentation, **`NCryptDeleteKey` frees the `NCRYPT_KEY_HANDLE` itself** when it succeeds. The caller **must not** call `NCryptFreeObject(h_key)` after a successful `NCryptDeleteKey` (do so only if `NCryptDeleteKey` fails). Model this in Rust by consuming the RAII wrapper (`fn delete(self)`) and calling `mem::forget(self)` on `ERROR_SUCCESS`.

8. **Handle cleanup**: Close `h_key` then `h_prov` via `NCryptFreeObject` ([`NCryptFreeObject`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptfreeobject)).

### 1.3 User scoping, persistence path, and Task Scheduler compatibility

- **Non-admin user scoping**: Omitting `NCRYPT_MACHINE_KEY_FLAG` creates per-user keys accessible to the creating user with standard (unelevated) privileges. Because TPM volatile memory holds only a handful of keys at once, `PCPKsp.dll` stores each persisted key's TPM-wrapped blob (`TPM2B_PRIVATE` / `TPM2B_PUBLIC` + metadata) as a `.PCPKEY` file on disk and loads it into the TPM via TBS (`tbs.dll`) on demand.
- **Persistence path**:
  - Per-user PCPKSP keys live under `%LOCALAPPDATA%\Microsoft\Crypto\PCPKSP\<container-hash>\*.PCPKEY` (local-only, does not roam with roaming profiles—matching `CRED_PERSIST_LOCAL_MACHINE` in `src/serving/identity_store/credential_manager_store.rs:91`).
  - Machine-scoped keys (if `NCRYPT_MACHINE_KEY_FLAG` were used, which requires elevation) live under `C:\ProgramData\Microsoft\Crypto\PCPKSP\...`.
  - Contrast with the Software KSP (`MS_KEY_STORAGE_PROVIDER`), which stores user keys under `%APPDATA%\Microsoft\Crypto\Keys` ([Key Storage and Retrieval](https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-and-retrieval)).
  - Shaman never touches `.PCPKEY` files directly; CNG manages file creation, DACLs (owner + Administrators/SYSTEM), and deletion via `NCryptDeleteKey`.
- **Task Scheduler (`InteractiveToken`) compatibility**: Shaman's Windows Login start (`src/login_start/task_scheduler.rs:109-113`) runs with `<LogonType>InteractiveToken</LogonType>` and `<RunLevel>LeastPrivilege</RunLevel>`. Because this runs inside the user's interactive logon session with the user profile loaded, user-scoped `MS_PLATFORM_CRYPTO_PROVIDER` keys are accessible with zero elevation and zero UI prompts (when `NCRYPT_SILENT_FLAG` is passed). **[not determined]**: Confirm in a Windows validation pass that a Scheduled Task started at logon can open and sign with a key created from a normal terminal session (and vice versa) under `LeastPrivilege`.

### 1.4 Handle thread-safety

Per Microsoft's [CNG Features / Thread Safety](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-features) guidance, CNG functions are safe to call concurrently across threads on **distinct** handles, but concurrent operations on a **single shared `NCRYPT_KEY_HANDLE`** are not guaranteed safe across all KSP implementations (especially hardware/TPM KSPs that maintain internal provider/session state). Combined with the fact that TBS serializes hardware TPM commands globally anyway, the Windows backend should store `(NCRYPT_PROV_HANDLE, NCRYPT_KEY_HANDLE)` inside a `std::sync::Mutex` (marking the wrapper `Send` explicitly since raw handle integers are `usize`).

### 1.5 Windows error-code taxonomy

All codes below are verified constants in `windows_sys::Win32::Foundation`:

| Scenario | Where it fails | Expected `HRESULT` / `WIN32_ERROR` | Recommended handling |
| --- | --- | --- | --- |
| **No TPM / disabled in UEFI / VM without vTPM** (including GitHub Actions `windows-2025` / `windows-11-arm` if no vTPM attached) | `NCryptOpenStorageProvider`, `NCryptCreatePersistedKey`, or `NCryptFinalizeKey` | `NTE_DEVICE_NOT_READY` (`0x80090030`), `TBS_E_TPM_NOT_FOUND` (`0x8028400F`), `TBS_E_SERVICE_NOT_RUNNING` (`0x80284008`), `TPM_E_DISABLED` (`0x80280007`), `TPM_E_DEACTIVATED` (`0x80280006`) | **On initial creation**: treat TPM as unavailable and fall back (Credential Manager / file). **When marker already names TPM**: fail cleanly without minting a new key; tell user TPM is absent/disabled. |
| **Legacy TPM 1.2 (no ECC P-256 support)** | `NCryptCreatePersistedKey` (`BCRYPT_ECDSA_P256_ALGORITHM`) or `NCryptFinalizeKey` | `NTE_NOT_SUPPORTED` (`0x80090029`) | **On initial creation**: fall back (TPM 1.2 cannot generate P-256 ECDSA keys). |
| **SSH public-key network logon (Logon Type 3)** | `NCryptOpenStorageProvider`, `NCryptCreatePersistedKey`, `NCryptFinalizeKey`, or `NCryptOpenKey` | `ERROR_NO_SUCH_LOGON_SESSION` (`1312`, HRESULT `0x80070520`) or `NTE_BAD_KEYSET` (`0x80090016`) **[not determined]** | **[not determined]** whether `PCPKsp.dll` user-scoped keys depend on a DPAPI/LSA interactive logon session the same way Credential Manager does (`credential_manager_store.rs:255`). If it returns `0x80070520` / `NTE_BAD_KEYSET` under Win32-OpenSSH key login, classify as transient session unavailability (do not delete or replace key). Verify on Windows with OpenSSH. |
| **Key missing** (`.PCPKEY` deleted or wrong user/machine) | `NCryptOpenKey` | `NTE_BAD_KEYSET` (`0x80090016`) or `NTE_NO_KEY` (`0x8009000D`) | **When marker names TPM**: report key missing (ADR-0050: never mint a replacement automatically; user must remove marker to reset identity). |
| **TPM cleared** (`Clear-Tpm` / UEFI clear) while `.PCPKEY` remains on disk | `NCryptOpenKey` or `NCryptSignHash` | `TPM_20_E_INTEGRITY` (`0x8028009F`), `NTE_BAD_KEYSET` (`0x80090016`), or `NTE_DEVICE_NOT_READY` (`0x80090030`) **[not determined]** | **[not determined]** exact HRESULT returned by Windows 11 `PCPKsp.dll` post-`Clear-Tpm` (whether it surfaces `TPM_20_E_INTEGRITY` directly or maps it to `NTE_BAD_KEYSET`). Either way, treat as unrecoverable key loss (never silently rotate; explain that clearing the TPM invalidates hardware-bound keys). |
| **Key name already exists** | `NCryptCreatePersistedKey` (without `NCRYPT_OVERWRITE_KEY_FLAG`) | `NTE_EXISTS` (`0x8009000F`) | Never overwrite; UUID key names prevent accidental collisions. |
| **TPM dictionary-attack lockout** | `NCryptFinalizeKey` / `NCryptSignHash` | `TPM_20_E_LOCKOUT` (`0x80280921`) | Transient/operator-recoverable hardware error; surface TPM lockout message. |
| **UI prompt blocked by `NCRYPT_SILENT_FLAG`** | `NCryptFinalizeKey` / `NCryptOpenKey` / `NCryptSignHash` | `NTE_SILENT_CONTEXT` (`0x80090022`) | Should not happen for default PCPKSP keys without PIN/UI policy; treat as unavailable rather than hanging. |
| **Access denied / wrong ACL** | `NCryptOpenKey` / `NCryptDeleteKey` | `NTE_PERM` (`0x80090010`) or `E_ACCESSDENIED` (`0x80070005`) | Report permission failure (e.g., key created under elevated/different account). |

---

## 2. Linux TPM 2.0 via `/dev/tpmrm0`

### 2.1 Pure-Rust crates vs. self-contained TPM 2.0 codec

ADR-0050 (`Cargo.toml:241-245`) established a deliberate discipline on Linux: speak directly to system interfaces in pure Rust (`zbus` over Unix sockets) rather than dynamically linking distro-specific C libraries (`libdbus`). Linking `libtss2-esys.so` via `tss-esapi` would break portable Linux release tarballs across distros and add a `pkg-config` / `bindgen` / `libtss2-dev` build dependency.

| Option | C libs linked | Dependencies & maturity | Fit for Shaman's 6 commands | Verdict |
| --- | --- | --- | --- | --- |
| **`tss-esapi`** ([crates.io](https://crates.io/crates/tss-esapi)) | `libtss2-esys`, `libtss2-mu`, `libtss2-tcti-*` | Heavy FFI + `bindgen`; requires `libtss2-dev` at build and matching `.so` at runtime. | Violates zero-C-lib goal for portable Linux release binaries. | **Reject**. |
| **`tpm2-protocol`** ([crates.io](https://crates.io/crates/tpm2-protocol), [repo](https://github.com/jarkkojs/tpm2-library)) + custom ~50-line `/dev/tpmrm0` transport | **Zero** | **`1.2.5`**, `no_std`, **zero dependencies**, MIT OR Apache-2.0, authored by Jarkko Sakkinen (Linux kernel TPM maintainer). Strict zero-copy wire parser/serializer (`frame`, `constant`, `data`, `error`). | Gives audited TCG Part 2 struct/command framing with zero transitive crates; Shaman writes only the 6 command/response call wrappers + `std::fs::File` `/dev/tpmrm0` transport (plus a test `swtpm` transport). | **Strong candidate**. |
| **`tpm2-device`** ([crates.io](https://crates.io/crates/tpm2-device), [repo](https://github.com/jarkkojs/tpm2-library)) | **Zero** | `0.3.x`, companion to `tpm2-protocol`; provides `TpmPosixDevice` / `TpmTransport`. | Early `0.3.x` API churn for what is ~40 lines of `OpenOptions` + `write_all` + `read` in `std::fs::File`. | **Unnecessary**; write the tiny transport trait directly. |
| **`tpm2` / `tpm2-client`** (`tpm-rs/tpm-rs`, [repo](https://github.com/tpm-rs/tpm-rs)) | **Zero** | Active (`google/tpm-rs` lineage), early `0.x`, multi-crate workspace with higher-level abstractions. | Larger surface area than needed for 6 fixed P-256 commands; `0.x` API stability. | **Overkill** compared to `tpm2-protocol` or self-contained codec. |
| **Self-contained TPM 2.0 codec in Shaman (~400–600 LOC)** | **Zero** | **Zero external crates**; big-endian buffer reader/writer for the exact 6 commands (`ReadPublic`, `CreatePrimary`, `Create`, `Load`, `Sign`, `FlushContext`). | TPM 2.0 wire framing is a trivial 10-byte header (`u16 tag`, `u32 size`, `u32 cc/rc`) + big-endian length-prefixed `TPM2B_*` buffers and fixed `PWAP` empty-password auth area (`9` bytes: `TPM_RS_PW = 0x40000009`, `nonce = 0`, `sessionAttrs = 0`, `hmac = 0`). Easy to fuzz and test end-to-end against `swtpm` in CI. | **Strong candidate** (lowest supply-chain and API-churn risk). |

**Bottom line for `#978`**: Both **`tpm2-protocol` (1.x, zero deps) + custom `/dev/tpmrm0` transport** and a **self-contained ~450-LOC codec** achieve zero C libraries and zero transitive dependency bloat. A self-contained codec avoids tracking external API changes for just 6 static commands, whereas `tpm2-protocol` avoids hand-coding TPM 2.0 Part 2 struct offsets. Either is clean to test directly against `swtpm`.

### 2.2 The 6 TPM 2.0 commands and exact wire templates

All commands use **Password Authorization (`TPM_RS_PW = 0x40000009`)** with an empty password (9-byte authorization area: `40 00 00 09 00 00 00 00 00`) and header tag `TPM_ST_SESSIONS = 0x8002` (except `ReadPublic` and `FlushContext`, which take no session and use `TPM_ST_NO_SESSIONS = 0x8001`; [TCG TPM 2.0 Library Specification, Part 1 & Part 3](https://trustedcomputinggroup.org/resource/tpm-library-specification/)).

1. **`TPM2_ReadPublic` (`0x00000173`)**: Probe persistent SRK handle `0x81000001` (optional fast-path check; returns `TPM_RC_HANDLE` if absent).
2. **`TPM2_CreatePrimary` (`0x00000131`)**: Derive the transient TCG-standard ECC P-256 Storage Root Key under `TPM_RH_OWNER` (`0x40000001`) when `0x81000001` is not used.
   - **TCG ECC P-256 SRK `TPMT_PUBLIC` template** ([TCG TPM v2.0 Provisioning Guidance §7.5.1](https://trustedcomputinggroup.org/resource/tcg-tpm-v2-0-provisioning-guidance/)):
     - `type`: `TPM_ALG_ECC` (`0x0023`)
     - `nameAlg`: `TPM_ALG_SHA256` (`0x000B`)
     - `objectAttributes`: `0x0003_0472` (`fixedTPM | fixedParent | sensitiveDataOrigin | userWithAuth | noDA | restricted | decrypt`)
     - `authPolicy`: empty (`0` bytes)
     - `parameters.eccDetail`: `symmetric = { AES (0x0006), 128, CFB (0x0043) }`, `scheme = TPM_ALG_NULL (0x0010)`, `curveID = TPM_ECC_NIST_P256 (0x0003)`, `kdf = TPM_ALG_NULL (0x0010)`
     - `unique.ecc`: `{ x: 0-byte buffer, y: 0-byte buffer }` (Note: TCG Provisioning Guidance §7.5.1 specifies `unique` as zero-length buffers for the H-2/SRK template; some older stacks used 32 zero bytes—because the template must match bit-for-bit on every future load, Shaman must freeze one exact byte template forever and record it in the marker/format version).
3. **`TPM2_Create` (`0x00000153`)**: Generate a non-exportable, unrestricted ECDSA P-256 child signing key under the SRK handle. Returns `outPrivate: TPM2B_PRIVATE` (SRK-encrypted + HMAC-protected) and `outPublic: TPM2B_PUBLIC` (containing uncompressed `X[32]`, `Y[32]`).
   - **Child signing key `TPMT_PUBLIC` template**:
     - `type`: `TPM_ALG_ECC` (`0x0023`), `nameAlg`: `TPM_ALG_SHA256` (`0x000B`)
     - `objectAttributes`: `0x0004_0472` (`fixedTPM | fixedParent | sensitiveDataOrigin | userWithAuth | noDA | sign`; **`restricted` MUST be `0`** so the TPM accepts an externally hashed SHA-256 digest without requiring a TPM-generated `TPM2_Hash` ticket, and `noDA` prevents spurious DA lockout on empty-auth keys).
     - `parameters.eccDetail`: `symmetric = TPM_ALG_NULL (0x0010)`, `scheme = { TPM_ALG_ECDSA (0x0018), TPM_ALG_SHA256 (0x000B) }`, `curveID = TPM_ECC_NIST_P256 (0x0003)`, `kdf = TPM_ALG_NULL (0x0010)`
     - `unique.ecc`: `{ x: [], y: [] }`.
4. **`TPM2_Load` (`0x00000157`)**: Load `(outPrivate, outPublic)` under the SRK handle → returns a transient `objectHandle` (`0x8000_xxxx`) scoped to the open `/dev/tpmrm0` fd's `tpm_space`.
5. **`TPM2_Sign` (`0x0000015D`)**: Sign a 32-byte SHA-256 digest (computed in software via `ring::digest::SHA256`) using the loaded key handle, `inScheme = { TPM_ALG_ECDSA (0x0018), TPM_ALG_SHA256 (0x000B) }` (or `TPM_ALG_NULL` to inherit the key's scheme), and NULL validation ticket `TPMT_TK_HASHCHECK { tag: TPM_ST_HASHCHECK (0x8024), hierarchy: TPM_RH_NULL (0x40000007), digest: [] }`.
   - Returns `TPMT_SIGNATURE` → `TPMS_SIGNATURE_ECC { hash: SHA256, signatureR: TPM2B_ECC_PARAMETER (<=32B), signatureS: TPM2B_ECC_PARAMETER (<=32B) }`.
   - Encoded to ASN.1 DER via the exact same helper as Windows CNG.
6. **`TPM2_FlushContext` (`0x00000165`)**: Evict the transient SRK handle once the child key is loaded (or on error cleanup). On `/dev/tpmrm0`, closing the fd also automatically flushes every transient handle in that fd's `tpm_space` (`tpmrm_release` → `tpm2_del_space` in Linux [`drivers/char/tpm/tpmrm-dev.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/char/tpm/tpmrm-dev.c)).

### 2.3 SRK strategy: `0x81000001` vs. transient `TPM2_CreatePrimary(TPM_RH_OWNER)`

| Dimension | Persistent handle `0x81000001` | Transient `TPM2_CreatePrimary(TPM_RH_OWNER)` | Hybrid (probe `0x81000001`, fallback to `CreatePrimary`, record choice) |
| --- | --- | --- | --- |
| **Fresh Linux without `systemd-tpm2-setup`** | **Fails** (`TPM_RC_HANDLE`, `0x18B`)—nothing pre-populates `0x81000001`. | **Works** out of the box (deterministic from Storage Primary Seed; writes nothing to TPM NV RAM). | **Works** (falls back to transient ECC P-256 SRK). |
| **Non-empty `ownerAuth` set on `TPM_RH_OWNER`** | **Works**—using an existing persistent SRK at `0x81000001` needs only the SRK's empty `userWithAuth`, not `ownerAuth`. | **Fails** with `TPM_RC_BAD_AUTH` (`0x9A2`) / `TPM_RC_AUTH_FAIL` (`0x98E`). | **Works** whenever `0x81000001` was provisioned (the standard case when `ownerAuth` is locked). |
| **Windows dual-boot** | Windows often persists an **RSA-2048** SRK at `0x81000001` (Windows 10/early 11) or ECC P-256 SRK (newer Windows 11). **Note**: an RSA-2048 storage parent *can* wrap an ECC P-256 child key as long as `restricted | decrypt | fixedTPM | fixedParent | userWithAuth` are set (`systemd` `tpm2-util.c` accepts both). Risk: if another OS evicts/replaces `0x81000001` with a different template, child keys bound to it break. | **Immune** to what sits at `0x81000001` (always derives its own deterministic ECC P-256 SRK), unless Windows set a non-empty `ownerAuth` (modern Windows 10/11 leaves `ownerAuth` empty by default or clears it after provisioning, though enterprise policies can lock it). | **Best of both**: at key creation, probe `0x81000001` via `TPM2_ReadPublic`; if it is a valid storage key (ECC P-256 or RSA-2048 with `restricted|decrypt|fixedTPM|fixedParent|userWithAuth`), bind to `0x81000001` and record its public Name/parent type; otherwise derive transient ECC P-256 SRK and record `transient_ecc_p256_srk`. |
| **Startup latency** | **~0 ms** (no `CreatePrimary`). | **~200–350 ms** once per Server startup. | **~0 ms** when `0x81000001` exists; **~200–350 ms** once per startup otherwise. |
| **TPM NV RAM consumption** | Zero (uses existing slot; Shaman should **never** call `TPM2_EvictControl` to write to `0x81000001` because it requires `ownerAuth` and could collide with OS tooling). | Zero. | Zero (Shaman never modifies persistent NV slots). |

**Recommendation for `#978`**: Adopt the **hybrid strategy** (matching `systemd`'s `tpm2-util.c` approach) and **never call `TPM2_EvictControl`**. Record the chosen parent (`persistent_0x81000001` vs. `transient_ecc_p256_srk`) in the key metadata so future loads always load the child key under the exact parent that wrapped it.

### 2.4 Where to store `TPM2B_PRIVATE` + `TPM2B_PUBLIC`: `data_dir` vs. Secret Service

For an ECC P-256 child key, `TPM2B_PRIVATE` (~160–200 bytes) + `TPM2B_PUBLIC` (~90–110 bytes) totals **~250–310 bytes**.

- **Keep in `data_dir` (recommended)**: `TPM2B_PRIVATE` is already AES-encrypted and HMAC-authenticated inside the TPM under the SRK's private symmetric seed (derived from the chip's Storage Primary Seed, which never leaves silicon). Copying `TPM2B_PRIVATE` + `TPM2B_PUBLIC` out of `data_dir` via backups or synced home directories yields **zero usable key material** on any other machine. Keeping the blob in an owner-only file in `data_dir` (e.g., `server-identity.tpm2` or inline in `server-identity.json`) **eliminates the D-Bus / GNOME Keyring / KWallet dependency completely**—meaning headless Linux servers, SSH logins, and `systemd --user` with `loginctl enable-linger` (`src/login_start/systemd.rs:32`) can load and sign with the hardware identity key immediately after reboot with no desktop login!
- **Why NOT Secret Service**: Storing `TPM2B_PRIVATE` in Secret Service adds no cryptographic protection beyond the TPM's own SRK wrapping, while re-introducing every locked-keyring, headless-SSH, and KeePassXC-prompt failure mode documented in `src/serving/identity_store/secret_service_store.rs`.

### 2.5 `/dev/tpmrm0` permissions across distros, containers, and WSL2

Linux 4.12 introduced the in-kernel TPM 2.0 resource manager at `/dev/tpmrm0` ([Linux `drivers/char/tpm/tpmrm-dev.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/char/tpm/tpmrm-dev.c)), superseding the legacy userspace D-Bus broker `tpm2-abrmd`.

| Environment | `/dev/tpmrm0` default ownership & mode | Normal `$USER` access out of the box? | Notes & remediation |
| --- | --- | --- | --- |
| **Ubuntu 24.04 / Debian 12** (with `tpm-udev` / `tpm2-tss` installed) | `0660`, `OWNER="tss"` (or `root`), `GROUP="tss"` via `/usr/lib/udev/rules.d/60-tpm-udev.rules` (`tpm-udev` package) | **No** — default users are **not** in `tss`. Opening `/dev/tpmrm0` fails with **`EACCES`**. | `sudo usermod -aG tss "$USER"` + re-login. (Desktop installs often pull `tpm-udev` via `libtss2-*`/fwupd; minimal server installs may lack `tpm-udev`, leaving `0600 root:root`.) |
| **Fedora 40/41 / RHEL** | `0660`, `OWNER="tss"`, `GROUP="tss"` via `tpm2-tss` udev rules + `systemd-sysusers` | **No** — default users are **not** in `tss`. Fails with **`EACCES`**. | `sudo usermod -aG tss "$USER"` + re-login. |
| **Arch Linux** | `0660`, `OWNER="tss"`, `GROUP="tss"` when `tpm2-tss` is installed; `0600 root:root` otherwise | **No** — default users are **not** in `tss`. Fails with **`EACCES`**. | Install `tpm2-tss` if needed + `sudo usermod -aG tss "$USER"` + re-login. |
| **Upstream `systemd` alone (no `tpm-udev` / `tpm2-tss`)** | `0600 root:root` (`99-systemd.rules` adds `TAG+="systemd"` for `tpm2.target`, but `50-udev-default.rules` sets no non-root group for `tpmrm`) | **No** — fails with **`EACCES`**. | Requires `tpm-udev`/`tpm2-tss` or a custom udev rule + `tss` group. |
| **`tpm2-abrmd`** | Deprecated userspace D-Bus daemon talking to `/dev/tpm0`. | N/A | Deprecated on all modern kernels (>= 4.12). Do **not** depend on or integrate with `tpm2-abrmd`. |
| **Docker / Podman containers** | Absent unless passed via `--device /dev/tpmrm0`. | **No** (`ENOENT` by default; `EACCES` if passed without matching group GID). | Falls back cleanly to Secret Service / file on `ENOENT`. |
| **WSL2** | **Absent** — WSL2 utility VM does not expose a vTPM or host `/dev/tpmrm0` ([microsoft/WSL#5178](https://github.com/microsoft/WSL/issues/5178), [#10777](https://github.com/microsoft/WSL/issues/10777)). | **No** (`ENOENT`). | Falls back cleanly on `ENOENT`. |

**Key takeaway for `#978` / `#979`**: Unlike macOS Secure Enclave and Windows CNG `MS_PLATFORM_CRYPTO_PROVIDER` (which work immediately for unprivileged users), **Linux `/dev/tpmrm0` will return `EACCES` on nearly every out-of-the-box desktop/server install** unless the user has explicitly joined the `tss` group. Distinguishing `EACCES` from `ENOENT` lets Shaman fall back silently when no TPM exists (`ENOENT`), while logging an actionable one-line hint (`sudo usermod -aG tss "$USER"`) when TPM hardware is present but inaccessible (`EACCES`).

### 2.6 Linux `/dev/tpmrm0` error taxonomy

| Error | Source | Meaning | Recommended handling |
| --- | --- | --- | --- |
| `ENOENT` | `open("/dev/tpmrm0")` | No TPM 2.0 device, disabled in UEFI, container without `--device`, or WSL2. | **Creation**: fall back. **Existing TPM marker**: fail cleanly (no new key). |
| `EACCES` / `EPERM` | `open("/dev/tpmrm0")` | TPM 2.0 exists, but process lacks `tss` group membership or udev rule. | **Creation**: fall back + log `usermod -aG tss` hint. **Existing TPM marker**: fail with exact `usermod -aG tss` recovery hint. |
| `EBUSY` | `write()` on `/dev/tpmrm0` (or `open()` on raw `/dev/tpm0`) | On `/dev/tpmrm0`, `open()` never returns `EBUSY` across processes because `tpmrm_open` allocates a per-fd `tpm_space`. `tpm_common_write` ([`drivers/char/tpm/tpm-dev-common.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/char/tpm/tpm-dev-common.c)) returns `EBUSY` if a second command is written to the *same* fd before reading the prior response. | Prevented by serializing `write` + `read` on the cached fd under a `std::sync::Mutex`. |
| `ENODEV` / `EIO` / `ETIME` | `read()` / `write()` | Hardware bus glitch, suspend/resume reset, or firmware timeout. | Re-open `/dev/tpmrm0` and reload key once; if still failing, surface error. |
| `TPM_RC_HANDLE` (`0x18B`, base `0x08B`) | `TPM2_ReadPublic(0x81000001)` or `TPM2_Sign` | Persistent handle `0x81000001` does not exist, or transient handle was flushed (e.g., after suspend/reset). | On `ReadPublic(0x81000001)`: fall back to `CreatePrimary`. On `Sign`: re-load key once under mutex before failing. |
| `TPM_RC_INTEGRITY` (`0x1DF`, base `0x09F` + param 1) | `TPM2_Load` | `TPM2B_PRIVATE` HMAC/decryption failed: **TPM was cleared**, blob was copied from another machine, or parent SRK changed. | Unrecoverable key mismatch (ADR-0050: never auto-rotate; tell user TPM was cleared or key belongs to another chip, and removing the marker resets identity). |
| `TPM_RC_BAD_AUTH` (`0x9A2`) / `TPM_RC_AUTH_FAIL` (`0x98E`) | `TPM2_CreatePrimary(TPM_RH_OWNER)` | Non-empty `ownerAuth` password is set on `TPM_RH_OWNER`. | **Creation**: if `0x81000001` also absent, fall back with clear log message. **Existing TPM marker**: fail cleanly (cannot recreate SRK without `ownerAuth`). |
| `TPM_RC_LOCKOUT` (`0x921`) | Any authorized command | TPM is in dictionary-attack lockout. | Transient/operator-recoverable; surface lockout error. |
| `TPM_RC_RETRY` (`0x922`) / `TPM_RC_TESTING` (`0x90A`) / `TPM_RC_OBJECT_MEMORY` (`0x902`) | Any command | Transient TPM busy / self-test / RAM slot pressure. | Bounded short retry (e.g., 2–3 attempts with short backoff), then surface error. |

### 2.7 `swtpm` availability on GitHub Actions (`ubuntu-24.04` and `ubuntu-24.04-arm`)

- **Package availability**: Both `swtpm` and `swtpm-tools` (`0.7.3-0ubuntu5*`) are in the Ubuntu 24.04 (`noble`) `main` repository for **both `amd64` (`ubuntu-24.04`) and `arm64` (`ubuntu-24.04-arm`)** ([Ubuntu Packages: `swtpm-tools` noble](https://packages.ubuntu.com/noble/swtpm-tools)).
- **Unprivileged CI execution**: Running `swtpm socket` with Unix domain sockets (`unixio`) requires **no root privileges, no CUSE, and no `tpm_vtpm_proxy` kernel module**:
  ```bash
  swtpm socket \
    --tpm2 \
    --tpmstate dir="$TMPDIR/tpm" \
    --server type=unixio,path="$TMPDIR/swtpm.sock" \
    --ctrl type=unixio,path="$TMPDIR/swtpm.sock.ctrl" \
    --flags not-need-init,startup-clear
  ```
  ([`swtpm(8)`](https://manpages.ubuntu.com/manpages/noble/en/man8/swtpm.8.html))
- **Framing note `[not determined]`**: Confirm in a small CI spike whether `swtpm 0.7.3`'s `--server type=unixio` socket with `--flags not-need-init,startup-clear` accepts raw TPM 2.0 command buffers directly or requires the `tcti-swtpm` / `mssim` 9-byte `TPM_SEND_COMMAND` (`0x00000008` + locality + length) framing prefix (and trailing 4-byte response ack). Isolating transport behind a 2-method `TpmTransport` trait (`transmit(&mut self, cmd: &[u8]) -> io::Result<Vec<u8>>`) lets production code use raw `/dev/tpmrm0` `File` I/O while CI tests exercise the exact same TPM 2.0 command codec and key-lifecycle logic against a real `swtpm` process (including testing `TPM_RC_INTEGRITY` by wiping `--tpmstate` to simulate a TPM clear!).

---

## 3. TPM signing latency and Tokio concurrency

### 3.1 Measured/typical TPM 2.0 command latencies

Discrete TPM 2.0 chips (Infineon OPTIGA SLB 9670/9672, Nuvoton NPCT750, STMicro ST33) run on low-power secure microcontrollers over SPI/I²C and execute elliptic-curve math sequentially without pipelining. Firmware TPMs (Intel PTT, AMD fTPM) execute on the host CPU/TEE and are noticeably faster, but Shaman must design for discrete TPM worst-case timings:

| Operation (ECC NIST P-256) | Discrete TPM 2.0 (SPI/I²C) | Firmware TPM (PTT / fTPM) | Apple Secure Enclave (reference) |
| --- | --- | --- | --- |
| `TPM2_CreatePrimary` (SRK) | **~200–350 ms** | ~40–150 ms **[inferred]** | N/A |
| `TPM2_Create` (child key, one-time) | **~100–250 ms** | ~30–100 ms **[inferred]** | ~5–20 ms |
| `TPM2_Load` (load wrapped blob) | **~15–50 ms** | ~5–20 ms **[inferred]** | ~1–5 ms |
| `TPM2_Sign` (ECDSA P-256) | **~70–120 ms** (~7–12 sigs/sec ceiling) | ~15–40 ms **[inferred]** | ~2–5 ms |
| Windows `NCryptSignHash` (`PCPKsp.dll`) | **~80–150 ms** (`TPM2_Sign` + TBS IPC + potential context reload) **[inferred]** | ~20–60 ms **[inferred]** | — |

- **Global hardware serialization**: Both Linux (`chip->tpm_mutex` in `drivers/char/tpm/tpm-interface.c`) and Windows (TBS `tbs.sys` command queue) serialize **every** TPM command globally across the entire OS. Under a reconnect storm of $N$ concurrent Peers performing TLS 1.3 handshakes, the $N$-th handshake waits approximately $N \times 100\text{ ms}$ (e.g., 8 simultaneous handshakes ≈ 0.8–1.0 s total queue time on a discrete TPM).

### 3.2 Where `Signer::sign` runs on Tokio worker threads

Inspecting Shaman's signing call sites and `tokio-rustls 0.26.4` directly:

1. **TLS 1.3 handshakes (`crates/shaman-pairing/src/signer.rs:213-223`, `src/serving.rs:1383`)**:
   - `tokio-rustls 0.26.4` (`src/common/mod.rs:109`) calls `self.session.process_new_packets()` synchronously inside `Stream::read_io` / `Future::poll` on the Tokio worker thread polling `TlsAcceptor::accept` or `TlsConnector::connect`.
   - `rustls 0.23.43`'s `rustls::sign::Signer::sign(&self, message: &[u8])` is strictly synchronous (there is no async signing trait in `rustls 0.23`).
   - Therefore, any blocking hardware I/O inside `Signer::sign` **directly blocks the Tokio worker thread** for the entire duration of the TPM round-trip (plus any mutex contention wait).
2. **Relay proof (`crates/shaman-pairing/src/relay/dial.rs:184`)**:
   - Calls `signer.sign(&relay_protocol::proof_message(...))` directly inside an `async fn` on a Tokio worker thread.
3. **Self-signed certificate minting (`crates/shaman-pairing/src/lib.rs:105`, `src/serving/identity.rs:266`)**:
   - Called once inside `KeptKey::get()`, which already runs inside `tokio::task::spawn_blocking` (`src/serving/identity.rs:219`)—off the async workers.

### 3.3 Required concurrency & caching design (for `#978`)

`crates/shaman-pairing/src/signer.rs:32-34` currently notes that `sign` blocks an async worker and is expected to *"answer in milliseconds, as a Secure Enclave does."* On a discrete TPM, **70–120 ms** (or **350–500 ms** if uncached!) far exceeds Tokio's cooperative poll budget and can stall TUI streams, Provider I/O, and other HTTP/2 Peer connections—especially if multiple Peers reconnect concurrently.

Three concrete measures eliminate that risk without changing `crates/shaman-pairing::signer::Signer`'s synchronous signature:

1. **Cache loaded handles at startup (mandatory)**:
   - Perform all one-time heavy work (`NCryptOpenStorageProvider` + `NCryptOpenKey` on Windows; `open("/dev/tpmrm0")` + SRK resolution + `TPM2_Load` + `TPM2_FlushContext(srk)` on Linux) inside `KeptKey::get()`, which already runs on `spawn_blocking` (`src/serving/identity.rs:219`).
   - Hold the opened handle/fd for the lifetime of the `Signer`. On Linux, `/dev/tpmrm0`'s per-fd `tpm_space` automatically swaps the transient key context out/in when other processes use the TPM and flushes it cleanly when the Server exits or crashes. This avoids paying the 200–350 ms `CreatePrimary` + 15–50 ms `Load` cost on every TLS handshake.
   - If a cached Linux handle fails with `TPM_RC_HANDLE` / `EIO` (e.g., after host suspend/resume), transparently re-open `/dev/tpmrm0` and re-load once under the mutex before returning an error.
2. **Serialize signing behind a `std::sync::Mutex` per signer (mandatory)**:
   - Required on Linux so `write(cmd)` + `read(resp)` on the single `/dev/tpmrm0` fd never interleave (preventing `EBUSY`).
   - Required on Windows so concurrent TLS handshakes never race inside `PCPKsp.dll` on a shared `NCRYPT_KEY_HANDLE`.
3. **Wrap hardware `sign()` in runtime-flavor-guarded `tokio::task::block_in_place` (strongly recommended)**:
   - Because `rustls::sign::Signer::sign` is synchronous, `spawn_blocking` cannot be awaited inside it; **`tokio::task::block_in_place`** ([Tokio docs](https://docs.rs/tokio/1.47.1/tokio/task/fn.block_in_place.html)) is Tokio's purpose-built escape hatch that moves remaining worker tasks to another core thread before blocking.
   - **Critical safety guard**: `tokio::task::block_in_place` **panics** if called on a `RuntimeFlavor::CurrentThread` runtime (which every `#[tokio::test]` in Shaman uses!) or outside a Tokio runtime (e.g., inside `spawn_blocking` during `IdentityMaterial::minted` or synchronous unit tests). Guard it explicitly inside the root `shaman` crate's hardware signer (not in `crates/shaman-pairing`, which does not enable `tokio/rt-multi-thread` and builds for iOS):
     ```rust
     fn run_blocking_tpm<T>(f: impl FnOnce() -> T) -> T {
         match tokio::runtime::Handle::try_current() {
             Ok(handle)
                 if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
             {
                 tokio::task::block_in_place(f)
             }
             _ => f(),
         }
     }
     ```
   - This protects Shaman's production `#[tokio::main]` (`rt-multi-thread`, `src/main.rs:135`) async workers during both TLS handshakes and Relay proofs (`dial.rs:184`), while never panicking in tests or `spawn_blocking`.
   - **One caveat to note**: `block_in_place` does not prevent an individual `Future::poll` from blocking while it acquires the `Mutex`—under a burst of $K$ simultaneous handshakes, up to $K$ threads may temporarily enter `block_in_place` waiting on the single TPM mutex (which Tokio handles by spawning replacement worker threads up to `max_blocking_threads`, default 512). Since Shaman's Server serves a small personal fleet of paired devices (typically 1–10 Peers, not thousands of public TLS clients), this bounded burst is completely safe.

---

## Unverified items / verification spike candidates

Primary documentation did not settle four platform-specific behaviors; each is small and straightforward to verify in a short prototype/validation spike:

1. **Windows `MS_PLATFORM_CRYPTO_PROVIDER` under Win32-OpenSSH key-based network logon**: Does `NCryptCreatePersistedKey` / `NCryptOpenKey` / `NCryptSignHash` in CurrentUser scope fail with `ERROR_NO_SUCH_LOGON_SESSION` (`0x80070520`) or `NTE_BAD_KEYSET` (`0x80090016`) over SSH public-key login (like Credential Manager does), or does it succeed?
2. **Windows post-`Clear-Tpm` error code**: When a `.PCPKEY` file still sits in `%LOCALAPPDATA%\Microsoft\Crypto\PCPKSP` after `Clear-Tpm`, does Windows 11 `PCPKsp.dll` return `TPM_20_E_INTEGRITY` (`0x8028009F`) or remap it to `NTE_BAD_KEYSET` (`0x80090016`)—and does failure occur on `NCryptOpenKey` or `NCryptSignHash`?
3. **Windows Scheduled Task (`InteractiveToken`, `LeastPrivilege`) key interoperability**: Confirm a key created by an unelevated terminal `shaman` process opens and signs silently (`NCRYPT_SILENT_FLAG`) from the Scheduled Task Keeper started at logon.
4. **`swtpm 0.7.3` Unix-socket wire framing on `ubuntu-24.04` / `ubuntu-24.04-arm`**: Confirm whether `swtpm socket --tpm2 --server type=unixio,... --flags not-need-init,startup-clear` takes raw TPM 2.0 command bytes or `tcti-swtpm` framing on the data socket, so the CI test `TpmTransport` matches `swtpm 0.7.3` exactly.

---

## Primary sources

- Microsoft Learn — [CNG Key Storage Functions](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-key-storage-functions), [`NCryptOpenStorageProvider`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptopenstorageprovider), [`NCryptCreatePersistedKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptcreatepersistedkey), [`NCryptFinalizeKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptfinalizekey), [`NCryptOpenKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptopenkey), [`NCryptExportKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptexportkey), [`NCryptSignHash`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptsignhash), [`NCryptDeleteKey`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptdeletekey), [`NCryptFreeObject`](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptfreeobject), [`BCRYPT_ECCKEY_BLOB`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/ns-bcrypt-bcrypt_ecckey_blob), [Key Storage Property Identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-property-identifiers), [Key Storage and Retrieval](https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-and-retrieval), [CNG Features (Thread Safety)](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-features).
- `windows-sys` `0.61.2` source (`Win32/Security/Cryptography/mod.rs`, `Win32/Foundation/mod.rs`, `Cargo.toml`).
- Trusted Computing Group — [TPM 2.0 Library Specification (Parts 1–3)](https://trustedcomputinggroup.org/resource/tpm-library-specification/), [TCG TPM v2.0 Provisioning Guidance](https://trustedcomputinggroup.org/resource/tcg-tpm-v2-0-provisioning-guidance/).
- Linux kernel TPM driver — [`drivers/char/tpm/tpmrm-dev.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/char/tpm/tpmrm-dev.c), [`drivers/char/tpm/tpm-dev-common.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/char/tpm/tpm-dev-common.c).
- `systemd` TPM2 utilities & udev rules — [`src/shared/tpm2-util.c`](https://github.com/systemd/systemd/blob/main/src/shared/tpm2-util.c), `tpm-udev` / `tpm2-tss` `60-tpm-udev.rules`.
- Rust TPM 2.0 crates — [`tpm2-protocol`](https://crates.io/crates/tpm2-protocol) & [`tpm2-device`](https://crates.io/crates/tpm2-device) ([`jarkkojs/tpm2-library`](https://github.com/jarkkojs/tpm2-library)), [`tpm-rs/tpm-rs`](https://github.com/tpm-rs/tpm-rs), [`tss-esapi`](https://crates.io/crates/tss-esapi).
- Ubuntu 24.04 `swtpm` packages & manual — [Ubuntu Packages: `swtpm-tools` (noble)](https://packages.ubuntu.com/noble/swtpm-tools), [`swtpm(8)`](https://manpages.ubuntu.com/manpages/noble/en/man8/swtpm.8.html).
- Microsoft WSL TPM tracking — [microsoft/WSL#5178](https://github.com/microsoft/WSL/issues/5178), [microsoft/WSL#10777](https://github.com/microsoft/WSL/issues/10777).
- Tokio & `tokio-rustls` — [`tokio::task::block_in_place`](https://docs.rs/tokio/1.47.1/tokio/task/fn.block_in_place.html), `tokio-rustls 0.26.4` (`src/common/mod.rs:100-119`).
- Shaman codebase — `Cargo.toml`, `crates/shaman-pairing/Cargo.toml`, `crates/shaman-pairing/src/signer.rs`, `crates/shaman-pairing/src/relay/dial.rs`, `src/serving/identity.rs`, `src/serving/identity_store.rs`, `src/serving/identity_store/credential_manager_store.rs`, `src/serving/identity_store/secret_service_store.rs`, `src/login_start/task_scheduler.rs`, `src/login_start/systemd.rs`, `.github/workflows/build.yml`, `docs/adr/0050-*`, `docs/adr/0063-*`, `docs/adr/0081-*`.
