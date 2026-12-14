# Release notes and operator guidance: post-quantum identities and pairing

> **Pre-release status — NOT YET RELEASED.**
>
> - **Physical hardware release sign-off, the five-acquisition iPhone QR scanner pass, relay proof-verification sizing, and ratification of the provisional latency thresholds have not yet been performed.** CI runs, virtual macOS runners, the iOS simulator, Linux `swtpm`, and local loopback rehearsals provide deterministic integration evidence only and do **not** substitute for physical release sign-off (see [docs/validation/0987-hardware-identity.md](../validation/0987-hardware-identity.md)).
> - **Experimental interactive pairing (`shaman-interactive/1`) ships off by default** (`interactive_pairing = false` in Experimental, read-only to sidekicks) pending satisfactory independent cryptographic review of the implementation and UI. Full `shaman-v2-` invites (paste and compact terminal QR scan) work independently.

This release replaces classical P-256 server and phone identities, legacy invites, SPAKE2 short codes, and relay protocol `unstable-1` with post-quantum identities, hybrid post-quantum key exchange, `shaman-v2-` invites, and relay protocol `unstable-2` (ADRs [0115](../adr/0115-pin-and-prove-the-whole-identity.md)–[0118](../adr/0118-deliver-invites-by-paste-scan-or-experimental-interactive-pairing.md), [Spec #1130](https://github.com/jake-tucker/shaman/issues/1130)).

This is a **one-time coordinated breaking cutover**. Everyone upgrades once, logs in to each relay again, and pairs again. No legacy key can authorise a replacement, even for the same machine.

---

## Coordinated rollout order

Deploy in this exact order within the same release window. Temporary interruption while machines upgrade is expected and acceptable.

### 1. Update TLS terminators first (for relays behind a reverse proxy or load balancer)

On relay protocol `unstable-2`, every Shaman server and thin client requires **TLS 1.3** with hybrid post-quantum **`X25519MLKEM768`** key exchange alone on the outer HTTPS connection to a relay — with **no TLS 1.2 and no classical fallback or retry**.

- If your relay uses `listen_http` behind a reverse proxy, load balancer, or TLS-inspecting proxy, update the TLS terminator so it serves TLS 1.3 and offers `X25519MLKEM768` (for example, Caddy built with Go 1.24+, or nginx built against OpenSSL 3.5+ or BoringSSL with `ssl_protocols TLSv1.3;` and `ssl_ecdh_curve X25519MLKEM768;`). See [Behind a reverse proxy](../relay/README.md#behind-a-reverse-proxy).
- Verify your terminator before cutting over, for example:
  ```sh
  openssl s_client -connect relay.example.com:443 -servername relay.example.com \
    -tls1_3 -groups X25519MLKEM768 </dev/null
  ```
- If your relay serves HTTPS directly with `listen_https`, the built-in listener enforces TLS 1.3 with `X25519MLKEM768` alone out of the box.
- Ordinary public web PKI certificate verification against the operating system trust store, loopback `http://` exceptions, and the relay's outbound HTTPS requests to GitHub are unchanged.

### 2. Publish and upgrade `shaman-relay` to `unstable-2`

1. Back up the relay SQLite database before starting `unstable-2`. Upgrading the database is one-way; an older `unstable-1` relay refuses an upgraded database.
2. Replace `shaman-relay` and start `shaman-relay run` on the existing configuration and database before running operator commands (`shaman-relay accounts …`, `shaman-relay logins …`).
3. Confirm the running protocol version with `shaman-relay --version` (`Relay protocol unstable-2`). `unstable-2` is exact-match only and does not fall back to `unstable-1`.
4. **What the relay keeps and clears on startup:**
   - **Cleared automatically and idempotently:** positively identified legacy pre-`unstable-2` logins and legacy removal records — freeing account login capacity even for machines that never return.
   - **Preserved:** accounts, GitHub App associations, admission rules (`admit_users`, `admit_organizations`), username pins, and relay configuration.
5. **Relay capacity and verification bounds:**
   - Existing connection and account defaults remain unchanged (`256` concurrent HTTPS handshakes, `8,192` connections at once, `256` joined connections per account, `64` logins per account, `16` pending joins per destination).
   - `unstable-2` adds a separate bounded post-upgrade proof verification pool (default `64` active verifications and `64` queued, shedding excess arrivals immediately rather than queuing without bound). Final relay verification sizing will be confirmed from distributed physical benchmark measurements before release.
   - Freezing relay protocol v1 ([#505](https://github.com/jake-tucker/shaman/issues/505)) remains separate and waits on both this work and [#1064](https://github.com/jake-tucker/shaman/issues/1064) (dynamic addressing, NAT traversal, and QUIC transport).

### 3. Upgrade every Shaman server and the iPhone app in the same release window

Upgrade all desktop and headless Shaman servers (macOS, Windows, Linux, WSL2) and the iPhone app in the same coordinated release window. Once updated:

1. Log in to each relay again on every server (`/relay` or `shaman relay login <address>`).
2. Re-enable serving through each relay where desired (your serving preferences and relay addresses are preserved).
3. Pair machines and phones again in every desired direction using `shaman-v2-` invites (paste or compact terminal QR scan).

---

## What changes for users and what is lost on upgrade

### Automatic one-time legacy retirement

When an upgraded Shaman server or iPhone app starts against pre-break P-256 identity state, it **automatically retires positively identified legacy state once** — without ever using a legacy key to sign a replacement, withdrawal, or cleanup request. Cleanup is resumable if interrupted by a crash. Damaged current post-quantum identity state is never mistaken for legacy state and instead enters guarded recovery.

There is **no migration wizard, migration banner, or retained list of former devices**. Updated machines simply open in their resulting unpaired, signed-out state, and new identity creation waits until first use (`/serve`, `/pair`, `/connect`, `/relay`, or CLI serving and relay commands).

| State category | Outcome on upgrade |
| --- | --- |
| Legacy P-256 identity key | Retired automatically; key material deleted best-effort; new post-quantum identity created on first use |
| Pairings in both directions (peers, grants, revocation records, remotes, pending pair-back offers) | Cleared — re-pairing required in every desired direction |
| Outstanding invites, old SPAKE2 short codes, identity-bound WSL state, local relay logins, legacy software-tier consent | Cleared — fresh relay logins and `shaman-v2-` invites required |
| Peer-owned subagent trees and outstanding remote delegations | Ordinary removal effects apply: peer-owned subagent trees are deleted and outstanding remote delegations fail cleanly |
| **iPhone remote-specific state and unsent drafts** | **Dropped (unsent drafts are lost on upgrade, as on ordinary remote removal)** |
| iPhone device name | Preserved |
| Ordinary local sessions, transcripts, and workspaces | Preserved |
| Historical attribution and heard-peer restrictions (ADR-0107) | Preserved — a removed peer still constrains affected sidekicks to ask, and a new pairing inherits no prior authority |
| Settings, relay addresses, config-document relay pins, and serving preferences | Preserved |

### Mixed-version diagnostics during rollout

- Pairing compatibility moves once to `PROTOCOL_VERSION = PROTOCOL_FLOOR = 147` (ADR-0117) and resumes additive compatibility in both directions from that point.
- Where a legacy `shaman-v1-` invite or an explicit protocol mismatch (`unstable-1` vs `unstable-2`) identifies which side is behind, Shaman names the side to update in ordinary language and asks for a fresh invite or fresh login. Shaman never promises that an update will restore a pre-break pairing.
- Because `X25519MLKEM768` and post-quantum certificate proofs are enforced during the TLS 1.3 handshake before application messages are exchanged, an outdated machine or proxy may simply appear unreachable. Shaman never guesses that an arbitrary TLS failure means an outdated peer and never accepts a legacy proof to display a notice.

---

## Post-quantum identities, custody, and first use

One identity serves both pairing and relay login everywhere, pinned by its full 32-byte domain-separated BLAKE3-256 fingerprint (`64` lowercase hex digits). Every verifier accepts all four canonical strategies:

1. **Hardware ML-DSA-87** (preferred where supported: Apple silicon macOS 26+ and iPhone Secure Enclave).
2. **Hardware ML-DSA-65** (fallback on Apple hardware lacking ML-DSA-87).
3. **Hybrid RFC 10073 ML-DSA-65 + hardware P-256** (pre-26 macOS Secure Enclave P-256 + login keychain ML-DSA-65 seed; Windows 11 current-user TPM 2.0 P-256 + non-exportable Software KSP or DPAPI-protected ML-DSA-65 seed; Linux physical TPM 2.0 P-256 + inline TPM-sealed ML-DSA-65 seed under the same storage parent).
4. **Software ML-DSA-87** (platform credential store or owner-only file; requires explicit machine-local per-tier consent on release builds and carries a persistent protection warning).

Key operator details:

- Local-only startup and ordinary display touch no hardware. Probing and creation happen only on first serving, pairing, or relay login.
- Only confirmed lack of hardware support allows automatic descent. Locks, access errors, timeouts, or ambiguous failures offer remediation and retry without silently falling back to software.
- iPhone requires Secure Enclave ML-DSA-87 or ML-DSA-65 and stops rather than falling back to software.
- `--identity hardware|hybrid|software` requests an exact strategy on first creation or `shaman server identity rotate --identity <strategy> --yes`.
- `SHAMAN_IDENTITY_STORE=hardware` has been removed (`system` and `file` apply only to software-alone storage). Software consent is granted and revoked per tier (`shaman server identity allow-software system|file`, `shaman server identity revoke-software system|file`, or `shaman server identity require-hardware`).
- Unattended headless commands (no terminal) choose the strongest usable hardware or hybrid strategy, report it on standard error, and exit with status `6` if software consent is missing — leaving local sessions usable.

---

## Suspected compromise and removing surviving old records

No legacy key and no old post-quantum identity can vouch for a replacement identity: anyone who compromised a key could otherwise install their own successor.

- **Live rotation** (`shaman server identity rotate --yes` or UI upgrade against a running server) attempts best-effort parallel withdrawal from remotes and login removal from relays under the old identity for at most **2 seconds**, then clears local trust before installing the new identity.
- **Offline rotation** and **`shaman server identity reset --yes`** contact nobody.
- **Old authority can survive indefinitely on any machine or relay that was offline, unreachable, or skipped.**

If you suspect a machine, phone, or key was compromised (or after an offline reset), **remove the surviving old records manually everywhere they remain**:

1. **On every remote server that previously trusted the compromised machine:**
   - Remove the old peer entry in `/serve` (`x`) or from the command line using its full fingerprint (or unique prefix):
     ```sh
     shaman serve peers remove <peer-or-fingerprint>
     ```
   - Or remove all peers on that server at once:
     ```sh
     shaman serve peers remove --all --yes
     ```
2. **On every server that previously connected to the compromised machine as a remote:**
   - Remove the remote in `/connect` (and withdraw any pending pair-back offer).
3. **On every relay where the compromised machine held a login:**
   - As the relay operator, list and remove the old login immediately (effective on a running relay without restart):
     ```sh
     shaman-relay --config /etc/shaman-relay/shaman-relay.toml logins list
     shaman-relay --config /etc/shaman-relay/shaman-relay.toml logins remove <fingerprint-prefix>
     ```
   - If the GitHub account itself or multiple machines under an account may be affected, review GitHub App authorisations and remove the account's logins with `shaman-relay accounts remove` as needed.
4. **On the compromised machine (once remediated) or phone:**
   - Run `shaman server identity reset --yes` (or complete explicit recovery on iPhone), verify a fresh identity is created on first use, log in to relays again, and re-pair only with explicit fresh grants.

Removing an old peer preserves historical session attribution and ADR-0107 heard-peer restrictions; any later pairing grants only what its fresh invite specifies.

---

## Invites, compact terminal QR, and experimental interactive pairing

- **Full `shaman-v2-` invites:** every delivery method carries the same one-use `shaman-v2-` invite (full serving fingerprint, 32-byte random token, hostname hint, and ordered ways, encoded in uppercase unpadded Base32).
  - `shaman serve invite` remains scriptable and exits after printing the invite; `--json` omits the retired `short_code` field, and `--qr` has been removed from the CLI.
  - `/serve` offers copy and compact terminal QR rendering (`q`) sized for an 80 × 24 terminal (showing required dimensions and copy fallback when too small, or copy-only above QR capacity) for the iPhone app to scan or paste.
- **SPAKE2 short codes retired:** the old `ADR-0065` short-code exchange is removed outright.
- **Experimental interactive pairing (`shaman-interactive/1`, ADR-0118):**
  - Declared behind server setting `interactive_pairing` in Experimental, **off by default**, immediate, and read-only to sidekicks.
  - Requires explicit local opt-in on **both** attended servers sharing a relay (the serving machine in `/serve` or interactive `shaman serve pair`, and the connecting machine in `/pair`). Enabling the setting opens nothing; disabling it immediately aborts pending exchanges without disturbing ordinary invites or pairings.
  - Uses an isolated fresh mutual TLS 1.3 (`X25519MLKEM768`) channel with ALPN `shaman-interactive/1` and two directional 40-bit codes transferred directly between the two trusted screens.
  - **Review status:** both endpoints know both codes, and tests alone do not prove the directional security bounds. Satisfactory independent cryptographic review of the completed code and UI gates graduation from Experimental; pending or inconclusive review keeps it opt-in; a demonstrated practical attack disables it until fixed.

---

## Pre-release gates and references

Before publishing the first post-quantum release:

1. Complete physical hardware sign-off across Apple silicon macOS 26+, physical iPhone (iOS 26+), Windows 11 with physical TPM 2.0, and Linux with physical TPM 2.0, plus the five-acquisition iPhone VisionKit terminal QR scanner pass and physical benchmark suite in [docs/validation/0987-hardware-identity.md](../validation/0987-hardware-identity.md) (see also [docs/validation/1142-qr-scanner-fixtures.md](../validation/1142-qr-scanner-fixtures.md)).
2. Record a separate decision ratifying or revising the provisional p95 reconnect latency thresholds (`<500 ms` 1 LAN, `<2 s` 10 LAN, `<5 s` 10 carried to one server, `<5 s` 64 distributed carried) and relay verification sizing against physical measurements.
3. Keep `interactive_pairing` off by default in Experimental until the separate independent cryptographic review issue reaches a satisfactory conclusion.

Related documentation:

- [Running a Relay](../relay/README.md) and [Relay configuration reference](../relay/configuration.md)
- [Post-quantum identity custody, QR scanning, and benchmark validation](../validation/0987-hardware-identity.md)
- [ADR-0115: Pin and prove the whole identity](../adr/0115-pin-and-prove-the-whole-identity.md)
- [ADR-0116: Keep and replace an identity as one unit](../adr/0116-keep-and-replace-an-identity-as-one-unit.md)
- [ADR-0117: Retire legacy trust at the pairing break](../adr/0117-retire-legacy-trust-at-the-pairing-break.md)
- [ADR-0118: Deliver invites by paste, scan or experimental interactive pairing](../adr/0118-deliver-invites-by-paste-scan-or-experimental-interactive-pairing.md)
