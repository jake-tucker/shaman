# Where Shaman assumes a P-256 identity

Research for [#1109](https://github.com/jake-tucker/shaman/issues/1109), under the map in [#1105](https://github.com/jake-tucker/shaman/issues/1105). Everything here was read at commit `64aa89ff6b48eef00e161bdf25f233f751f25424`, and line numbers are of that commit.

Claims are from reading the code, unless marked **measured** (run for this report) or **inferred** (follows from the code, not run). ML-DSA in Rust and TLS, platform key storage and the short code's PAKE have tickets of their own; they appear here only where this repository's code would break on them.

## Short answer

- The key is P-256 by declaration at three seams: `IdentitySigner::new`, the hardware stores, and the Swift signers. Those fail loudly when changed.
- What is not loud is mostly on the verifying and upgrading sides. Section 7 lists it. The worst are a P-256 blob that **aborts the process** when CryptoKit's ML-DSA type opens it (measured on macOS), verifiers that accept any algorithm and ignore a second certificate, a Server that mints its identity at startup with nobody to ask, and a floor that is judged only after a TLS handshake the two sides can no longer finish.
- A fingerprint can replace the key everywhere but where a signature is checked. It already commits to the algorithm, because it hashes the whole SubjectPublicKeyInfo, but not to how the key is kept.
- A typical Invite (one LAN address and one Relay) is 384 bytes and 69 modules a side. A 32-byte fingerprint in the present encoding makes it 61; with a single denser encoding, 49.

## 1. Where the key is assumed to be P-256, single or small

### `shaman-pairing`

| Where | Assumption | If it changes |
| --- | --- | --- |
| `crates/shaman-pairing/src/signer.rs:35-42` | `Signer` gives one SPKI and one signature, "ECDSA ... SHA-256, DER" by doc comment only | Types are `Vec<u8>`, so nothing in the compiler objects |
| `signer.rs:59`, `62-74`, `144-163` | `IdentitySigner::new` takes only an uncompressed 65-byte P-256 point | Refused at construction; tested at `signer.rs:370` |
| `signer.rs:126-129`, `172-191` | Certificates are minted through rcgen as `PKCS_ECDSA_P256_SHA256` | Construction refuses first |
| `signer.rs:197-223` | `choose_scheme` offers `ECDSA_NISTP256_SHA256` alone, `algorithm()` is `ECDSA` | Returns `None` in a handshake: late |
| `signer.rs:229-248` | `SoftwareSigner` reads a P-256 PKCS#8 | Refused |
| `lib.rs:99-125` | `IdentityMaterial` is one signer and one certificate | A hybrid needs another shape or a composite inside it |
| `lib.rs:998-1000` and `crates/shaman-tls/src/lib.rs:59-64` | Signature verification is ring's default set | See below |
| `client.rs:141-184` | The pinned key is compared whole, from the end-entity certificate only | `_intermediates` is ignored |
| `lib.rs:164` | `MAX_INVITE_KEY` is 4,096 bytes | ML-DSA-87's SPKI (2,614) and one beside a P-256 key (2,705) fit |

The verifying side is **not** P-256 only. `supported_verify_schemes` returns ring's list (`client.rs:179-183`, `src/serving.rs:3816-3820`), which in rustls 0.23.43 is ECDSA on P-256 and P-384, Ed25519 and RSA. `PinnedPeers::verify_client_cert` admits any key a valid Invite token accompanies (`src/serving.rs:3758-3796`), and `enroll` stores it without looking at its kind (`src/serving.rs:2063-2161`). "P-256 alone is accepted nowhere" therefore needs an explicit check here. Adding ML-DSA to the provider does not remove anything.

### Relay protocol, Relay and its database

| Where | Assumption | If it changes |
| --- | --- | --- |
| `crates/shaman-relay-protocol/src/proof.rs:54-105` | A proof is one signature, checked as P-256, P-384 or Ed25519 | Anything else is `UnsupportedKey` |
| `crates/shaman-relay-protocol/src/lib.rs:215-222` | `Hello` carries one `key`, `Proof` one `signature`; both are opaque bytes | Sizes travel; algorithm and strategy have nowhere to be said |
| `lib.rs:64` | One message is at most 64 KiB | An ML-DSA-87 key is 3,486 characters of base64 and a signature 6,170: they fit |
| `lib.rs:233`, `305-318` | A join and each listed Login carry the whole key | See the list below |
| `crates/shaman-relay/src/connection.rs:318-349` | The key must be one `supports_key` takes, and match the fingerprint in the opening header | A Relay that was not upgraded refuses with `UnsupportedKey` |
| `crates/shaman-relay/migrations/20261008000000_never_reuse_account_ids/up.sql` (`logins`), `20261007000000_remove_logins/up.sql` | `server_key BLOB PRIMARY KEY`, `fingerprint TEXT UNIQUE`; removals are by key | Larger keys store as they are. No column says the algorithm or strategy |
| `crates/shaman-relay/src/joiner.rs:108-195`, `caps.rs:158-279` | Waiting, asked and idle state is keyed by whole key bytes in memory | Works, with a larger map key |

Two effects of size and of the clean break are worth knowing:

- **The list of Logins is cut short far sooner.** The default cap is 64 Logins an Account (`caps.rs:44`), and a test promises that many are listed whole (`listing.rs:208`). **Measured** with the Relay's own `listing::answer` and an 18-character hostname: 361 Logins fit with 91-byte keys, 24 with ML-DSA-65's SPKI, 18 with ML-DSA-87's, 17 with ML-DSA-87 beside P-256, and 642 with a 32-byte fingerprint. The test would not notice, since it pads keys to a constant `LONGEST_KEY = 120` (`listing.rs:101-102`).
- **Old Logins do not leave.** A Login stands until removed, so after a clean break each machine's P-256 Login remains under its Account. It is still counted against the cap (`store.rs:435-445`) and listed. An Account with more than 32 machines would meet the cap while logging them all in again. A Relay's upgrade has to delete or ignore them.

### Short Invites (`src/serving/short_invite.rs`)

- `KEY_FORMS` (`:100-124`) is an exact list of three key encodings with exact lengths, `MAX_KEY` (`:126-135`) is derived from it as 120 bytes, and `heard_hello` (`:364-379`) refuses anything else. A new kind must be added here separately from `supports_key`; nothing ties the two lists together.
- Both identity keys go whole into SPAKE2's identities and the transcript (`:299-318`, `:431-435`), and the redeemer's whole key opens the exchange (`:347-358`). Lengths are `u16`, so they would hold.
- The Invite delivered may be 32 KiB (`:145`). An ML-DSA-87 Invite in today's encoding is under 5 KB.

### `src/serving`: identity, markers and hardware

| Where | Assumption | If it changes |
| --- | --- | --- |
| `src/serving/identity.rs:1631-1644` | A software key is `rcgen::KeyPair::generate()`, which is P-256, read back by `KeyPair::try_from` | Must become a choice |
| `identity.rs:1648-1669`, `hardware.rs:82-99` | Markers name one place and one key. No algorithm field. `deny_unknown_fields` | A hybrid (a hardware key and a software key) fits no variant, and an old marker does not say it is P-256 |
| `identity.rs:692-703`, `1205-1217` | An existing marker, or an unmarked `server-identity.pk8`, is always taken up | An upgrade keeps the P-256 key unless it is made to refuse it |
| `hardware.rs:38-57` | `probe()` answers one yes or no for "hardware" | It cannot say "P-256 yes, ML-DSA no", which the chooser needs |
| `hardware/signer.rs:63-74` | One message in, one DER ECDSA signature out | Types do not object |
| `hardware/windows.rs:319-320`, `454-481`, `489`, `537`, `553-578` | CNG `ECDSA_P256`, a 91-byte key array and a 64-byte signature buffer | Compiler or explicit length checks |
| `hardware/linux.rs:380-400`, `415-440`, `593-622`, `src/serving/p256_der.rs` | P-256 template, coordinates and `(r, s)` | Explicit checks |
| `hardware/linux.rs:81`, `109`, `495` | A TPM frame is at most 4,096 bytes | An ML-DSA-87 signature alone is 4,627, so a signing response cannot be read: late, at the first signature |
| `crates/shaman-macos-enclave/swift/Enclave.swift:83`, `107` | The Swift type is `SecureEnclave.P256.Signing` | See "Opening a blob as the wrong type" |

**Windows Credential Manager.** A credential holds 2,560 bytes (`src/serving/identity_store/credential_manager_store.rs:44`), checked when the key is put (`:219-228`). Today's PKCS#8 is 138 bytes. FIPS 204's expanded private key is 4,032 bytes for ML-DSA-65 and 4,896 for ML-DSA-87, and fits neither; a 32-byte seed does. The failure is late and misleading. `store_answers` decides that the store is usable by a *get* alone (`identity.rs:1438-1440`), so the user would be offered the credential store, consent to it, and only then be refused. It would also appear on Windows alone.

### Thin Client and iOS

- `crates/shaman-thin-client/src/identity.rs:34-41` documents the `KeySigner` as P-256. The check is `IdentitySigner::new`, and its test looks for the text "P-256" (`src/lib.rs:1793`).
- `ios/ShamanUI/Sources/ShamanUI/IdentityKey.swift:30`, `84-109` fix the CryptoKit type. The Keychain item is the bare blob under one account name (`:128`), with nothing saying what kind of key it is.
- The records beside the key handle a change of key well. `reconcile` compares fingerprints, discards what was kept for another key and tells the user to pair again (`identity.rs:128-171`). The trouble is that it only runs once the app has opened a key.

### Opening a blob as the wrong type

**Measured** on Apple silicon with macOS 27.2, using throwaway Secure Enclave keys that were never stored:

| Blob | Opened as | Result |
| --- | --- | --- |
| P-256 (284 bytes) | `SecureEnclave.MLDSA87.PrivateKey` | Process aborts inside the initializer |
| ML-DSA-65 (2,177 bytes) | `SecureEnclave.MLDSA87.PrivateKey` | Process aborts |
| ML-DSA-87 (2,817 bytes) | `SecureEnclave.P256.Signing.PrivateKey` | Process aborts |
| ML-DSA-87 | `SecureEnclave.MLDSA87.PrivateKey` | Opens |

It is a fatal error from a `try!` within CryptoKit, so `do`/`catch` does not see it. If the Swift type is changed over an existing item, the Server dies whenever it first gets its key, and the app would probably die at every launch. The iOS behaviour is **not tested**; only macOS was. The existing tests would pass, because their bad blobs are short text (`"not a key"`, `"not a blob"`), which CryptoKit refuses normally. The kind has to be known before a blob is opened, from a marker field or a different Keychain item.

### Timeouts and counts

| Limit | Value | Where |
| --- | --- | --- |
| TLS handshake, and HTTP/2 beginning | 10 s each | `crates/shaman-pairing/src/redeemer.rs:88`, `src/server.rs:521` |
| One hardware signature, its wait included | 5 s | `src/serving/hardware/signer.rs:35` |
| Signatures waiting on one key | 16, then refused at once | `signer.rs:41` |
| Handshakes at once on the Serving side | 64 | `src/serving.rs:139` |
| A call to a key store or hardware | 5 s, 4 at once | `identity.rs:68`, `identity_store.rs:160` |
| Each Relay step, Server's side | 10 s | `src/server.rs:538` |
| Each Relay step, and taking up a join, Relay's side | 30 s, 15 s | `crates/shaman-relay/src/lib.rs:95-103` |
| Short Invite opening, then each step | 2 s, 10 s | `src/server.rs:522-523` |
| A TLS handshake message in rustls 0.23.43 | 65,535 bytes | `rustls/src/msgs/deframer/handshake.rs:376` |

None is threatened by the timings on the map: 16 ML-DSA-87 signatures at 17.1 ms are 0.27 s. The sharp edge is the queue of 16 against 64 handshakes, which exists today, and which slower signatures would hit more often.

## 2. Where a whole key travels or is stored

"Fingerprint would do" means nothing there checks a signature with the key.

| Place | Today | Fingerprint would do |
| --- | --- | --- |
| Invite `k` | Whole key, base64url (`crates/shaman-pairing/src/lib.rs:350-359`, `src/serving.rs:3842-3851`) | Yes. The key arrives in the TLS certificate and is hashed |
| TLS certificate, both ways | Whole key | No. This is where it is proven |
| `peers.json` `public_key`, beside `id` | Whole key as a JSON array of numbers, and its fingerprint (`src/serving.rs:625-642`, `2146-2152`) | Yes. `id` is already the fingerprint, so the key is redundant |
| `remotes.json` `public_key`, beside `fingerprint` | The same (`redeemer.rs:1984-1989`) | Yes, if the pin is of the fingerprint and a Relay join takes one |
| `revoked-peers.json` | Fingerprints already | Already |
| Relay `Hello` | Whole key | No, unless the Relay stored it at login |
| Relay `Join` | Whole key (`shaman-relay-protocol/src/lib.rs:231-233`) | Yes. `logins.fingerprint` is unique |
| Relay list of Logins | Whole key (`:305-318`) | Yes, and it ends the 18-Login limit |
| Relay `logins.server_key` | Whole key | Only if `Hello` goes on carrying it |
| `RelayMachine.key`, `FetchShortInviteRequest.server_key` (loopback) | Whole key, base64url (`shaman-protocol/src/relay.rs:276-291`, `short_code.rs:188-196`) | Yes. `RelayMachine` already has the fingerprint |
| Short code opening and transcript | Whole keys | Yes for binding; the PAKE ticket decides |
| Offer to pair back | The offer names no key (`shaman-pairing/src/lib.rs:429-449`). The Invite that answers it does, and it is compared with the Peer's key (`src/serving/pair_back.rs:1159`); its token is bound to a whole key in memory (`src/serving.rs:605`) | Yes |
| Server markers | Fingerprint; on Linux also the public blob | The Linux TPM needs its blob |
| Phone's own record | Fingerprint and certificate (`shaman-thin-client/src/identity.rs:86-94`) | Certificate needed |
| Desktop app | Never holds a key: fingerprints only, over the loopback API. It neither shows an Invite nor draws its QR code | Already |

If the Invite carries a fingerprint, the Relay's `Join` must too, or a phone holding only the Invite could not name the Server it wants. The two changes go together.

## 3. What a fingerprint is, and what is shown

It is the lowercase hex BLAKE3-256 of the DER SubjectPublicKeyInfo, 64 characters. Two functions compute it: `shaman_pairing::fingerprint` (`crates/shaman-pairing/src/lib.rs:1176-1178`) and `shaman_relay_protocol::fingerprint` (`proof.rs:73-75`). They agree by having the same body.

**Shown whole**: the Invite preview in `/pair` (`src/tui/render.rs:736-738`), an offer to pair back (`:1008-1010`), a found machine (`:1443`, `:1593`), the Peers in `/serve` (`:2682`), the phone's confirmation and device screens (`ios/.../PairingScreen.swift:285-291`, `DeviceScreen.swift:256-264`), `shaman server identity status` (`src/cli/identity.rs:183-185`) and `shaman-relay logins list`.

**Shown as the first 8 characters** (32 bits): the name of a Peer or machine with no usable hostname, a suffix telling two of one name apart (`crates/shaman-text/src/shown_text.rs:17-33`, `src/serving.rs:644-689`, `src/relays/machines.rs:43-50`), and a found machine whose row has no room. `shaman-relay logins remove` takes 8 or more (`crates/shaman-relay/src/operator.rs:71`). These are labels; nothing is admitted by a prefix.

**Does it commit to an algorithm?** Yes, as computed now. An SPKI holds an AlgorithmIdentifier, so P-256, ML-DSA-65 and ML-DSA-87 keys differ in what is hashed, and whoever checks it parses the same bytes. Four limits:

- It does not commit to a strategy. Nothing in an SPKI says hardware or software, so a key claimed as hardware-backed is only claimed.
- It holds for a hybrid only if one hash covers both keys. Hashing either key alone, or concatenating without lengths, would lose it.
- It is not domain-separated or versioned. A `v2` fingerprint could not be told from today's by looking.
- Pinning by fingerprint makes the hash load-bearing. Today whole keys are compared, and the fingerprint is an index and a label, except for revoked Peers (`src/serving.rs:3783-3788`).

## 4. Where an identity is first made

Nothing makes a key until something asks for one, and everything that asks goes through `IdentityKey::material` (`src/serving/identity.rs:320-330`) to `KeptKey::make` (`:1323`). There is no question before it. A release build tries hardware and, where that is unavailable and nothing is allowed, fails with a typed problem (`:1377-1434`) that a Client then explains. **So today's consent is a refusal that is retried, not a step that comes first.** On a machine with working hardware the key is made silently, and a chooser has to stand before that call.

| Surface | What first needs the key | What it can ask today |
| --- | --- | --- |
| TUI `/serve` | Turning Serving on, or issuing an Invite | Identity modal, then retry (`src/tui/state.rs:5860-5896`, `src/tui/identity_modal.rs:60-72`) |
| TUI `/pair`, `/connect` | Fetching by short code, or redeeming (`src/serving.rs:1340`, `redeemer.rs:422`) | The same |
| TUI `/relay` | Logging in (`crates/shaman-pairing/src/relay/dial.rs:129`) | The same |
| Settings, in the TUI or desktop app | Turning `serving.enabled` on | The problem is returned with the change (`src/server/operations/settings.rs:127-156`); only `/serve` has the modal |
| **Server startup with `serving.enabled` set** | `adopt` starts Serving (`src/server.rs:2198-2201`, `src/serving.rs:1597-1647`) | Nothing. A failure is logged and kept for Clients to show. `serving.enabled` lives in a Config Document, so a synced one mints an identity on a new machine, possibly at login |
| **Relay reconnection at startup** | Each entry recorded as logged in (`src/relays.rs:235-240`, `555`) | Nothing |
| **A leftover Remote being asked anything** | `pairing_client` (`redeemer.rs:1590`) | Nothing |
| `shaman serve invite`, `shaman relay login` | As above, through the Server | Error text with the command to run, exit 1 (`src/cli.rs:321-345`, `649-657`, `src/cli/identity.rs:466-493`) |
| `shaman server identity rotate` | Makes the replacement directly, in hardware or where `SHAMAN_IDENTITY_STORE` says (`identity.rs:761-802`) | `--yes` only; never asks about the kind |
| `shaman server identity reset` | Leaves none; the next use makes one | `--yes` |
| `shaman wsl setup`, desktop WSL setup | Both sides: Windows, and the distro by `__wsl-enable-serving` and `__wsl-redeem` | A preflight, then a consent prompt (`src/wsl/bootstrap.rs:1679-2070`). The command line takes `--allow-software-identity`, for the distro only |
| Desktop app otherwise | Points at `/serve` by a Notice | No identity screen outside WSL setup |
| iPhone | App launch, before any pairing (`ios/Shaman/ShamanApp.swift:215`) | Never asks, except after the chip refuses a key |

**Without a terminal.** No identity command reads standard input (`src/cli/identity.rs:1-8`), and nothing consults whether there is a terminal except to decide whether a short code or a QR code may be printed. A script on a machine without hardware fails with exit 1 and the remedy on standard error. There are two ways to choose in advance: `shaman server identity allow-software system|file`, recorded in `server-identity-policy.json`, and `SHAMAN_IDENTITY_STORE=hardware|system|file`. Both choose a place and not an algorithm. The variable is read by whatever launches the Server and passed to it (`src/main.rs:83-87`), so setting it for a command does nothing once a Server is running.

Two choices already recorded would be reread under new meanings: `allow_software` in the policy file was consent to a P-256 key in software, and it survives an upgrade; and `SHAMAN_IDENTITY_STORE=hardware` would have to say whether a hybrid counts.

## 5. What an Invite holds and its QR code

An Invite is `shaman-v1-` and base64url of JSON with four fields: ways, key, token and hostname. The key and token are base64url inside that JSON, so they are encoded twice. A 91-byte key costs 163 characters, which is 42% of a typical Invite. It is drawn at error correction level L with a two-module margin (`src/invite_qr.rs:19`, `40`).

**Measured** by a throwaway test calling `invite_text`, `InvitePayload`, `parse_invite` and `InviteQrCode::of`. The hostname was 18 characters and addresses were made up. Each cell is bytes of text / QR version / modules a side, without the margin.

| Ways | Today | Fingerprint, present encoding | Whole P-256 key, denser | Fingerprint, denser |
| --- | --- | --- | --- | --- |
| WSL only | 329 / 12 / 65 | 224 / 9 / 53 | 206 / 9 / 53 | 128 / 6 / 41 |
| LAN IPv4 | 333 / 12 / 65 | 228 / 9 / 53 | 209 / 9 / 53 | 130 / 6 / 41 |
| Relay | 342 / 12 / 65 | 237 / 10 / 57 | 225 / 9 / 53 | 146 / 7 / 45 |
| LAN and Relay | 384 / 13 / 69 | 278 / 11 / 61 | 234 / 10 / 57 | 156 / 8 / 49 |
| LAN, overlay network and Relay | 429 / 14 / 73 | 324 / 12 / 65 | 244 / 10 / 57 | 165 / 8 / 49 |
| LAN, global IPv6 and Relay | 460 / 15 / 77 | 354 / 12 / 65 | 260 / 10 / 57 | 181 / 8 / 49 |
| Three IPv4, one IPv6, Relay | 526 / 16 / 81 | 421 / 13 / 69 | 278 / 11 / 61 | 200 / 9 / 53 |
| Three IPv4, two IPv6, two Relays | 668 / 18 / 89 | 562 / 16 / 81 | 344 / 12 / 65 | 265 / 10 / 57 |

"Denser" is one candidate and not a proposal for the format: raw token, raw key or fingerprint, a length-prefixed hostname, then each way as a tag and its raw address (4 or 16 bytes and a port, or a Relay's address less `https://`), all base64url once after `shaman-v2-`. It has no field for a tag of algorithm or strategy; each byte added costs 1.33 characters.

- The fingerprint saves 105 or 106 bytes and 2 to 3 QR versions in the present encoding. Both changes together save 201 to 403 bytes and 5 to 8 versions.
- **The encoding matters as much as the fingerprint.** With several ways, the denser encoding still carrying the whole P-256 key beats a fingerprint in the present one.
- The same bytes as Base45, in the QR code's alphanumeric mode, are smaller again: 37 modules for LAN, 41 for LAN and Relay, 53 for the largest mix. The text is about 12% longer, is upper case and contains spaces, and `has_invite_form` and `opens_as_an_invite` would not recognise it (below).
- Hostname length matters little: from 1 to 63 characters, LAN and Relay runs from 65 to 73 modules today and from 41 to 53 in the last column.

For scale, whole ML-DSA keys with LAN and Relay (**measured**, random bytes of the right length): in today's encoding neither can be drawn (3,730 and 4,869 bytes). Encoded once, ML-DSA-65 does fit, at version 39 and 173 modules, and ML-DSA-87 does not; in Base45 they are 153 and 173. So a fingerprint is needed in practice, though for ML-DSA-65 not strictly in principle.

What reads an Invite's spelling, and so constrains a new one:

- `parse_invite` (`crates/shaman-pairing/src/lib.rs:1019-1037`) calls every version but `v1` "from a newer Shaman; update Shaman here". That is right for an old build meeting `v2`. Once the version moves, the same branch tells a new build meeting an old `v1` Invite to update the wrong machine.
- `has_invite_form` (`:1009-1017`) is what stops the phone's scanner, and `opens_as_an_invite` (`crates/shaman-protocol/src/lib.rs:2961`) tells a pasted Invite from a short code. Both want lower case `shaman-v`. A spelling they do not know leaves an old phone saying "That code is not a Shaman invite", not asking for an update.
- The scanner passes on a *string* (`ios/ShamanUI/Sources/ShamanUI/CodeScanner.swift:136-139`), so a code of raw binary would need other work there.
- `k` is checked only for being 1 to 4,096 bytes. A 32-byte fingerprint under `v1` **parses today as a key** (measured), and fails later as "presented a key other than the Invite's pinned key". A fingerprint must not reuse `v1`.

## 6. The floor, the wire's schema, and key exchange

### What a clean break asks

`PROTOCOL_VERSION` is 143 and `PROTOCOL_FLOOR` 136 (`crates/shaman-protocol/src/lib.rs:97-106`).

- A pull request's schema is compared with its base's (`.github/workflows/build.yml:133-163`). A breaking change passes only if the floor rises to that change's own version (`crates/shaman-pairing-wire/src/compare.rs:111-154`). The schema file is written again, and the test pinning the floor at 136 moves with it (`crates/shaman-pairing-wire/src/lib.rs:76-87`).
- The schema sees `InvitePayload.k` as a string. Turning a key into a fingerprint changes no shape, so the check would pass it with no version moved. The crate says the same of meanings in general, and that the short code exchange, the certificate's token and the Invite's spelling are outside it (`lib.rs:27-35`). A key's algorithm is outside it too.
- ADR-0078 also promises a test running the floor release's own binary against the current build. **None was found** in `tests/`, `crates/*/tests`, `scripts/` or `.github/`. What exists injects version numbers into two copies of the current build (`crates/shaman-thin-client/tests/compatibility.rs:28-44`), so no test would show how an old build meets a new one.
- ADRs to amend: 0078 ("neither side's upgrade costs a Pairing") and 0047 (an upgrade carries forward the identity key and Logins), besides 0096, 0097 and 0081. `CONTEXT.md` says the same under Pairing.

**Raising the floor does not deliver its message by itself.** Version and floor are HTTP headers inside the pinned TLS (`crates/shaman-pairing/src/speaking.rs:54-75`, judged at `src/serving.rs:2001`). If the new side neither presents nor accepts P-256, TLS fails first. **Inferred** results:

- A paired old build cannot verify a new Server, and reports the Remote as Unavailable, retrying for good. It never says to update.
- A new build meeting an old Server reports the same.
- Where the words are reached, they are wrong. They promise "the pairing works again" after updating (`speaking.rs:112-125`), and the phone says "nothing needs pairing again".

An old build given a new Invite is the one case that already works, if its version moves. Saying anything better to a standing Pairing needs something before TLS authentication, or a listener that still shakes hands with an old Peer only to refuse it. The second would keep P-256 verification for that purpose, which touches the premise that it is accepted nowhere.

**What a clean break deletes.** Clearing `peers.json` is taken as those Peers having gone, and every remote brokered Subagent they own is deleted with its tree (`src/server/brokered/cleanup.rs`). The same happens on `rotate` today. Records of Remotes and of logged-in Relays must be cleared *before* the Server starts using a new key, as ADR-0096 orders it, or the startup paths in section 4 mint an identity unasked.

### Key exchange between two current builds

Every Shaman TLS configuration uses one list: X25519MLKEM768, X25519, P-256, P-384 (`crates/shaman-tls/src/lib.rs:20-25`).

- Two current builds choose X25519MLKEM768. The server takes the first of the *client's* groups it also has (rustls 0.23.43, `src/server/hs.rs`, `choose_suite_and_kx_group`), and the client lists the hybrid first. Tests hold this for pairing (`crates/shaman-pairing/src/signer.rs:609-626`).
- Either side will accept X25519, P-256 or P-384 alone from a peer that does not offer the hybrid. The client sends a bare X25519 share beside the hybrid one (`crates/shaman-tls/src/kx.rs:135-147`), and a test requires that fallback to work with no extra round trip (`lib.rs:243`).
- Nothing outside tests reads the negotiated group, so a fallback is neither refused nor logged. Someone in the middle cannot strip the hybrid without breaking the handshake's signature and Finished, but that rests on the identity key this map doubts.
- Pairing is TLS 1.3 only (`client.rs:1316`, `src/serving.rs:1923`). After a clean break no supported Peer lacks the hybrid, so the three classical groups can leave `tls13_provider`. `https_provider`, for Relays and everything else, shares the list, also allows TLS 1.2, and has servers that are not ours to consider. The two would need separate lists.

One thing the documents say and this commit does not do: `CONTEXT.md` and ADR-0108 say Serving keeps no TLS sessions. `serving_tls` (`src/serving.rs:1916-1944`) sets neither `session_storage` nor `send_tls13_tickets`, and rustls's defaults are 256 sessions and two tickets. [#1078](https://github.com/jake-tucker/shaman/issues/1078) says the change is on a branch not yet merged. Until it is, a resumed handshake skips the check of the pinned key. Costs of handshakes should be counted with it merged.

## 7. What would fail silently or late

### Silently, or with a misleading message

1. **Verifiers accept more than is offered.** Adding ML-DSA leaves P-256, P-384, Ed25519 and RSA admissible at enrollment, and P-256, P-384 and Ed25519 at a Relay. Nothing fails; P-256 alone simply still works.
2. **A hybrid carried as two certificates is checked as one.** Both verifiers ignore `_intermediates`, and the acceptor reads only the first certificate (`client.rs:145`, `src/serving.rs:3513-3515`, `3761`). A second key would be unauthenticated and unnoticed.
3. **An old identity is kept.** Markers do not say P-256, and an unmarked key file is taken up, so an upgraded Server goes on as before unless it is made to look.
4. **An identity made with nobody asked**, at startup, by a synced `serving.enabled`, a leftover Login or a leftover Remote.
5. **Old consent reused.** `allow_software` recorded for P-256 would approve a software ML-DSA key with no question.
6. **Machines missing from `/pair`.** A listed Login whose key `supports_key` does not know is dropped without a word (`src/relays/machines.rs:36-41`). An older build simply does not see upgraded machines.
7. **The Relay's list is cut short** at about 18 Logins, with its test still passing.
8. **Old Logins go on counting** against an Account's cap.
9. **Update messages that never arrive or are wrong**: the floor behind TLS, "the pairing works again", and `v1` called newer.
10. **A key field that becomes a fingerprint passes the schema check** and parses in old builds.
11. **A fallback to classical key exchange** is recorded nowhere.

### Late, at run time on some machines

1. **CryptoKit aborts** on a blob of another kind. Existing tests use blobs that fail politely.
2. **Windows Credential Manager** refuses an expanded ML-DSA key, after the user has been told that store will do.
3. **The Linux TPM frame** is too small for an ML-DSA-87 signature. The software TPM used in tests has no ML-DSA to show it.
4. **Short codes** refuse a key kind missing from `KEY_FORMS`, though the same key pairs by a pasted Invite. The message says the other machine's Shaman does not take the code.
5. **`choose_scheme`** returns nothing in the middle of a handshake if its list is not moved with the key.
6. **A Relay not upgraded** refuses with `UnsupportedKey` on first connection. The Relay is released apart from Shaman, so it has to go first or move its protocol version, which names the side to upgrade.

### Caught by the compiler, a test or an explicit check

The `[u8; 91]` and `(r, s)` types in the TPM code; `IdentitySigner::new` and `SoftwareSigner`; the hardware key-kind checks; exhaustive matches on `Marker` and `HardwareKeyRef`; the key-kind tests in `signer.rs:370`, `proof.rs:126` and `short_invite.rs:1596`; QR sizes (`src/invite_qr.rs:145`); the pinned floor and the committed schema, for changes of shape.

Most tests make their identities with `rcgen::KeyPair::generate()`, which is P-256, at dozens of call sites across `src/`, `crates/` and `tests/`. They would go on passing over P-256 if the code still accepted it, so green tests say little about the new kinds until those fixtures move. Refusing P-256 in the verifiers is what would make them fail and show themselves.

## Not settled

- Whether iOS aborts as macOS does on a blob of another kind. It is the same framework, but was not run on a phone or the simulator.
- The exact errors an old release gives against a build without P-256. They are inferred, as no such build exists.
- How well a denser or Base45 code scans from real terminals, which the map already leaves open.
