# Where each platform can keep ML-DSA keys

Research for [#1107](https://github.com/jake-tucker/shaman/issues/1107), a ticket of the map
[#1105](https://github.com/jake-tucker/shaman/issues/1105). Read on 2026-12-10.

How each claim is known:

- **[ran]**: run for this report on an M1 Max with macOS 27.2.1, with temporary keys that were never stored, and on
  throwaway iOS 27.2 simulators since deleted.
- **[read]**: the linked primary source says it. Source code is named by file.
- **[inferred]**: follows from what was run or read, but no source says it.
- **[found nothing]**: looked for and not found, which is not the same as documented as unsupported.

No TPM, Windows PC, Linux machine, virtual machine or iPhone was used. What the map measured there is cited as the map's.

## The short answer

| Platform | Hardware ML-DSA today | Otherwise, the best software half of a hybrid |
| --- | --- | --- |
| Apple silicon Mac, macOS 26 or later | Yes, 65 and 87 | Not needed |
| Apple silicon Mac, macOS 11 to 15 | No, the API starts at macOS 26 | Seed in the login keychain |
| macOS virtual machine | P-256 works on a hosted macOS 15 runner. ML-DSA is not settled | Seed in the login keychain |
| iPhone, iOS 27.1 | Yes by Apple's documentation. Not run on a phone | Not needed |
| iOS simulator | The API works, but the keys are software | Not applicable |
| Windows 11 24H2 and later | No | A persisted, non-exportable key in the Microsoft Software Key Storage Provider |
| Older Windows | No, and CNG has no ML-DSA at all | Seed under DPAPI |
| Linux | No TPM in mass production, and released kernels cut replies at 4,096 bytes | Seed sealed to the TPM beside the P-256 key |

Findings that matter most to the design:

1. **Opening the wrong kind of Secure Enclave blob kills the process.** CryptoKit traps instead of throwing when a blob
   of another algorithm or parameter set is opened. The marker must say which type a blob is, and the bridge must never
   guess.
2. **An emulated TPM with ML-DSA exists.** wolfTPM's `fwtpm_server` implements v1.85, so the Linux code can be tested
   before chips arrive. This contradicts the map.
3. **A standards-compliant TPM may offer only ML-DSA-65.** The PC Client profile requires 65 or 87, not both, so the
   map's second strategy will be needed.
4. **Sealing a seed to a TPM does not rest on P-256, even under a P-256 storage key.** Wrapping one with a P-256 key in
   a Secure Enclave does.
5. **The first ML-DSA TPM measured takes 0.58 s to sign with ML-DSA-65**, about 20 times a P-256 signature on the TPM the
   map measured.

## 1. Apple

### Which Macs

- CryptoKit declares `SecureEnclave.MLDSA65` and `SecureEnclave.MLDSA87` from macOS 26, iOS 26, tvOS 26, watchOS 26 and
  visionOS 26. **[read]** (local SDK `CryptoKit.swiftinterface`, arm64e and x86_64; [Apple's reference][se-mldsa])
- Apple publishes no list of chips for it. Its [Platform Security page on quantum-secure cryptography][aps-pqc] names
  ML-DSA-65 and ML-DSA-87 and OS versions only, its [Secure Enclave page][aps-se] lists chips without mentioning ML-DSA,
  and the [WWDC25 session][wwdc] says only that ML-DSA "has Secure Enclave support". **[read]** No statement excluding
  any chip was found. **[found nothing]**

| Mac | Finding |
| --- | --- |
| M1 family | Works. Both sets make, reopen and sign on an M1 Max. **[ran]** |
| M2 and later, A18 Pro | Should work: M1 is the oldest chip macOS 26 and 27 support. **[inferred]** |
| Intel with a T2 | Not settled. Four Intel Macs run [macOS 26][mac26], and the x86_64 SDK declares the types, so code for them builds **[ran]**. Nothing says whether the T2 does it. **[found nothing]** [macOS 27][mac27] lists no Intel Mac. |
| Virtual machine | See below. |

The T2 does not affect what Shaman ships: its release workflows build macOS for `aarch64-apple-darwin` alone. **[read]**
(`.github/workflows/build.yml`)

### Virtual machines do have a Secure Enclave

Research for [#975](https://github.com/jake-tucker/shaman/issues/975) said `SecureEnclave.isAvailable` is false in macOS
virtual machines and asked for a CI check. CI has since answered: on a hosted `macos-15-arm64` runner, which is a virtual
machine, `secure_enclave_is_available` and the tests that make, reopen and sign with P-256 keys all pass. **[read]**
([job log][ci], step "Test the Secure Enclave", 2026-12-06)

Whether such a machine does ML-DSA needs a guest running macOS 26. Apple's [article on guest identities][vm] does not say,
and other projects' logs on `macos-26` runners skip those tests. **Not settled.** Running the two creations below on a
`macos-26` runner would settle it for that host.

### Errors

No API says whether ML-DSA in particular is supported: `isAvailable` speaks of the Secure Enclave as a whole. **[read]**
(`CryptoKit.swiftinterface`) The initialisers throw, so the probe is to make a key and see. What a chip without ML-DSA
throws could not be observed, and no source gives it. **[found nothing]**

Opening blobs, one case per process. **[ran]**

| Blob given to `SecureEnclave.MLDSA87.PrivateKey(dataRepresentation:)` | Result |
| --- | --- |
| Its own | Opens and signs |
| Empty, truncated, zeroed, or its header damaged | Throws `CryptoTokenKit` -3 |
| One bit flipped later, the public key's bytes included | **Opens**, then fails to sign with `CryptoTokenKit` -3 and `AKSError` -536362989 |
| One extra byte at the end | Opens and signs |
| A valid ML-DSA-65 or P-256 blob | **The process traps**: `SEP_MLDSA.swift: Fatal error: 'try!' expression unexpectedly raised an error` |

An ML-DSA-87 blob opened as ML-DSA-65 or as P-256 traps too, so today's bridge would crash on one.

Consequences:

- ADR-0097's error codes already cover the errors that are thrown. A blob from another chip was not tried, but a damaged
  one fails at the first signature with the codes ADR-0096 records for foreign P-256 blobs.
- The public key comes out of the blob unchecked. Signing and verifying once at load stays necessary.
- The trap cannot be caught from Swift or Rust. The marker's type tag must choose the CryptoKit type, and a marker
  edited to name the wrong one would crash the Server each time it loads its identity. A fixed header of Shaman's own
  before the stored blob would let Rust refuse a mismatch first. Blobs here were 2,857 bytes for 87, 2,217 for 65 and
  324 for P-256, but Apple documents no length, so length is a weaker check.

### The macOS 11 bridge

The bridge can offer ML-DSA and still target macOS 11. A static library built with `build.rs`'s own flags and linked by
`clang` for `arm64-apple-macos11.0`, holding an `@_cdecl` function that uses `if #available(macOS 26.0, *)`:

- linked and signed, with minimum OS 11.0, no `LC_RPATH` and no entitlements. **[ran]**
- imported every ML-DSA symbol weakly, which is what lets an older macOS load the binary. **[ran]**
- depended only on libraries under `/System` and `/usr/lib`. **[ran]**

It was not run on a macOS older than 26. The `guard #available` is required: a weak symbol that is missing would otherwise
be called through a null pointer. **[inferred]**

Signing takes the whole message, with an optional context that must match at verification. **[ran]**

### iPhones and the simulator

- iOS 27.1 is above the API's iOS 26 minimum, and Apple states no chip limit, so every iPhone that runs the app should
  have it. **[inferred]** No phone was tried. A phone with the oldest chip iOS 27 supports is the one worth testing.
- In the iOS 27.2 simulator, as an iPhone 17 and as an iPhone 12, `isAvailable` is true and ML-DSA-65, ML-DSA-87 and
  P-256 all sign. **[ran]**
- Simulator keys are not in hardware. Blobs are 7,540 bytes for 87 and 6,036 for 65, exactly FIPS 204's expanded private
  key and public key plus 52 bytes, and signing takes 0.5 to 4 ms. **[inferred]** A simulator test proves the code path
  and says nothing about the chip.

### Times on the M1 Max

Small samples, agreeing with the map's larger ones. **[ran]**

| Operation | Time |
| --- | --- |
| `SecureEnclave.isAvailable`, first call | 2 to 3 ms |
| Make an ML-DSA-87 key | median 15 ms, worst 33 ms of 50 |
| Unwrap a seed with Secure Enclave ML-KEM-1024 | median 4 ms |
| Secure Enclave P-256 key agreement | median 7 ms |

## 2. Windows

### CNG builds

- Microsoft's [algorithm identifiers page][cng-alg] says ML-DSA begins with Windows 11, version 24H2. **[read]**
- The update matters. [AD CS's requirements][adcs] ask for 24H2 or 25H2 with the 2025-10 non-security update (KB5067036)
  or later, and the [general availability post][ms-ga] ties it to the November 2025 update, for Windows 11 and Windows
  Server 2025. **[read]**
- Nothing offers it on Windows 10, Windows 11 23H2 or Windows Server 2022. **[found nothing]** Shaman needs its own ML-DSA
  there.
- `windows-sys` 0.61.2, which Shaman pins, has no ML-DSA identifiers or blob types, so they would be declared by hand.
  **[read]** (crate source)

### The software key storage provider keeps persisted ML-DSA keys

Yes. Two Microsoft sources show it. **[read]**

- [AD CS's instructions][adcs-tpl] enrol with `ProviderName = "Microsoft Software Key Storage Provider"` and
  `KeyAlgorithm = "ML-DSA:44"`.
- .NET's own [tests][dotnet] create named ML-DSA keys in the default provider, sign with them and delete them. They also
  import a 32-byte seed as a named key, through `BCRYPT_PQDSA_PRIVATE_SEED_BLOB`, and check that a key imported without an
  export policy refuses to export its seed or private key.

[`NCryptSignHash`][ncrypt-sign] takes the message itself, unhashed, for pure ML-DSA. **[read]**

### The Platform Crypto Provider

- The map measured `NTE_NOT_SUPPORTED` on Windows 11 25H2.
- **[found nothing]** from Microsoft on ML-DSA in the Platform Crypto Provider, either as supported, planned or refused.
  The general availability post, the [quantum-safe roadmap][ms-road] and [How Windows uses the TPM][ms-tpm] (updated
  October 2026) do not mention it.
- Going around the provider will not help. TPM Base Services passes only a list of allowed TPM 2.0 commands, commands added
  to the specification after a version of Windows ships "are automatically blocked", and since Windows 10 1809 the list is
  fixed in the driver. **[read]** ([Command Blocking][tbs]) v1.85 signs ML-DSA only through new commands, so hardware
  ML-DSA on Windows waits for a Windows update as well as a TPM. **[inferred]**

### TPM vendors

None is in mass production. Dates are the vendors' own.

| Vendor | Part | Status |
| --- | --- | --- |
| SEALSQ | QVault TPM-185 | Engineering samples. TCG certification expected around April 2027. **[read]** ([half-year report][sealsq]) |
| Infineon | OPTIGA TPM SLB 9678 | "Will be coming in 2027". **[read]** ([Infineon][infineon]) wolfSSL [demonstrated][wolf-9678] ML-DSA signing on one in late 2026. |
| Nuvoton | NPCT8xx | NIST validated Nuvoton's ML-DSA [hardware implementation][cavp] on 2026-11-04. It names no TPM. **[read]** A [community tracker][tracker] says samples exist. |
| STMicroelectronics | ST33KTPM-XQ | Only the same tracker names it, as upcoming. ST's own page could not be fetched. |
| Intel, AMD, Microsoft Pluton | Firmware TPMs | **[found nothing]** |

Current SLB 9672, SLB 9673 and ST33K parts advertise post-quantum *firmware updates*, which are not ML-DSA keys, according
to that tracker.

## 3. Linux

### What v1.85 asks of a caller

From the [library specification][tpm-p2], [its commands][tpm-p3] and the [PC Client profile 1.07][ptp], all March 2026.
**[read]**

- The profile makes ML-DSA mandatory, and the TPM "SHALL support either ML-DSA-65 or ML-DSA-87".
- The private key on the wire is the 32-byte seed. A TPM may instead cache the expanded key in a vendor-specific form.
- `TPM2_Sign`, which Shaman sends today, does not support ML-DSA and is deprecated. Signing is either
  `TPM2_SignSequenceStart` then `TPM2_SignSequenceComplete` over the message, or `TPM2_SignDigest` over FIPS 204's
  64-byte μ for a key made with `allowExternalMu`. Support for μ is reported separately.
- The [errata][tpm-err] say a signature may fail with `TPM_RC_NO_RESULT` after too many rejection rounds. Treat it as
  "ask again".

### Response sizes

Computed from the structures, with empty password authorisations. **[inferred]**

| Response | Bytes | Fits in 4,096 |
| --- | --- | --- |
| ML-DSA-65 signature | 3,332 to 3,337 | Yes |
| ML-DSA-87 signature | 4,650 to 4,655 | **No** |
| An ML-DSA-87 public key | 2,592 plus headers | Yes |
| A saved context holding the expanded key, 65 or 87 | over 5,984 or 7,488 | **No** |

The last row matters because the kernel's resource manager behind `/dev/tpmrm0` saves and reloads each key's context
around every command, through the same buffer (`tpm2-space.c`). Whether 65 works on a 4,096-byte kernel therefore depends
on the TPM saving only the seed. `TPM_PT_MAX_OBJECT_CONTEXT` bounds it. **[inferred]**

### Kernel

- `TPM_BUFSIZE` is 4,096 in Linus's tree at 7.4-rc6, and the drivers fail a longer response with `EIO`. **[read]**
  ([`tpm_command.h`][k-buf], `tpm_tis_core.c`, `tpm_crb.c`)
- A series raising it to 8,192 and adding the profile's chunked transfers was [applied by the maintainer][k-v6] on
  2026-10-30, and linux-next already has 8,192. **[read]** 7.5 is the likely first release. **[inferred]** No backport was
  looked for.
- Shaman treats `EIO` as a lost handle and reloads the key, so an ML-DSA-87 signature on an older kernel would look like a
  TPM that keeps dropping its key. The size has to be checked before choosing 87, not discovered by signing.
  **[inferred]** (`src/serving/hardware/linux.rs`)

### Emulators and libraries

| Software | ML-DSA |
| --- | --- |
| `libtpms`, `swtpm` | No. It is [planned for libtpms 0.11][libtpms], which has no date: on 2026-11-30 the maintainer was still waiting for the TCG's v1.85 code. A [draft swtpm change][swtpm] waits on it. **[read]** |
| TCG reference code | Stops at v1.84 ([releases][tcg-code]). **[read]** |
| wolfTPM `fwtpm_server` | **Yes**, since 4.1.0 in July 2026: 44, 65 and 87, with all eight new commands. **[read]** ([documentation][fwtpm]) Not run here. |
| `tpm2-protocol` 1.2.7, the newest | No algorithm, command or property for it. Frames are capped at 4,096 and `TPM2B_PRIVATE` at 1,408. **[read]** (crate source) |

`fwtpm_server` speaks the Microsoft simulator and swtpm protocols over TCP, and is GPLv3 or commercial. Run as a separate
process in CI it links nothing into Shaman. It does not implement external μ, leaves some behaviour to its authors' reading
of the specification, and cannot show the kernel's size limit, since tests reach it directly.

Shaman's `FRAME_CAPACITY` of 4,096 has to grow, and the ML-DSA frames need either upstream support in `tpm2-protocol` or a
few hand-written ones. Its seal and unseal frames already exist.

### Speed

wolfSSL [measured][qvault-bench] a SEALSQ QVault over SPI: ML-DSA-65 takes 581 ms to sign and 2,045 ms to make a key.
**[read]** It gives no figure for 87. `HardwareSigner` allows 5 s per signature and queues 16, so about nine handshakes
arriving together would exceed it. **[inferred]**

## 4. The software half of a hybrid

Every option here hands a 32-byte seed, or the use of it, to software. None stops an attacker who runs as the same user
while the Server is running. They differ in whether that attacker takes the key away for good, and in what a stolen disk or
backup is worth. The table is **[inferred]** from the sources cited below it, except where marked.

| Keeping | Copied file or backup | Same user, live | Does the wrapping rest on P-256? |
| --- | --- | --- | --- |
| Owner-only file, any platform | Seed lost | Seed taken | No wrapping |
| macOS login keychain | Protected by the login password | Seed taken if the item's access list admits it | No |
| macOS, Secure Enclave P-256 key agreement, then keychain | Useless without this Mac, **unless P-256 is broken** | As the keychain, and the blob must be opened on this Mac | **Yes** |
| macOS, Secure Enclave ML-KEM-1024 | Useless without this Mac | Same | No, but it needs macOS 26, where ML-DSA itself is available |
| Windows DPAPI | Protected by the user's logon secret | Seed taken | No |
| Windows Software Key Storage Provider, non-exportable | Protected by Windows, on the user's account | Can sign. Extraction needs an attack on Windows' own storage | No |
| Windows, as above with VBS | Bound to this PC | Can sign, not extract | No. ML-DSA support **[found nothing]** |
| Windows, wrapped by a Platform Crypto Provider key | Useless without this TPM, unless that key is broken | Seed taken by asking for the unwrap | **Yes** with a P-256 key. An RSA key falls to a quantum computer too |
| Linux Secret Service | Protected by the keyring's password | Seed taken while unlocked | Not examined |
| **Linux, sealed to the TPM** | Useless without this TPM | Seed taken by asking for the unseal | **No** |

### TPM sealing does not rest on the storage key's curve

A child object's secret part is encrypted and authenticated with symmetric keys derived from `seedValue`, a secret in the
parent's private area, not from its elliptic-curve key. Diffie-Hellman is used only to *duplicate* objects to another TPM.
**[read]** ([Part 1][tpm-p1], clauses 19.4, 19.5 and 20.2) So someone who computes the P-256 storage key's private half from
its public one still cannot open the blob. **[inferred]** The template's cipher is AES-128.

Two limits:

- **The bus.** On a discrete TPM, `TPM2_Unseal` returns the seed over the board's wires unless a session encrypts it. A
  session salted to a P-256 storage key puts that transcript back on P-256. Firmware TPMs have no such bus. **[inferred]**
- **Extraction.** Today's P-256 key can only be *used* by a same-user attacker. A sealed seed can be *taken*, and works
  elsewhere for good. The hybrid stays bound to the machine only through its P-256 half, so if P-256 falls, a seed once
  taken is the whole identity.

### The best choice for each

- **macOS 11 to 15: the login keychain, unwrapped.** Wrapping by Secure Enclave P-256 binds the file to the Mac against an
  ordinary thief, but adds nothing against the attacker this map is about: the blob holds the wrapping key's public half
  **[ran]**, so a P-256 break opens it. The login keychain file is itself modest: Apple's published source encrypts with
  3DES under a key from 1,000 rounds of PBKDF2-HMAC-SHA1 over the password. **[read]** ([`dbcrypto.cpp`][dbcrypto], as
  released) FileVault matters more than either.
- **Windows 11 24H2 and later: a named key in the Software Key Storage Provider, no export policy, current user.** Keys are
  isolated in the LSA process and "never present in the application process". **[read]** ([Key Storage and
  Retrieval][ksp]) That is better than a seed in Shaman's memory. Its file lives under `%APPDATA%`, which roams where roaming
  profiles are used, so it may not stay on one PC. **[inferred]**
  - [`NCRYPT_REQUIRE_VBS_FLAG`][vbs] would be stronger, as it keeps keys from the rest of Windows and needs a TPM.
    Microsoft still marks it prerelease and does not list the algorithms it takes. One test on a real PC would settle it.
- **Older Windows: DPAPI.** On a domain, anyone holding the domain's [DPAPI backup keys][dpapi-bk] can decrypt any user's
  data. **[read]**
- **Linux: seal the seed under the same storage key, inline in the marker.** It needs no desktop keyring, keeps the single
  atomic write, and adds one command, `TPM2_Unseal`. A sealed object holds at most 128 bytes, enough for the seed. **[read]**
  ([Part 3][tpm-p3])
- **No TPM and no keyring:** only the file remains, as ADR-0096 already says. That is strategy 4, not a hybrid.

## 5. Probing

Ask in this order and stop at the first yes.

### macOS and iOS

1. `SecureEnclave.isAvailable`. No means strategy 4.
2. Not macOS 26 or later means strategy 3.
3. Make an ML-DSA-87 key, sign, verify, and drop it. Then try 65. Otherwise strategy 3.

About 35 ms here. CryptoKit's key exists only as the blob it returns, so dropping it leaves nothing, and nothing prompted.
**[ran]** for the calls, **[inferred]** for "nothing": no listing of the chip's keys exists to check. Do not conclude from a
failure alone that a chip lacks ML-DSA: ADR-0097's lock errors mean "ask later".

### Windows

1. Open the Platform Crypto Provider and ask `NCryptIsAlgSupported` for `"ML-DSA"`, then for P-256. This is ADR-0097's
   probe with one more question, and the map saw today's answer.
2. A yes does not say which parameter sets. `NCryptCreatePersistedKey` with a null name makes "an ephemeral key that is not
   persisted" **[read]** ([reference][ncrypt-create]), so set the parameter set to 87, finalize silently, and free it. .NET's
   tests do this with the software provider. Whether the Platform Crypto Provider honours a null name was not tested.
3. Ask the Software Key Storage Provider the same for the hybrid's software half.

Never use a named key to probe: a crash between finalizing and deleting leaves it behind.

### Linux

1. Open `/dev/tpmrm0`, as now.
2. Send `TPM2_GetCapability` for `TPM_PT_ML_PARAMETER_SETS` (`0x131`). Bit 4 is ML-DSA-65, bit 5 is 87, bit 6 external μ.
   **[read]** ([Part 2][tpm-p2]) An older TPM returns some other property or none, so check the tag that comes back.
3. Read `TPM_PT_MAX_RESPONSE_SIZE` and `TPM_PT_MAX_OBJECT_CONTEXT`.
4. Learn the kernel's limit without troubling the TPM: write 4,097 bytes whose header claims a longer frame. The driver
   checks the size first, so a 4,096-byte kernel answers `E2BIG` and an 8,192-byte one `EINVAL`. **[inferred]** from
   `tpm_common_write`, not run.

Offer 87 only where the TPM, its context size and the kernel all allow it. Nothing is created, so nothing is left. The two
halves of a hybrid then need only what today's probe finds.

## Where this disagrees with what the map says

- **"No TPM or emulator found so far does ML-DSA."** wolfTPM's `fwtpm_server` does, and three vendors have silicon beyond
  paper: SEALSQ samples, an Infineon part demonstrated running, and Nuvoton's validated design.
- **Hybrid as "the ordinary choice on Windows and Linux".** It is also the choice on a Mac with macOS 11 to 15, which gains
  hardware ML-DSA just by upgrading its OS.
- The premises that Macs sign ML-DSA in hardware, and that Windows and Linux do not today, held up.

## Not settled

1. Whether a macOS 26 or 27 virtual machine does ML-DSA in its Secure Enclave. A `macos-26` CI runner can answer.
2. Whether a T2 Mac on macOS 26 does, and what it throws if not.
3. ML-DSA on a physical iPhone with iOS 27.1.
4. Whether VBS-protected keys can be ML-DSA.
5. What the Platform Crypto Provider does with a null key name.
6. How large v1.85 TPMs' saved contexts are, which decides whether ML-DSA-65 works on today's kernels.

[se-mldsa]: https://developer.apple.com/documentation/cryptokit/secureenclave/mldsa87
[aps-pqc]: https://support.apple.com/guide/security/secc7c82e533/web
[aps-se]: https://support.apple.com/guide/security/secure-enclave-sec59b0b31ff/web
[wwdc]: https://developer.apple.com/videos/play/wwdc2025/314/
[mac26]: https://support.apple.com/en-us/122867
[mac27]: https://support.apple.com/127255
[ci]: https://github.com/jake-tucker/shaman/actions/runs/47659610931/job/146113900638
[vm]: https://developer.apple.com/documentation/virtualization/using-icloud-with-macos-virtual-machines
[cng-alg]: https://learn.microsoft.com/en-us/windows/win32/seccng/cng-algorithm-identifiers
[adcs]: https://learn.microsoft.com/en-us/windows-server/identity/ad-cs/ml-dsa-overview
[adcs-tpl]: https://learn.microsoft.com/en-us/windows-server/identity/ad-cs/configure-ml-dsa-certificate-templates
[ms-ga]: https://techcommunity.microsoft.com/blog/microsoft-security-blog/post-quantum-cryptography-apis-now-generally-available-on-microsoft-platforms/4469093
[dotnet]: https://github.com/dotnet/runtime/blob/main/src/libraries/Common/tests/System/Security/Cryptography/AlgorithmImplementations/MLDsa/MLDsaCngTests.Windows.cs
[ncrypt-sign]: https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptsignhash
[ncrypt-create]: https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptcreatepersistedkey
[ms-road]: https://www.microsoft.com/en-us/security/blog/2025/08/20/quantum-safe-security-progress-towards-next-generation-cryptography/
[ms-tpm]: https://learn.microsoft.com/en-us/windows/security/hardware-security/tpm/how-windows-uses-the-tpm
[tbs]: https://learn.microsoft.com/en-us/windows/win32/tbs/command-blocking
[sealsq]: https://www.sealsq.com/hubfs/SEALSQ%20H1%20Report%202026_version%2011.09.2026_Final3.pdf
[infineon]: https://www.infineon.com/technology/post-quantum-cryptography
[wolf-9678]: https://www.wolfssl.com/wolftpm-now-supports-the-infineon-slb9678-with-post-quantum-cryptography/
[cavp]: https://csrc.nist.gov/projects/cryptographic-algorithm-validation-program/details?product=22058
[tracker]: https://github.com/tpm2dev/tpm.dev.tutorials/blob/master/PQC/pqc-ready-tpm.md
[tpm-p1]: https://cdn.trustedcomputinggroup.org/production/Trusted_Platform_Module_2_0_Library_Part_1_Architecture_Version_185_pub_2a3392dc49.pdf
[tpm-p2]: https://cdn.trustedcomputinggroup.org/production/Trusted_Platform_Module_2_0_Library_Part_2_Structures_Version_185_pub_c0a962a931.pdf
[tpm-p3]: https://cdn.trustedcomputinggroup.org/production/Trusted_Platform_Module_2_0_Library_Part_3_Commands_Version_185_pub_87a5c10230.pdf
[tpm-err]: https://cdn.trustedcomputinggroup.org/production/Eratta_Trusted_Platform_Module_2_0_Library_Version_185_pub_17260f83c0.pdf
[ptp]: https://trustedcomputinggroup.org/wp-content/uploads/PC-Client-Specific-Platform-TPM-Profile-for-TPM-2p0-v1p07_Pub.pdf
[k-buf]: https://github.com/torvalds/linux/blob/07aa4b02beee/include/linux/tpm_command.h
[k-v6]: https://www.mail-archive.com/linux-integrity@vger.kernel.org/msg06302.html
[libtpms]: https://github.com/stefanberger/libtpms/issues/475
[swtpm]: https://github.com/stefanberger/swtpm/pull/1099
[tcg-code]: https://github.com/TrustedComputingGroup/TPM/releases
[fwtpm]: https://github.com/wolfSSL/wolfTPM/blob/c3c3272e8f11/docs/fwtpm/post-quantum.md
[qvault-bench]: https://github.com/wolfSSL/wolfTPM/blob/c3c3272e8f11/examples/pqc/README.md
[dbcrypto]: https://github.com/apple-oss-distributions/Security/blob/Security-61901.120.67/securityd/src/dbcrypto.cpp
[ksp]: https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-and-retrieval
[vbs]: https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptcreatepersistedkey
[dpapi-bk]: https://learn.microsoft.com/en-us/windows/win32/seccng/cng-dpapi-backup-keys-on-ad-domain-controllers
