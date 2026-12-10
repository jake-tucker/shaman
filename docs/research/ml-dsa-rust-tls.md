# ML-DSA in Rust, rustls and X.509

Research for [#1106](https://github.com/jake-tucker/shaman/issues/1106), part of the map
[#1105](https://github.com/jake-tucker/shaman/issues/1105). Done on 2026-12-10 against `main` at `64aa89ff6`.

Each finding says how it is known:

- **[ran]**: a throwaway spike, outside the repository, on an Apple silicon Mac with macOS 27.2 and Rust 1.99.1.
- **[read]**: the source, specification or first-party document linked beside it.
- **[inferred]**: reasoning from the two above. Not tested.

Key storage on each platform, the short code's PAKE and the repository's own assumptions are covered by sibling tickets.

## Answer

1. **It works today with the pinned rustls 0.23.43.** A mutual TLS 1.3 handshake with ML-DSA-87 certificates on both
   sides completes through rustls's public traits, with `ring` and Shaman's own `tls13_provider()` elsewhere. ML-DSA-65
   and both hybrids below work the same way, and so does a handshake signed by Secure Enclave keys. No fork or patch is
   needed. **[ran]**
2. **`libcrux-ml-dsa` is the natural crate**: pure Rust, partly verified, the same family as the ML-KEM Shaman ships,
   about 347 KB in a `dist` build. It is pre-release, had four advisories in 2026 and does not zeroize keys.
3. **Certificates must be written by hand** (about 30 lines of DER). `rcgen` cannot name ML-DSA without `aws-lc-rs`.
4. **The hybrid should be one composite signature in `CertificateVerify`.** It costs no extra round trip, and both halves
   are checked before any application data flows. **The map's pair, P-256 with ML-DSA-87, is in no standard.** RFC 10073
   pairs P-256 with ML-DSA-44 and 65, and ML-DSA-87 with P-384 and others.
5. **Size**: a mutual ML-DSA-87 handshake is 27,158 bytes against 3,879 today. A third of that is self-signatures nobody
   checks. Dropping them gives 17,896 bytes, and raw public keys 17,570. Over QUIC the server's flight passes the
   anti-amplification limit and costs one more round trip, even with raw keys.

## 1. Crates

### Comparison

| | `libcrux-ml-dsa` 0.0.12 | RustCrypto `ml-dsa` 0.1.3 | `aws-lc-rs` 1.19.0 | `fips204` 0.5.0 | `ring` 0.17.14 |
|---|---|---|---|---|---|
| ML-DSA-65 and 87 | yes | yes | yes, stable API since 1.18 | yes | **no** |
| Language | Rust | Rust | C and assembly | Rust, no `unsafe` | - |
| Assurance | partly verified in F* | "never been independently audited" | `mldsa-native`: proofs of memory safety | tests, no audit claimed | - |
| Added size, `dist` | 347 KB | 182 KB | 1,738 KB | 314 KB | - |
| Added size, `size` | 165 KB | 83 KB | 765 KB | 83 KB | - |
| Sign 87, median | 291 us | 300 us | 126 us | 429 us | - |
| Verify 87, median | 80 us | 55 us, key already expanded | 46 us | 185 us | - |
| Key from a 32-byte seed | yes | yes | yes | yes | - |

Sizes are stripped binaries over a base that already holds Shaman's TLS provider, using the profiles in the root
`Cargo.toml`, with key generation, signing and verification at both sets. Times are medians of 300 on a busy machine, so
take them as orders of magnitude. **[ran]**

`libcrux-ml-dsa` 0.0.12 was measured, not the newer 0.0.13, because it pins the same `libcrux-sha3` 0.0.12 as the
`libcrux-ml-kem` Shaman locks. The crates pin each other with `=`, so **`libcrux-ml-kem` and `libcrux-ml-dsa` should move
together**, or the binary carries two copies of SHA-3. **[read: both `Cargo.toml` files]**

### `libcrux-ml-dsa`

- **Verified in part.** Its README says "the portable and AVX2 code for field arithmetic, NTT polynomial arithmetic, and
  serialization is formally verified". That is not the whole algorithm.
  [read: [README](https://docs.rs/crate/libcrux-ml-dsa/0.0.13/source/README.md)]
- **The proofs are not currently run in full by its CI** ([#1529](https://github.com/celabshq/libcrux/issues/1529), open).
- **Pre-release.** The project asks anyone using it in production to
  [get in touch](https://github.com/celabshq/libcrux#readme).
- **Four advisories in 2026, all fixed by 0.0.9**:
  [0076](https://rustsec.org/advisories/RUSTSEC-2026-0076.html) (a malformed signature panics the verifier),
  [0077](https://rustsec.org/advisories/RUSTSEC-2026-0077.html) (a norm check was wrong, so invalid signatures passed),
  [0125](https://rustsec.org/advisories/RUSTSEC-2026-0125.html) and
  [0126](https://rustsec.org/advisories/RUSTSEC-2026-0126.html) (AVX2 only). None is open against 0.0.12.
- **No zeroization.** The README's list of crates that zeroize leaves ML-DSA out, and
  [#1387](https://github.com/celabshq/libcrux/issues/1387) is open. Shaman would wipe the seed and the expanded key
  itself, as `kx.rs` already does for ML-KEM. Copies left on the stack stay out of reach.
- **Avoid `sign_mut` into a reused buffer**: unused hint bytes are not cleared, so the signature fails to verify
  ([#1618](https://github.com/celabshq/libcrux/issues/1618), open). `sign` starts from zeroes.
- **Signing gives up after 814 attempts**, where NIST's
  [pending corrections](https://csrc.nist.gov/pubs/fips/204/final) raise the minimum to 821
  ([#1706](https://github.com/celabshq/libcrux/issues/1706)). The chance of reaching either is negligible.
- **Builds for every target Shaman ships**: it compiled for iOS, Windows x64 and arm64, and Linux x64 and arm64, from a
  Mac without a cross toolchain, being pure Rust. Nothing was linked or run for those targets. **[ran, compile only]**
- **Stack**: key generation, signing and verification at 87 fit in a 176 KiB thread stack in a release build on arm64. A
  debug build was not measured. **[ran]**

### The others

- **`ml-dsa`** is the smallest and reads PKCS#8, but is unaudited, reached 0.1.0 only in May 2026 and has had
  [advisories of its own](https://github.com/RustCrypto/signatures/security/advisories), among them a timing leak and
  signatures accepted with repeated hints.
- **`aws-lc-rs`** is the fastest and the best supported by rustls. Its ML-DSA is
  [`mldsa-native`](https://github.com/pq-code-package/mldsa-native), whose C is proved memory-safe and whose assembly is
  proved correct upstream. It brings a second C library beside `ring`, and needs NASM or prebuilt objects on Windows x64.
  [read: [README](https://docs.rs/crate/aws-lc-sys/0.47.0/source/README.md)] It was built here for macOS alone.
- **`ring`** has no ML-DSA, and the [request for it](https://github.com/briansmith/ring/issues/2891) (December 2026) has no
  answer.

### Seeds and interoperability

- [RFC 9881](https://www.rfc-editor.org/rfc/rfc9881.html#section-6) recommends storing the 32-byte seed. A seed cannot be
  recovered from an expanded key, so **store the seed from the start**. **[read]**
- **CryptoKit**: one seed gives the same ML-DSA-65 and 87 public keys in `libcrux` and CryptoKit. `libcrux` verifies
  CryptoKit's signatures, and CryptoKit verifies `libcrux`'s at 87, with and without a context. **[ran]**
- **Test vectors**: `libcrux` verifies RFC 10073's published ML-DSA-65 and 87 signatures. **[ran]**
- **CNG: not run**, as no Windows machine was used. It does pure ML-DSA with a context
  ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-mldsa-examples)), and .NET imports seeds through
  a `PQDSAPRIVATESEEDBLOB`
  ([source](https://github.com/dotnet/runtime/blob/main/src/libraries/Common/src/System/Security/Cryptography/PqcBlobHelpers.cs)),
  so it should interoperate. **[inferred]**

## 2. TLS 1.3

### Standing

| What | Status on 2026-12-10 |
|---|---|
| `mldsa65` `0x0905`, `mldsa87` `0x0906` | [draft-ietf-tls-mldsa-06](https://datatracker.ietf.org/doc/draft-ietf-tls-mldsa/): approved, in the RFC Editor's queue, Informational |
| The code points | in [IANA's registry](https://www.iana.org/assignments/tls-parameters/tls-parameters.xhtml#tls-signaturescheme), "Recommended: N" |
| ML-DSA in X.509 | [RFC 9881](https://www.rfc-editor.org/rfc/rfc9881.html), October 2025 |
| TLS 1.3 itself | [RFC 9846](https://www.rfc-editor.org/rfc/rfc9846.html) replaced RFC 8446 in July 2026 |

The signature is pure ML-DSA with an **empty** FIPS 204 context, never HashML-DSA. The same draft asks that the
certificate's key use the matching algorithm identifier. **[read]**

### What rustls 0.23 allows

Everything needed is public. **[ran]**

| Piece | How |
|---|---|
| Scheme | `SignatureScheme::ML_DSA_65` and `ML_DSA_87` exist; a private one is `SignatureScheme::Unknown(0xFE..)` |
| Signing | `sign::SigningKey` and `sign::Signer`, as `TlsKey` in `signer.rs` does now |
| Algorithm | `SignatureAlgorithm::Unknown(0)`, which nothing in TLS 1.3 depends on |
| Verifying | a `SignatureVerificationAlgorithm` over `libcrux`, listed in a `WebPkiSupportedAlgorithms` |
| Both verifiers | `verify_tls13_signature` with that list; offer its schemes from `supported_verify_schemes` |

So the change in Shaman is small:

- **Add the algorithms to the provider** in `shaman-tls`. `PinnedServerKey` and `PinnedPeers` check signatures through
  webpki verifiers built on that provider. Such a verifier refused an ML-DSA-87 certificate with today's provider and
  accepted it once the algorithms were added. **[ran]**
- **Offer only the schemes Shaman accepts.** With P-256 left out of `supported_verify_schemes`, a P-256 peer fails with
  `NoSignatureSchemesInCommon` and never gets as far as its key. **[ran]**

Wrong keys on either side were refused, as was a composite with either half forged. All 25 pairings of five kinds of
identity completed, so the two sides need not use the same strategy. **[ran]**

A signature is still made synchronously inside the handshake, as now. Two Secure Enclave ML-DSA-87 signatures made a
whole loopback handshake about 39 ms. **[ran]**

### Things to settle beside it

- **rustls has deprecated its `ring` provider.** Since 0.23.48 (3 December 2026), `ring::default_provider()` warns,
  "because *ring* does not support post-quantum algorithms"
  ([release](https://github.com/rustls/rustls/releases/tag/v%2F0.23.48)). It still works: the spike gave the same results
  on 0.23.48. But `clippy -D warnings` will fail until Shaman allows the warning, builds the provider from its parts or
  moves to `aws-lc-rs`. **[ran, read]**
- **The pinned 0.23.43 has open advisories.**
  [GHSA-w44r-93j7-qv28](https://github.com/rustls/rustls/security/advisories/GHSA-w44r-93j7-qv28), fixed in 0.23.46,
  matters here: one forged `ServerHello` makes a client's later handshakes with that name offer only X25519.
  [GHSA-2mjx-qc3c-rqvc](https://github.com/rustls/rustls/security/advisories/GHSA-2mjx-qc3c-rqvc) is fixed in 0.23.45 and
  0.23.47. **[read]**
- **Pairings should accept X25519MLKEM768 alone.** `tls13_provider()` still offers X25519, P-256 and P-384. Signatures do
  not protect a session whose key exchange can be broken: an attacker can relay the handshake untouched, compute the keys
  and then take the session over. With a clean break, no fallback is needed. **[inferred]**

## 3. Certificates

- **`rcgen` 0.14.12 cannot do it as Shaman builds it.** `PKCS_ML_DSA_65` and `87` exist only with its `aws_lc_rs` feature,
  and `SignatureAlgorithm`'s fields are private, so an outside `SigningKey` cannot name another algorithm.
  [read: [source](https://docs.rs/crate/rcgen/0.14.12/source/src/sign_algo.rs)]
- **By hand is short.** The spike writes an X.509 v3 certificate with a subject and a SAN in about 30 lines. The
  to-be-signed bytes go to whatever holds the key, so a hardware key needs nothing special. Secure Enclave identities
  of three kinds (65, 87 and the hybrid) were certified and used this way. **[ran]**
- **The algorithm identifiers** are `2.16.840.1.101.3.4.3.18` (65) and `.19` (87), with parameters absent. The public key
  fills the BIT STRING with no further wrapping. [read: [RFC 9881](https://www.rfc-editor.org/rfc/rfc9881.html#section-2)]
- **`x509-parser` 0.18.1 reads them**: the raw SPKI comes out right, and the key itself as `PublicKey::Unknown`. It
  cannot verify them. `webpki` parses them and, given the algorithms above, verifies them. **[ran]**
- **`proof.rs` needs the same verifier**, as it checks signatures with `ring` directly. Its message is already bound to a
  context, the Relay and the key. The key's bytes are in the message, so it grows by about 2.6 KB. **[read]**

### Leaving the self-signature out

Shaman pins the key and never checks the certificate's self-signature, which at 87 is 4,627 of 7,419 bytes.

| Form | Leaf at ML-DSA-87 | Notes |
|---|---|---|
| Self-signed | 7,419 bytes | as today |
| Unsigned, [RFC 9925](https://www.rfc-editor.org/rfc/rfc9925.html) | 2,788 bytes | a standard form for exactly this; still carries extensions |
| Raw public key, [RFC 7250](https://www.rfc-editor.org/rfc/rfc7250.html) | 2,614 bytes | in rustls 0.23; carries the key alone |

All three completed mutual handshakes in rustls. **[ran]** An unsigned certificate fits Shaman better, because the
enrollment certificate carries the Invite's token in its common name, which a raw key has no room for. The token stays authenticated, since
`CertificateVerify` covers the certificate. It also saves a hardware signature each time one is made. **[inferred]**

## 4. Hybrid identities

### The ways

| Way | Standing | In rustls 0.23 | Extra round trips |
|---|---|---|---|
| A. Composite key and signature | [RFC 10073](https://www.rfc-editor.org/rfc/rfc10073.html) (November 2026); TLS use in [draft-ietf-tls-composite-mldsa-00](https://datatracker.ietf.org/doc/draft-ietf-tls-composite-mldsa/), in working group last call with no code points yet | **works** **[ran]** | none |
| B. Dual certificates, two signatures | [draft-yusef-tls-pqt-dual-certs-03](https://datatracker.ietf.org/doc/draft-yusef-tls-pqt-dual-certs/), an individual draft; pairs P-256 only with ML-DSA-44 | no: its delimiter is not a legal entry, and the signature callback sees only the first certificate | none |
| C. A second proof bound by an exporter | a homemade protocol; [RFC 9266](https://www.rfc-editor.org/rfc/rfc9266.html) defines the binding, [RFC 9261](https://www.rfc-editor.org/rfc/rfc9261.html) a standard form rustls lacks | exporter works **[ran]**; the proof is Shaman's own | **one**, for the client |
| D. A second key or signature inside the certificate | [RFC 9763](https://www.rfc-editor.org/rfc/rfc9763.html) relates two certificates | - | does not count: it proves nothing live |

### A is the best fit

The composite of RFC 10073 signs one message with both keys:

```text
M'  = "CompositeAlgorithmSignatures2025" || Label || len(ctx) || ctx || SHA-512(M)
sig = ML-DSA.Sign(M', ctx = Label) || ECDSA-Sign(M')
key = ML-DSA public key || uncompressed P-256 point
```

TLS sees one opaque scheme. The P-256 half is ordinary ECDSA over SHA-256, so the TPM needs nothing new, and the ML-DSA
half is software. The spike's implementation:

- verifies RFC 10073's published vector for `id-MLDSA65-ECDSA-P256-SHA512`; **[ran]**
- completes mutual handshakes with both halves in software, and with the P-256 half in the Secure Enclave; **[ran]**
- refuses a signature with either half forged. **[ran]**

**The gap is the pairing of algorithms.** For P-256 and ML-DSA, RFC 10073 defines only 44 and 65:

| Choice | Standard | Key | Signature | Note |
|---|---|---|---|---|
| ML-DSA-65 + P-256 | `1.3.6.1.5.5.7.6.45` | 2,017 | up to 3,381 | the one the RFC recommends by default |
| ML-DSA-87 + P-384 | `id-MLDSA87-ECDSA-P384-SHA512` | 2,689 | up to 4,731 | the one it recommends for level 5; needs P-384 in the TPM |
| **ML-DSA-87 + P-256** (the map's) | **none** | 2,657 | up to about 4,699 | same recipe with a label and identifier of Shaman's own |

The third is sound by the RFC's own argument: either half alone keeps it unforgeable, and the RFC says it did not try to
match the halves' strengths. But it would be Shaman's own algorithm, with no test vectors and no other implementation.
Shaman talks only to itself, so that costs assurance more than interoperability. **[inferred]**

Until IANA assigns code points, any composite needs a private one, from `0xFE00` to `0xFFFF`
([RFC 9846](https://www.rfc-editor.org/rfc/rfc9846.html#section-4.3.3)).

### Stripping, and other caveats

- **Stripping is a question of what the verifier accepts.** RFC 10073 gives weak non-separability: a split-off ECDSA half
  still verifies over `M'`, with only the prefix as evidence, while the ML-DSA half fails outside the composite because
  its context is the label ([section 9.2.3](https://www.rfc-editor.org/rfc/rfc10073.html#section-9.2.3)).
  [RFC 9955](https://www.rfc-editor.org/rfc/rfc9955.html#section-5) warns that enforcing the hybrid at its intended
  recipient does not help any *other* system that accepts a component key. **[read]**
- **So never use a component key alone.** RFC 10073 says key reuse "MUST be avoided"
  ([section 9.3](https://www.rfc-editor.org/rfc/rfc10073.html#section-9.3)). For Shaman:
  - make a **new** P-256 key for the hybrid; do not reuse the old identity key, which old versions still accept;
  - make a new ML-DSA key when moving between the hybrid and software alone;
  - pin the **whole** tagged key, so one half under another tag is another identity.
- **A verifier that accepts both the hybrid and ML-DSA alone can be downgraded** if ML-DSA is broken
  ([draft, section 5](https://datatracker.ietf.org/doc/html/draft-ietf-tls-composite-mldsa-00#section-5)). Pinning prevents
  this for a known Peer. It does not at first contact, where the Invite or the short code must fix the tag. **[inferred]**
- **What the hybrid buys.** If elliptic curves fall, its security rests on the software ML-DSA key alone. Someone who
  copies that file *and* can break P-256 is in. Until then, the hardware half stops a copied file. **[inferred]**
- **Composites are not strongly unforgeable**, as ECDSA is malleable. The draft explains why TLS does not need that. A
  Relay proof does not either, so long as nothing treats a signature's bytes as unique.

### C, if it is ever needed

An exporter proof could leave the TLS identity alone, but has more to get wrong:

- **The exporter covers the handshake only up to the server's `Finished`**, not the client's certificate
  ([RFC 9846, section 7.1](https://www.rfc-editor.org/rfc/rfc9846.html#section-7.1)). The proof must name both whole
  identities and the role, or it can be reflected or bound to the wrong client.
- **It costs the client a round trip.** rustls gives the server no exporter before the client's `Finished`
  (`HandshakeNotComplete`), so the client cannot check the server's proof until then. **[ran]**
- **Nothing may be sent or acted on before both proofs pass.** A client that sends its request early hands it to
  whoever broke P-256. That rule would live in application code on every path, where A puts it in TLS.

## 5. Size

### Bytes

TLS records in each flight of a mutual handshake over X25519MLKEM768, with no ALPN. The total includes 184 bytes of
session tickets. ECDSA signatures vary, so the P-256 and composite rows move by a few bytes. **[ran]**

| Identity, both sides | Form | Client hello | Server flight | Client flight | Total |
|---|---|---|---|---|---|
| P-256 (today) | self-signed | 1,432 | 1,755 | 508 | 3,879 |
| ML-DSA-65 | self-signed | 1,432 | 10,119 | 8,871 | 20,606 |
| **ML-DSA-87** | self-signed | 1,432 | 13,395 | 12,147 | **27,158** |
| ML-DSA-65 + P-256 | self-signed | 1,432 | 10,323 | 9,076 | 21,015 |
| ML-DSA-87 + P-256 | self-signed | 1,432 | 13,585 | 12,335 | 27,536 |
| ML-DSA-65 | unsigned | 1,432 | 6,806 | 5,558 | 13,980 |
| **ML-DSA-87** | unsigned | 1,432 | 8,764 | 7,516 | **17,896** |
| ML-DSA-87 + P-256 | unsigned | 1,432 | 8,895 | 7,647 | 18,158 |
| ML-DSA-65 | raw key | 1,444 | 6,642 | 5,384 | 13,654 |
| ML-DSA-87 | raw key | 1,444 | 8,600 | 7,342 | 17,570 |
| ML-DSA-87 + P-256 | raw key | 1,444 | 8,730 | 7,471 | 17,829 |

An exporter proof over today's handshake would come to about 18,360 bytes with each ML-DSA-87 key sent, or about 13,130
where the other side already holds it, before framing. The composite adds under 400 bytes to ML-DSA-87 alone: the size
comes from ML-DSA, not from being hybrid.

### TCP

TCP was not timed. These come from [RFC 6928](https://www.rfc-editor.org/rfc/rfc6928.html)'s initial window, the smaller of
ten segments and 14,600 bytes. **[inferred]**

| Path | First window | Self-signed 87 server flight (13,395) | Unsigned or raw 87 (under 8,900) |
|---|---|---|---|
| MTU 1500 | 14,600 | fits, with about 1,200 to spare | fits |
| MTU 1280, as in many tunnels | about 12,400 | **one more round trip** | fits |

Without the self-signatures, no strategy costs a round trip on either path. Stacks may choose a smaller window.

### QUIC

[RFC 9000, section 8.1](https://www.rfc-editor.org/rfc/rfc9000.html#section-8.1) lets a server send only three times what
it has received until the client's address is validated. With X25519MLKEM768 the client's hello fills two 1,200-byte
datagrams, so the server may send **7,200 bytes**.

Measured with quinn 0.11.12 through a proxy adding 50 ms each way and keeping order, with MTU discovery off. Three runs
agreed. **[ran]**

| Identity, both sides | Form | Client ready | First answer |
|---|---|---|---|
| P-256 | self-signed | 1 RTT | 2 RTT |
| ML-DSA-65 | self-signed | 2 RTT | 3 RTT |
| ML-DSA-87, or ML-DSA-87 + P-256 | self-signed | 2 RTT | **4 RTT** |
| ML-DSA-65 | raw key | 1 RTT | 2 RTT |
| ML-DSA-87, or ML-DSA-87 + P-256 | raw key | 2 RTT | 3 RTT |

- **The server's flight** costs the first extra round trip: the log shows it stopping at 7,200 bytes and resuming once the
  client answers. At 87 even a raw key is over the limit.
- **The client's flight** costs the second, for self-signed 87: at about 12,100 bytes it passes quinn's 12,000-byte
  initial window.
- **Unsigned certificates were not timed over QUIC.** At 87 they are over 7,200 bytes, so they should match raw keys. At 65
  the 6,806 bytes of TLS leave little room for QUIC's own overhead, so measure before counting on it. **[inferred]**
- **A client could avoid the server's stall** by padding its first flight to three or four datagrams, which raises the
  allowance. RFC 9000 expressly lets padded datagrams do this. Not tried. **[inferred]**

**Also for [#1064](https://github.com/jake-tucker/shaman/issues/1064)**: QUIC protects its first packets with AES-128-GCM,
which `tls13_provider()` leaves out. With rustls 0.23.43, quinn can be given that suite apart, through `with_initial`. With
**0.23.48 the same code fails**: "a QUIC-compatible TLS13_AES_128_GCM_SHA256 is required for initial packets". A QUIC
provider must therefore include the suite, and something else must keep it from being negotiated for data if that still
matters. **[ran]**

## Against the map's premises

- **"Hybrid: P-256 in hardware and ML-DSA-87 in software"** can be built and works, but no standard defines that pair. The
  standard neighbours are ML-DSA-65 with P-256, and ML-DSA-87 with P-384.
- Nothing found contradicts the rest. The map's key and signature sizes are right.

## Open questions

1. **Which hybrid pair?** Shaman's own ML-DSA-87 + P-256, or a standard one: 65 + P-256, or 87 + P-384 where the TPM
   has P-384. How widely TPMs and the Platform Crypto Provider offer P-384 was not looked at.
   [Mozilla](https://blog.mozilla.org/en/mozilla/post-quantum-transition/) says P-384 is "not believed to be at immediate
   risk from the latest advance", so its half would still count where P-256's might not.
2. **How long does Shaman stay on `ring` in rustls**, now that its provider is deprecated? Moving to `aws-lc-rs` would
   bring ML-DSA and ML-KEM with it, for about 1.7 MB and a C build.
3. **Unsigned certificates, or raw keys** with the Invite's token moved elsewhere?
4. **Is a pre-release, partly verified `libcrux-ml-dsa` acceptable** for the software half and for verifying everyone? A
   verifier bug there affects every identity, hardware ones included.
5. **CNG against `libcrux`** is untested.

## What the spikes were

Five small programs, not kept: the handshake matrix with its refusals; RFC 10073's vectors; CryptoKit and Secure Enclave
interoperability; QUIC through the delaying proxy; and stack use, exporter timing and webpki's verifiers. A sixth measured
size and speed. The matrix ran on rustls 0.23.43 with webpki 0.103.14, and again on 0.23.48 with 0.103.17. All used
temporary keys.
