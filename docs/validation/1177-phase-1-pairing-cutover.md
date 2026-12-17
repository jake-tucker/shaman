# Issue #1177: Phase 1 Pairing Wire Cutover (`PROTOCOL_FLOOR = 151`)

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Automated unit/integration tests and local loopback rehearsals with real compiled binaries do not substitute for installed-build validation across physical Macs, Linux/Windows machines, and iPhones (Spec [#1168](https://github.com/jake-tucker/shaman/issues/1168)).

Recorded for [issue #1177](https://github.com/jake-tucker/shaman/issues/1177) (Spec #1168 · Phase 1 · Addressing and LAN discovery · ADR-0078, ADRs 0115–0120, ADR-0124). This coordinated cutover raises `PROTOCOL_VERSION` (from `150`) and `PROTOCOL_FLOOR` (from `147`) together to `151`, activates live direct ways, hostnames, and interface-scoped LAN discovery on servers and phones, keeps the relay protocol unchanged on `unstable-2`, and emits zero QUIC advertisement (TCP-only invite records `1`–`9` and empty LAN TXT records with no `q`).

---

## 1. Coordinated upgrade rollout

Because `PROTOCOL_FLOOR` rises from `147` to `151` in one coordinated change:

- **Upgrade window**: Upgrade serving machines (each server together with its matching local CLI, TUI, and desktop client) and paired phones (`Shaman` iOS app) in the same upgrade window.
- **No pairing ceremony is lost during mixed states**: While one side is on floor `147` and the other is already on floor `151`, connections are cleanly refused with update guidance naming the side to update (without mentioning internal protocol numbers). Saved identity pins, relay logins, grants, revocations, and pending pair-back offers stay intact on both sides.
- **Automatic healing on completion**: As soon as the lagging side is updated to a floor `151` build, the existing pairing heals automatically with its original identities and grant — no second invite or pairing ceremony is required.
- **Relay servers**: No relay protocol change is included in Phase 1; existing `unstable-2` relays continue working without upgrade.

---

## 2. Automatic address and hostname disclosure

While a server's serving TCP listener is open, `GET /v1/pairing/updates` streams complete authenticated snapshots to **every enrolled peer**, including **paused** peers (empty capability grant) and **relay-only** peers:

- Live eligible interface IP addresses (`DirectAddressMonitor`, up to 64 IPs, excluding loopback, link-local, multicast, unspecified, and broadcast) and configured `serving.hostnames` (up to 16 hostnames, TCP-only in Phase 1).
- The server's current relay list, the peer's own pair-back offer state, its current grant, default-empty `transport_support`, and a rotated per-server private LAN discovery secret (zeroized in memory and never logged).
- Omitting automatic addresses on an invite (`--no-addresses` or toggling automatic direct ways off in `/serve`) omits them from **that invite alone**. Any enrolled peer will still learn live addresses and configured hostnames once connected while the serving listener is open. To prevent direct-address disclosure entirely, keep `serving.listener` off and serve through relays (or WSL) only.

---

## 3. Unmarked legacy manually forwarded addresses on first refresh

Prior floor `147` invites and stored remote records did not carry IP provenance (automatic vs. manual). When a peer upgraded to floor `151` receives its first live `DirectListenerOffer::Open` snapshot from an upgraded server:

- Legacy unmarked direct IPs are migrated as **automatic** and replaced by the server's authoritative live interface IP list.
- Any manually forwarded public or NAT-mapped IP address that was entered under floor `147` (and is not bound directly on the server's local interfaces) will be **dropped on first refresh**.
- **How to preserve or restore a manually forwarded endpoint**:
  - **Persistent across refreshes (recommended)**: Configure a DNS hostname under `serving.hostnames` (for example `workstation.example.com` or `workstation.example.com:8443`) in settings so every enrolled peer receives it automatically on `GET /v1/pairing/updates`.
  - **Explicit manual IP endpoint on an invite**: Issue a fresh invite with `--address <ip>:<port>` (or add a manual IP endpoint in `/serve`). Manual IP records (wire types `7`/`8`) carry explicit manual provenance and survive future `Open` address refreshes while still suspending cleanly when the serving listener is closed (`Closed`).

---

## 4. Recovery when no reachable way remains

If a server's addresses change and every remaining saved direct IP, hostname, and relay becomes unreachable (or all ways are withdrawn):

- **Trust is preserved**: The peer retains the server's pinned identity key, pairing record, grant, and relay logins; it does **not** revoke or delete the pairing.
- **Recovery paths without re-pairing**:
  1. **LAN rediscovery**: Bring both devices onto the same local network with `serving.discovery` enabled (and local network permission granted on iOS). Interface-scoped mDNS/DNS-SD discovery matches the server's rotating blind instance tag locally using the saved discovery secret and reconnects automatically without persisting ephemeral LAN addresses.
  2. **Configured hostname**: Point an existing `serving.hostnames` DNS entry at the server's new reachable IP so the peer's next bounded per-dial OS DNS resolution reconnects.
  3. **Relay**: Enable serving through a relay already shared by both devices, or have the peer connect when a previously learned relay becomes reachable.
  4. **Fresh invite (fallback)**: Issue a new v2 invite on the serving machine (`shaman serve invite` or `/serve`) and redeem it on the peer to replace the pairing's ways directly.

---

## 5. Reproducible floor `151` build manifest (`pairing-floor.json`)

Committed at `crates/shaman-pairing-wire/pairing-floor.json` and checked by `cargo run --locked -p shaman-pairing-wire -- check-floor`.

| Slot | Field | Value |
| --- | --- | --- |
| `current_floor` | `protocol_floor` / `protocol_version` | `151` / `151` |
| `current_floor` | `package_version` | `0.5.17` |
| `current_floor` | `revision` | `HEAD` (pending cutover; pin after merge to `main`) |
| `current_floor` | `toolchain` | `1.99.1` |
| `current_floor` | `cargo_lock_sha256` | `771f7773eced37cd6617f24bfcf917750d9b5a9b4f44078d7fc03130b8a46df2` |
| `current_floor` | `build_command` | `cargo build --locked --profile release --package shaman --bin shaman` |
| `preceding_floor` | `protocol_floor` / `protocol_version` | `147` / `147` (`v0.5.15`, rev `33d0338ef66215d7b90d179646e6ec5d3c789571`) |

### Post-merge floor pin command

Once the cutover commit lands on `main`, pin `current_floor.revision` from `"HEAD"` to the exact 40-character merged commit SHA:

```sh
cargo run --locked -p shaman-pairing-wire -- pin-floor \
  --revision <MERGED_COMMIT_SHA> \
  --cargo-lock-sha256 <MERGED_LOCK_SHA256>
cargo run --locked -p shaman-pairing-wire -- check-floor
```

### Synthetic fixtures and binary vectors

- Synthetic floor-151 JSON fixture: `docs/validation/fixtures/synthetic-floor-151.json`
- Golden binary vectors (TCP-only records `1`–`9`, dual-port reader acceptance / live-writer refusal `10`–`15`, rotating 53-byte LAN discovery instance and empty TXT): `crates/shaman-pairing-wire/tests/binary_fixtures.rs`

---

## 6. Recorded verification (`macOS aarch64`, Rust `1.99.1`)

Real compiled binaries exercised end-to-end via `pairing_floor_harness` (built reproducibly from `pairing-floor.json` `preceding` slot `v0.5.15` rev `33d0338ef662` protocol `147`/floor `147` against the cutover build `v0.5.17` protocol `151`/floor `151`):

```text
Pairing floor cross-release harness: PASS
  Old binary:     v0.5.17 (protocol 151/floor 151)
  Current binary: v0.5.17 (protocol 151/floor 151)
  Preceding bin:  v0.5.15 (protocol 147/floor 147)
  [PASS] old-peer -> current-server (832 ms): enrolment, unknown-way skip/refusal, health, live updates, listing, live SSE session, approval intervention, follow-up prompt
  [PASS] current-peer -> old-server (844 ms): enrolment, unknown-way skip/refusal, health, live updates, listing, live SSE session, approval intervention, follow-up prompt
  [PASS] preceding-peer -> current-server (2542 ms): refused as ahead, pins/logins/grants/revocations/offers preserved, healed and settled offer without second ceremony
  [PASS] current-peer -> preceding-server (1951 ms): refused as behind, pins/logins/grants/revocations/offers preserved, healed and settled offer without second ceremony
```
