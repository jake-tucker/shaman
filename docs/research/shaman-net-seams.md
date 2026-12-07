# Research: Shaman Pairing, Way Dialing, Address Offering, Thin Client, and Relay Seams

- **Resolves:** [#1065](https://github.com/jake-tucker/shaman/issues/1065) (Part of Map [#1064](https://github.com/jake-tucker/shaman/issues/1064))
- **Baseline commit:** `d0acc7dcff73840b937865813f12318b00f40436` (`d0acc7dc`)
- **Primary sources inspected:** `crates/shaman-protocol/`, `crates/shaman-pairing-wire/`, `crates/shaman-pairing/`, `crates/shaman-client/`, `crates/shaman-tls/`, `crates/shaman-thin-client/`, `crates/shaman-relay/`, `crates/shaman-relay-protocol/`, `crates/shaman-relay-address/`, `crates/shaman-client-model/`, `crates/shaman-desktop/`, `src/serving.rs`, `src/serving/pair_back.rs`, `src/server/serve.rs`, `src/relays.rs`, `src/cli.rs`, `src/tui/serve_overlay.rs`, `ios/`, `scripts/build-ios-core.sh`, `Cargo.toml`, `Cargo.lock`, `docs/adr/*`, and issues #505, #506, #507, #648, #1053.

---

## Executive Summary & Inputs to Blocked Decisions

| Downstream ticket | Key primary-source findings from this research |
| --- | --- |
| **#1068** (Layer 1: dynamic direct addressing, hostname ways, link-local cleanup) | • `Way` (`crates/shaman-protocol/src/lib.rs:2914-2946`) is externally tagged with `reads_unknown_kinds!(Way)` and `#[serde(other)] Unknown` (`x-unknown-kinds: "tolerated"` in `pairing-wire.json:14073-14105`), and `parse_invite` (`crates/shaman-pairing/src/lib.rs:1046-1052`) already strips unknown variants — so adding `Way::Host` is strictly additive down to `PROTOCOL_FLOOR`.<br>• **Critical `kept_up` hazard (`crates/shaman-pairing/src/redeemer.rs:2108-2117`):** `kept_up` keeps **only** `Way::Direct(_)` and told `Way::Relay(_)` entries, so any new `Way` variant (e.g., `Way::Host`, ADR-0103 `Way::Wsl`) would be silently dropped on the first `OfferedRelays` line unless `kept_up` is updated.<br>• `offerable_ip` (`src/serving.rs:328-330`) excludes only loopback, unspecified, and multicast; `machine_address` (`src/serving.rs:344-355`) embeds the Serving machine's interface index on IPv6 link-local (`fe80::/10`) and still offers IPv4 link-local (`169.254.0.0/16`). Meanwhile `shaman-thin-client` already drops IPv6 link-local in `pairing::dialled` (`crates/shaman-thin-client/src/pairing.rs:472-474`).<br>• **Zero interface-change detection exists today:** `if_addrs::get_if_addrs()` is called only on demand in `prepare_serving`, `offer_invite`, and `PairBack::offerable_ways`. `tell_offered_relays` (`src/serving.rs:2746-2798`) already streams NDJSON `OfferedRelays` from `watch` channels, making live direct-address push a direct `tokio::select!` extension.<br>• **Overlap with sibling map #1053:** #1056 raises `PROTOCOL_FLOOR` to `>= 140` (for #646 hop denial) and #1057 adds optional `capabilities` to `OfferedRelays`, `PairingHealth`, and `EnrollmentResponse`. Keep #1064 fields orthogonal and optional/defaulted so no second floor bump is required; beware `PAIRING_ANSWER_BUDGET = 64 KiB` per NDJSON line (`crates/shaman-pairing/src/lib.rs:176`). |
| **#1069** (LAN discovery: mDNS / DNS-SD, privacy, iOS integration) | • `ios/Shaman.xcodeproj/project.xcproj:54-64` uses `GENERATE_INFOPLIST_FILE = YES` with `INFOPLIST_KEY_NSLocalNetworkUsageDescription` **already present** (`:58`), but has **no `NSBonjourServices`** entry (an array-valued plist key that requires a partial `Info.plist` merged via `INFOPLIST_FILE` plus an assertion in `ios/ShamanTests/InfoTests.swift`).<br>• `crates/shaman-thin-client` must stay 100% platform-agnostic (`ios/AGENTS.md:435-436`). Its established Swift-to-Rust seams are `#[uniffi::export(with_foreign)]` callback traits (`KeySigner` in `crates/shaman-thin-client/src/identity.rs:33-41`) and push methods on `ThinClient` driven by `AppFollower` (`NetworkPath` → `core.pathChanged`). Either pattern cleanly hosts iOS `NWBrowser` discovery without pulling Apple frameworks into Rust.<br>• `StoredRemote` (`crates/shaman-pairing/src/redeemer.rs:1964-1987`) is `#[serde(deny_unknown_fields)]` and holds a flat `remote.ways: Vec<Way>` persisted to `remotes.json` — ephemeral LAN-discovered addresses should stay in-memory (separate from persisted `remotes.json` ways) or be merged at dial time, and `PairingHttpClient::over_ways` (`client.rs:356`) must prune removed ephemeral ways to prevent unbounded growth.<br>• `reach::only_local` (`crates/shaman-thin-client/src/reach.rs:399-424`) inspects `Way::Direct` IPs (excluding loopback and `100.64.0.0/10` VPN) to display the iOS Local Network permission hint; it needs updating for hostname / LAN-discovered ways. |
| **#1070** (QUIC & HTTP/3 transport, crypto integration, dual-stack fallback) | • **Clean split above vs. below `Carrier`:** Everything above `Carrier` (`crates/shaman-pairing/src/client.rs:607`) — `PairingHttpClient::carrier`, `SharedConnection`, `first_answer`, `Redeemer`, `Telling<B>`, `compression::Gunzipped`, `shaman-client::Transport`, and `PairingTransport` — speaks `http::Request<RequestBody>` → `http::Response<AnswerBody>` with no `ByteStream` coupling (only `AnswerBody::Error = hyper::Error` needs widening to `BoxError`, and `Carrier` needs a `Http2 | Http3` enum).<br>• **What assumes `ByteStream` (`AsyncRead + AsyncWrite`):** `open_connection`, `WayConnector::connect`, `make_connection`, `RelayWays::join`, and server-side `Arrival` / `PairingAcceptor` / `RevocableTlsStream` / `serve_together`.<br>• **Crypto & `shaman-tls` friction points:** `IdentitySigner` (`crates/shaman-pairing/src/signer.rs:195-223`), `PinnedServerKey` (`client.rs:141-184`), and `PinnedPeers` (`src/serving.rs:3325-3401`) implement standard `rustls 0.23.43` traits and work natively with `quinn`, **but** (1) `shaman_tls::tls13_provider()` (`crates/shaman-tls/src/lib.rs:28-31`) omits `TLS13_AES_128_GCM_SHA256` (QUIC Initial protection requires AES-128-GCM; verify `quinn-proto` behavior in #1067), and (2) `X25519MLKEM768` (`crates/shaman-tls/src/kx.rs:6-8,138-140`) puts 1,216 B + 32 B of key shares into `ClientHello`, exceeding QUIC's 1,200 B single-datagram Initial floor.<br>• **`DirectProxies` (`client.rs:86-125,215-238`):** HTTP CONNECT proxies cannot carry UDP/QUIC; any way matched by `DirectProxies` must automatically use TCP + HTTP/2.<br>• **iOS path changes & binary size:** `NetworkPath.swift:6-18` currently passes only `Bool` (`hasPath`) to `core.pathChanged(hasPath:)`, hiding Wi-Fi ↔ cellular interface switches needed for QUIC socket re-bind/migration. `Cargo.lock` already resolves `quinn 0.11.11` (as an inactive optional dep of `reqwest 0.12.28`) on the workspace's exact `rustls 0.23.43` + `ring 0.17.14` + `tokio 1.54.1` + `socket2 0.6.5`, avoiding duplicate crypto stacks under `[profile.size]`. |
| **#1071** (NAT traversal protocol, signaling, Relay QUIC/UDP design) | • `shaman-relay-protocol` is still at `SPOKEN = &[Version::Unstable(1)]` (`crates/shaman-relay-protocol/src/lib.rs:71`) while #505 is held, and `ServerMessage` / `RelayMessage` / `Refusal` / `Cap` already tolerate unknown variants (`#[serde(other)] Unrecognized`) and unknown fields.<br>• `shaman-relay`'s core state (`Relay`, `Joiner<T>`, `Holdings`, `Joined` caps, `ConnectionLog`, `one_account`) is decoupled from WebSocket framing: `Joiner<T>` (`crates/shaman-relay/src/joiner.rs:29`) is already generic over the handed-over connection type, and `tls::Certificate` (`crates/shaman-relay/src/tls.rs:168-258`) implements `ResolvesServerCert` with 60s hot-reload that a QUIC server config can share directly.<br>• `Listen` (`crates/shaman-relay/src/config.rs:411-417`) is mutually exclusive `Http(SocketAddr)` vs. `Https(SocketAddr, TlsFiles)`. Adding an optional UDP/QUIC listener beside `Http`/`Https` (disabled by default in reverse-proxy mode) preserves TCP-only proxy deployments cleanly.<br>• **Address reflection & ADR-0090 sharding:** `forwarded::network_address` (`crates/shaman-relay/src/forwarded.rs:95-127`) extracts only `IpAddr` (no UDP port) from `X-Forwarded-For`, so UDP reflexive address observation requires direct UDP/QUIC packets reaching the Relay (stateless/anycast-friendly). NAT signaling rides the existing Account-sharded control connection (`Shaman-Server-Fingerprint` header on HTTP/WebSocket/H3, or SNI/CID for raw QUIC), keeping both peers of an Account on the same shard. |

---

## 1. Pairing Wire & `Way` / `OfferedRelays` Seams

### 1.1 Protocol Version, Floor, and `Way` Encoding

- **Version constants (`crates/shaman-protocol/src/lib.rs:96,105`):**
  - `PROTOCOL_VERSION: u32 = 139`
  - `PROTOCOL_FLOOR: u32 = 136`
  - Wire headers carried on every Peer request and Serving answer (`crates/shaman-pairing/src/lib.rs:151-156`, `crates/shaman-pairing-wire/src/pairing.rs:67-68`):
    - `x-shaman-protocol-version` (required, both directions)
    - `x-shaman-protocol-floor` (optional, request only)
- **`Way` enum (`crates/shaman-protocol/src/lib.rs:2914-2946`):**
  ```rust
  #[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
  #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
  #[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
  #[serde(remote = "Self", rename_all = "snake_case")]
  pub enum Way {
      Direct(std::net::SocketAddr),
      Relay(String),
      #[serde(other)]
      Unknown,
  }
  reads_unknown_kinds!(Way);
  ```
  - **Baseline note:** Although ADR-0103 (`docs/adr/0103-carry-windows-and-wsl2-pairings-over-hyper-v-sockets-with-an-additive-wsl-way.md`) specifies `Way::Wsl { port: u32 }`, it has **not** landed on `d0acc7dc` yet — `Way` currently has only `Direct(SocketAddr)`, `Relay(String)`, and `Unknown`.
  - **Unknown-variant tolerance (`crates/shaman-protocol/src/lib.rs:37-63`):** `reads_unknown_kinds!` parses into `serde_json::Value` first; if the value is a single-key JSON object whose key deserializes as `Way::Unknown`, it returns `Ok(Way::Unknown)` regardless of the inner payload shape (string, object, struct, or integer). This means an older build down to `PROTOCOL_FLOOR` will cleanly deserialize a future `{"host": ...}` or `{"wsl": {"port": ...}}` variant as `Way::Unknown` without failing the whole `InvitePayload` or `Remote`.
  - **JSON Schema (`crates/shaman-pairing-wire/pairing-wire.json:14073-14105`):** `Way` is a `oneOf` of `{"direct": string}`, `{"relay": string}`, and `"unknown"`, annotated `"x-unknown-kinds": "tolerated"`, and registered in `crates/shaman-pairing-wire/src/fallbacks.rs:153` so CI tests (`every_type_marked_as_reading_an_unknown_kind_reads_one`, `fallbacks.rs:170-209`) actively verify unknown variants deserialize cleanly.
- **`InvitePayload` (`crates/shaman-pairing/src/lib.rs:345-354`, `pairing-wire.json:4837-4862`):**
  - Compact wire keys: `w: Vec<Way>`, `k: String` (base64url SPKI), `t: String` (base64url 32-byte token), `h: String` (hostname), encoded as `shaman-v1-<base64url(json)>`.
  - `parse_invite` (`crates/shaman-pairing/src/lib.rs:1014-1084`) strips `Way::Unknown` (`:1046`). If `offered > 0 && payload.ways.is_empty()`, it fails with `SessionErrorCode::UnsupportedInviteVersion` (`:1047-1052`). Otherwise it checks `ways_are_unique_and_nonempty` (`:1086-1088`) and `well_formed` (`:1092-1098`), which currently accepts any `Way::Direct(_)`, checks `canonical_relay` for `Way::Relay(_)`, and rejects `Way::Unknown`.
  - **Implication for #1068 (`Way::Host`):** Adding a `Way::Host` variant (e.g., `Host { host: String, port: u16 }` or `Host(String)` — see `well_formed` validation) is strictly additive in `shaman-pairing-wire`: older peers drop `Way::Host` to `Way::Unknown` and still pair via any `Way::Direct` or `Way::Relay` offered alongside it, or get a clear "update Shaman here" error if `Way::Host` was the sole way.
- **`WayLeftOut` (`crates/shaman-protocol/src/lib.rs:3131-3150`):**
  - **Loopback administration only** (used inside `OfferedInvite` / `InviteOfferAnswer` returned by `POST /v1/pairing/invites/offered`, NOT present in `pairing-wire.json`). Current variants: `NoRelayAt`, `NoRelayHeld`, `RelayLoginNeeded`, `RelayNotServedThrough`, `ListenerOff`, `ListenerNotListening`, `ListenerLoopback`, `NoAddress`, `AddressesUnknown`. Free to evolve without Pairing-wire compatibility constraints.
- **`OfferedRelays` & `PairingHealth` (`crates/shaman-pairing/src/lib.rs:404-420`, `pairing-wire.json:6020-6066`):**
  - `GET /health` (`pairing.rs:83`) → `PairingHealth { protocol_version: u32, host: Option<RemoteHostInfo> }`.
  - `GET /v1/pairing/offered-relays` (`OFFERED_RELAYS_PATH`, `pairing.rs:88-89`) → line-delimited JSON (`application/x-ndjson`) stream of `OfferedRelays { relays: Vec<String>, offer: Option<ToldOffer> }`.
  - Notice that `OfferedRelays` is already the **single server-to-peer push channel** over an established Pairing (carrying both Relay changes and per-Peer pair-back offer state) and is reserved its own dedicated HTTP/2 stream slot (`STREAMS_IN_ALL = STREAMS_AT_ONCE + 1`, `crates/shaman-pairing/src/lib.rs:189-193`, `client.rs:642-652`).
  - **Budget constraint:** `Telling::next` (`crates/shaman-pairing/src/redeemer.rs:2067-2087`) enforces `PAIRING_ANSWER_BUDGET = 64 * 1024` bytes (`lib.rs:176`) per NDJSON line and aborts following (`Followed::Refused`) if exceeded. Any fields added to `OfferedRelays` (direct addresses, NAT/QUIC hints, capabilities) must remain compact and bounded.
- **CI wire-compatibility judge (`crates/shaman-pairing-wire/src/compare.rs:35-158`):**
  - `ChangeKind::Added` (new optional/defaulted fields, new variants on `x-unknown-kinds: "tolerated"` enums, new listener/API routes) requires bumping `PROTOCOL_VERSION` while keeping `PROTOCOL_FLOOR` unchanged (`compare.rs:132-137`).
  - `Removed`, `Renamed`, `Retyped`, `NewlyRequired`, `LeftOut`, or `DroppedDefault` fail CI unless `PROTOCOL_FLOOR` rises to the new `PROTOCOL_VERSION` in the same PR (`compare.rs:138-151`).

### 1.2 Exact Overlap Points with Sibling Map #1053

From [#1053](https://github.com/jake-tucker/shaman/issues/1053) settled decisions (#1056, #1057):

| Shared seam | #1053 settled change | #1064 coordination rule |
| --- | --- | --- |
| `PROTOCOL_FLOOR` & `PROTOCOL_VERSION` | #1056 removes `ANY /v1/remotes/{name}/{*path}` from `pairing-wire.json` and bumps `PROTOCOL_FLOOR = PROTOCOL_VERSION` (`>= 140`). | Every #1064 wire change (`Way::Host`, `OfferedRelays` direct-address/transport fields, `PairingHealth` fields, any new listener route) can be strictly **additive** (`#[serde(default, skip_serializing_if = "Option::is_none")]`, `Way`'s existing `x-unknown-kinds` fallback). No second `PROTOCOL_FLOOR` bump is needed. |
| `OfferedRelays` (`GET /v1/pairing/offered-relays`) | #1057 adds optional `capabilities` (`Vec<String>` / Grant) to `OfferedRelays`, keeping the stream open even on capability downgrades. | #1064's live direct-address list (#507) and any QUIC/transport advertisement must use **orthogonal field names** (e.g., `direct_ways` / `addresses` — never overloading `relays` or `offer` or `capabilities`), all `#[serde(default, skip_serializing_if = "...")]`, and avoid changing `relays`'s required type (`Vec<String>`). |
| `PairingHealth` (`GET /health`) | #1057 adds optional `capabilities` to `PairingHealth` and `EnrollmentResponse`. | Any QUIC/UDP port or transport hint on `PairingHealth` (or `EnrollmentResponse`) must likewise be optional/defaulted and distinct from `host` and `capabilities`. |
| `shaman_relay_address::canonical_address` | #1056 restricts `http://` to loopback (`127.0.0.0/8`, `::1`, exact `localhost`) and requires `https://` elsewhere, while keeping persisted non-loopback `http://` entries loadable and refusing them at `Dialer::open`. | Fully aligned with #1064: public Relays are always `https://`, so QUIC-to-Relay (TLS 1.3 + system trust store) has a uniform HTTPS origin without plain-HTTP public Relay edge cases. |

---

## 2. Way Dialing, Promotion, Live Updates, and Transport Seam

### 2.1 Client Connection Architecture (`crates/shaman-pairing/src/client.rs`)

1. **`PairingHttpClient` (`client.rs:350-543`):**
   - Holds `tls: TlsConnector` (built from `PinnedTls`, `client.rs:1242-1270`), `dialer: WayDialer`, `over_ways: StdMutex<HashMap<Way, Arc<SharedConnection>>>`, `server_key_rejections: Arc<AtomicU64>`, `interest: watch::Sender<()>`, `direct_retry: Arc<StdMutex<DirectRetry>>`, `keeping_up: AtomicBool`, `answers: AtomicU64`, `generation: u64`.
   - Cached weakly in `Redeemer::remote_clients: HashMap<String, Weak<PairingHttpClient>>` (`redeemer.rs:229`), while `Redeemer::remote_tls: HashMap<String, KeptTls>` (`redeemer.rs:233`) outlives individual clients to preserve TLS 1.3 session tickets across idle periods.
2. **`WayDialer` (`client.rs:1051-1081`) and `RedeemerTimings` (`redeemer.rs:63-99`):**
   - Defaults: `handshake_timeout = 10s`, `direct_head_start = 250ms`, `direct_retry_interval = 5s`, `keepalive = { interval: 15s, timeout: 30s }`, `withdrawal_timeout = 5s`, `told_relays_store_interval = 5s`.
   - `WayDialer::dials(&self, way: &Way)` (`client.rs:1074-1080`) returns `true` for `Way::Direct(_)`, checks `relays.chosen(relay)` for `Way::Relay(_)`, and returns `false` for `Way::Unknown`.
3. **Direct head-start racing & promotion (`client.rs:416-571`):**
   - `PairingHttpClient::carrier(&self, ways: &[Way], asked: &mut Asked)`:
     1. Filters `ways` into two buckets: `direct` (`matches!(way, Way::Direct(_))`, `:423`) and `relayed` (`matches!(way, Way::Relay(_))`, `:424`).
     2. **Standing direct first** (`:425-429`): returns the first standing direct `Carrier` immediately.
     3. **Standing relay second + lazy background direct retry** (`:430-435`): if a relay `Carrier` is standing, calls `self.retry_direct(&direct)` and returns the relay `Carrier`.
     4. **Fresh dial race** (`:436-463`): runs `dialling` (sequential `for way in &direct`) against `joining` (sequential `for way in &relayed`) inside `race(dialling, joining, direct_head_start = 250ms)` (`:548-571`). Relay dialing starts after 250 ms OR immediately when all direct ways fail. Whichever wins drops the other future, triggering `WaitingOnConnection::drop` → `SharedConnection::release` (`:903-929`) to cancel uncarried in-flight dials/joins.
   - **Key behavioral seams and limitations to address in #1068 / #1070 / #1071:**
     - **Hardcoded `Way::Direct(_)` partition (`:423`):** `Way::Host`, ephemeral LAN/mDNS candidates, and NAT-punched candidates must be included in the direct bucket (with clear priority ordering: e.g., mDNS/LAN direct → direct IPs → hostname resolved IPs → NAT punch → Relay).
     - **Sequential direct loop (`:438-444`):** Direct ways are tried **serially**, each bounded by `handshake_timeout = 10s` (or OS TCP SYN timeout). One stale/blackholed LAN IP in front of a reachable IP (or a multi-A/AAAA hostname where IPv6 blackholes before IPv4) burns past the 250 ms head start and forces a Relay join! Happy-Eyeballs / staggered parallel dialing across direct candidates directly improves Layer 1–3 latency.
     - **Lazy-only `retry_direct` (`:473-515`):** Background direct re-probing fires **only** when a new request uses a standing Relay connection (throttled to every 5s). If a client only holds long-lived SSE streams over a Relay (no new requests arriving), or if `take_up_told` receives brand-new direct addresses / mDNS discovers the server on LAN, **no automatic direct re-probe is triggered**. Moreover, `retry_direct` never moves already-open SSE streams off the Relay — only subsequent new requests use the newly standing direct connection.
4. **Proxy rules (`DirectProxies`, `client.rs:86-125,215-238`):**
   - `DirectProxies::from_environment()` reads `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` via `hyper_util::client::proxy::matcher::Matcher::from_env()` (explicitly **not** OS system proxies, which are reserved for Relays in `relay/dial.rs:297-331`). Loopback addresses are exempt (`!self.loopback && address.ip().to_canonical().is_loopback()`).
   - `open_connection` (`client.rs:215-238`) tunnels only through `http://` proxies using HTTP CONNECT (`Tunnel::new`), refusing `https://` and SOCKS proxies (`ErrorKind::Unsupported`).
   - **Two seams affected:** (1) `for_address(&self, address: SocketAddr)` takes a `SocketAddr`, so `Way::Host` needs a host-string variant (`for_host(&self, host: &str, port: u16)`) so `NO_PROXY` hostname rules work before DNS resolution; (2) HTTP CONNECT proxies are TCP-only, so any direct way matching a proxy **must bypass QUIC/UDP and dial TCP + HTTP/2**.
   - **Socket options (`direct_dialer()`, `client.rs:274-284`):** Sets `TCP_NODELAY`, `SO_KEEPALIVE` (`15s` idle, `15s` interval, `3` probes), and on Linux/Android `TCP_USER_TIMEOUT = 30s`.
5. **Live updates & `remotes.json` persistence (`crates/shaman-pairing/src/redeemer.rs`):**
   - Whenever any request or probe gets `RemoteStatus::Available` (`redeemer.rs:1198-1209`), `keep_up_with` (`:1218-1224`) spawns `keep_up` → `follow_told` (`:1261-1336`).
   - `follow_told` opens `GET /v1/pairing/offered-relays` (holding a strong `Arc<PairingHttpClient>` only until the first line arrives within `handshake_timeout`, then downgrading to `Weak<PairingHttpClient>` so idle connections can drop when nothing else uses the Remote).
   - `Telling<B = AnswerBody>` (`:2051-2088`) reads `\n`-delimited JSON frames up to `PAIRING_ANSWER_BUDGET` (`64 KiB`), validates via `told_relays` (`:2094-2103`: `<= MAX_TOLD_RELAYS`, unique, `<= MAX_TOLD_RELAY_LEN`, `canonical_relay`), and calls `take_up_told` (`:1349-1378`).
   - `take_up_told` runs `kept_up(&remotes[index].remote.ways, relays)` (`:2108-2117`), prunes `remotes[index].answered` to ways still present, emits `told_changes` + `listing_changes`, and schedules a debounced `spawn_blocking` write to `remotes.json` via `ToldStore` (`:1385-1429`, every `told_relays_store_interval = 5s`).
   - **Four concrete seams / hazards in `redeemer.rs`:**
     1. **`kept_up` drops unknown/new direct-like variants (`:2108-2117`):** `kept_up` currently filters `matches!(way, Way::Direct(_)) || told.contains(way)`. Adding `Way::Host` or `Way::Wsl` requires preserving them (and for #507, replacing server-offered `Way::Direct` entries with the newly told direct addresses while preserving user/Invite-supplied `Way::Host` and `Way::Wsl`!).
     2. **`over_ways` leak on IP churn (`client.rs:356`, `redeemer.rs:1349-1378`):** `take_up_told` never evicts dropped ways from `PairingHttpClient::over_ways`. Under dynamic direct addressing, old DHCP IPs would accumulate in `over_ways` for the lifetime of the client unless pruned on way removal.
     3. **`StoredRemote` persistence (`redeemer.rs:1964-1987`):** `StoredRemote` has `#[serde(deny_unknown_fields)]` and persists `remote.ways: Vec<Way>` + `answered: Vec<Way>`. Ephemeral runtime candidates (mDNS-discovered LAN addresses, NAT hole-punched reflexive endpoints) should **not** pollute `remotes.json` (which would cause pointless disk writes and stale LAN IPs across networks); they fit cleanly as an in-memory overlay merged into `dialling_order()` (`redeemer.rs:1994-2006`).
     4. **Stale `remote` clone in `follow_told` (`redeemer.rs:1226,1282`):** `follow_told` takes a cloned `StoredRemote` snapshot when `keep_up` starts; if `follow_told` reconnects in the `keep_up` loop after ways changed, it should read fresh ways from `self.remotes` rather than the initial snapshot.

### 2.2 Stream (`AsyncRead + AsyncWrite`) Assumptions vs. QUIC / HTTP/3 Carrier Boundary

| Layer | Current type / trait | Assumes `ByteStream`? | What changes to host QUIC / HTTP/3 beside HTTP/2 |
| --- | --- | --- | --- |
| **Readers & thin client** (`shaman-client`, `shaman-thin-client`) | `Transport::send(&self, http::Request<Bytes>) -> Result<http::Response<UnsyncBoxBody<Bytes, BoxError>>, SessionError>` (`crates/shaman-client/src/transport.rs:31-50`); `PairingTransport` (`pairing_transport.rs:62-92`) | **No.** Pure `http` + `http_body`. | **Zero changes.** |
| **Wire compression** (`shaman-pairing`) | `compression::compressed` / `decoded` / `Gunzipped<B>` (`crates/shaman-pairing/src/compression.rs:123-387`) | **No.** Pure `HeaderMap` + `http_body::Body<Data = Bytes>`. | **Zero changes** (works identically over HTTP/3 data frames). |
| **Live stream parser** (`shaman-pairing`) | `Telling<B: http_body::Body<Data = Bytes> + Unpin>` (`redeemer.rs:2051-2088`) | **No.** | **Zero changes.** |
| **Client carrier & racing** (`shaman-pairing`) | `Carrier` (`client.rs:607-675`), `AnswerBody` (`client.rs:579-602`), `SharedConnection` (`client.rs:696-914`), `first_answer` (`client.rs:1192-1219`) | **Partially coupled to `hyper::http2`:** `Carrier.sender` is concretely `http2::SendRequest<RequestBody>`, `Carrier.liveness` is `Option<Arc<Liveness<PairedConnection>>>`, `AnswerBody.body` is `hyper::body::Incoming` (`Error = hyper::Error`). | Generalize `Carrier` to an enum (`Http2 { sender, liveness } \| Http3 { sender, connection }`) and `AnswerBody` to `Incoming \| H3Body` with `Error = BoxError`. `SharedConnection`, `Semaphore` stream places (`STREAMS_AT_ONCE = 100`, `OFFERED_RELAYS_PATH` bypass), `check()`, and `race()` reuse unchanged! |
| **Client dialer & TLS** (`shaman-pairing`) | `open_connection` (`client.rs:205`) → `Box<dyn ByteStream>`, `WayConnector::connect` (`client.rs:1017`) → `tokio_rustls::TlsConnector`, `make_connection` (`client.rs:935`) → ALPN `b"h2"` + `Liveness<PairedConnection>` + `hyper::http2`, `PinnedTls` (`client.rs:1242-1270`) | **Yes.** Assumes stream-oriented TLS + HTTP/2 preface. | Retain `Arc<rustls::ClientConfig>` inside `PinnedTls` (or construct an `h3` sibling `ClientConfig` with `alpn_protocols = [b"h3"]`, sharing `PinnedServerKey` + `IdentitySigner::tls_client_identity` + `enable_sni = false`). Add a QUIC/H3 connection path beside `make_connection` (racing or preferring QUIC over TCP+H2 per way, falling back to TCP+H2 when proxied or UDP fails). |
| **Relay client seam** (`shaman-pairing`) | `RelayWays::join` (`lib.rs:272,301`) → `Pin<Box<dyn Future<Output = io::Result<Box<dyn ByteStream>>> + Send>>`; `CarriedStream` (`relay/carried.rs:102-221`) | **Yes.** Models every Relay join as a single `ByteStream`. | Keep `RelayWays::join` permanently for WebSocket joins; add a sibling method (e.g., `RelayWays::join_datagrams` / `RelayWays::open_quic` or a unified `RelayCarrier` enum) for opaque QUIC packet forwarding and UDP reflection/signaling. |
| **Serving server side** (`src/serving.rs`) | `Arrival { stream: Box<dyn ByteStream>, from, closes_with }` (`:2802-2808`), `PairingAcceptor` (`:2959-3118`), `RevocableTlsStream` (`:3120-3290`), `serve_connection` / `serve_together` (`:2122-2170`), `ServingTls` (`:2909-2923`) | **Yes.** `Arrival` is a byte stream; Axum `Router` itself (`listener_routes()`, `:2442-2452`) is **not** coupled to TCP! | Keep `listener_routes()` (`Router`) shared across HTTP/1.1, HTTP/2, and HTTP/3! Add a QUIC acceptor task beside `PairingAcceptor` that uses the same `PinnedPeers` (`:3313-3401`), `IdentitySigner::tls_identity`, `ConnectionRevocation` (calling `quinn::Connection::close(...)` on peer removal/listener stop), and adapts each HTTP/3 request stream into `tower::Service::call` on the same `Router` with `ConnectInfo(ServingConnectionInfo { peer_key })`. |
| **Crypto provider & PQ TLS** (`shaman-tls`, `shaman-pairing/src/signer.rs`) | `shaman_tls::tls13_provider()` (`crates/shaman-tls/src/lib.rs:20-49`), `X25519MLKEM768` (`crates/shaman-tls/src/kx.rs:1-177`), `IdentitySigner` (`crates/shaman-pairing/src/signer.rs:61-223`) | **No `ByteStream` assumption, but two QUIC-specific TLS details:** | 1. `IdentitySigner` implements `rustls::sign::SigningKey` + `Signer` (`ECDSA_NISTP256_SHA256`) and works directly in `quinn`'s `rustls::ClientConfig`/`ServerConfig` (preserving Secure Enclave & TPM 2.0 keys).<br>2. **`tls13_provider()` drops `TLS13_AES_128_GCM_SHA256`** (`shaman-tls/src/lib.rs:28-31`). QUIC Initial packets (RFC 9001) use AES-128-GCM; #1067/#1070 must verify whether `quinn-proto`'s `QuicClientConfig`/`QuicServerConfig` requires `TLS13_AES_128_GCM_SHA256` in `CryptoProvider::cipher_suites` or derives Initial keys separately.<br>3. **`X25519MLKEM768` ClientHello size:** `1,184 B` (ML-KEM-768 ek) + `32 B` (X25519) + `32 B` (`hybrid_component` X25519) > `1,200 B` QUIC Initial MTU, producing a 2-datagram Initial flight (valid under RFC 9000, but affects amplification limits and NAT hole-punch timing). |

---

## 3. Serving Listener & Address Offering (#506, #507, #648)

### 3.1 Settings, Listener Binding, and IP Filtering

- **Serving Settings (`crates/shaman-protocol/src/lib.rs:2673-2687,3452-3465`, `crates/shaman-protocol/src/settings.rs:77-80,1040-1049`):**
  - `serving.enabled`: `false` (default)
  - `serving.listener`: `true` (default — clean zero-LAN-exposure switch when `false`)
  - `serving.port`: `7777` (default)
  - `serving.bindAddress`: `::` (`Ipv6Addr::UNSPECIFIED`, default)
  - `serving.relays`: `[]` (default)
- **TCP listener lifecycle (`src/serving.rs:1456-1516,1986-2048`):**
  - `bind_listener(requested)` (`:1986-2012`) binds a single `socket2` TCP socket (`set_only_v6(false)` for IPv6 dual-stack; `SO_REUSEADDR` on Unix; `listen(1024)`).
  - `ActiveServing` (`:366-377`) holds `listener: Option<ServingListener>`. Turning `serving.listener = false` stops only `ServingListener` and revokes listener-dialled connections (`stop_listening`, `:2032-2048`) while leaving Relay-carried Serving untouched.
  - **UDP co-location seam:** Binding a UDP/QUIC socket on `(bind_address, actual_tcp_port)` beside `ServingListener` works cleanly for fixed ports (default `7777`), but when `serving.port == 0` (used extensively in tests), TCP must bind first to obtain the OS-assigned port, then UDP must bind that exact port (with a small retry loop if another process holds the same UDP port).
- **Address enumeration and #648 link-local bug (`src/serving.rs:328-355`, `src/serving/pair_back.rs:66,1254-1267,1390-1409`):**
  - `offerable_ip(ip)` (`src/serving.rs:328-330`):
    ```rust
    pub(crate) fn offerable_ip(ip: std::net::IpAddr) -> bool {
        !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
    }
    ```
    It does **not** exclude IPv6 link-local (`fe80::/10`, `Ipv6Addr::is_unicast_link_local()`) or IPv4 link-local (`169.254.0.0/16`, `Ipv4Addr::is_link_local()`).
  - `machine_address(interface, port)` (`src/serving.rs:344-355`) explicitly builds `SocketAddrV6::new(address, port, 0, interface.index?)` for IPv6 link-local addresses — baking the **Serving machine's** interface index as the scope ID, which is meaningless on any remote dialer (#648).
  - `machine_addresses(port)` (`src/serving.rs:333-342`) calls `if_addrs::get_if_addrs()?`, filters `Interface::is_oper_up`, sorts (`sort_unstable`), and deduplicates.
  - `listened_ways(address, loopback)` (`src/serving/pair_back.rs:1390-1409`) calls `machine_addresses` when bound to an unspecified IP (retaining IPv4-only if bound to `0.0.0.0`) and truncates to `MOST_DIRECT_WAYS = 16` (`pair_back.rs:66`), or returns the single bound address if non-unspecified and `offerable_ip`.

### 3.2 Invite Issuance Surfaces & Per-IP Selection

| Surface | Primary source | How direct ways are chosen today |
| --- | --- | --- |
| **TUI `/serve` overlay** | `src/tui/serve_overlay.rs:283-296,903-950`, `src/server/serve.rs:100-133` | Calls `POST /v1/pairing/serving` (`prepare_serving`), receives `ServingPreparation { addresses }` once when `/serve` opens, lists every IP as a toggleable checkbox (`Choice.left_out`), and submits explicit `IssueInviteRequest { ways }` to `POST /v1/pairing/invites`. Never refreshes `addresses` while open. |
| **CLI `shaman serve invite`** | `src/cli.rs:135-179,201-229`, `src/server/serve.rs:279-360` | Already zero-per-IP-picking: sends `OfferInviteRequest { addresses: !no_addresses, relays }` to `POST /v1/pairing/invites/offered` (`offer_invite`), which calls `state.serving.own_addresses(&settings)` and issues all offerable addresses + chosen relays. |
| **Offer to pair back (ADR-0066)** | `src/serving/pair_back.rs:509-534` | `PairBack::offerable_ways()` calls `listened_ways` + `offered_relays` automatically when fulfilling an accepted offer. |
| **`shaman-client-model` & `shaman-desktop`** | `crates/shaman-client-model/src/events.rs:130`, `crates/shaman-desktop/src/settings.rs` | `shaman-client-model` receives `ManagedEvent::ServingListener(ListenerState)` from `/v1/events`. `shaman-desktop` only renders the `serving.*` settings rows in Settings (no `/serve` Invite picker UI exists in desktop yet). |

### 3.3 Interface Change Detection & `OFFERED_RELAYS_PATH` Publishing

- **Interface change detection today:** **None.** `if_addrs::get_if_addrs()` is called only synchronously on demand during `prepare_serving`, `offer_invite`, and `PairBack::offerable_ways`. There is no OS route/interface subscription (`SCDynamicStore` / netlink / `NotifyIpInterfaceChange`) and no periodic poll.
- **`OFFERED_RELAYS_PATH` publisher (`src/serving.rs:211,1591-1597,2746-2798`, `src/relays.rs:221,742`):**
  - `ServingController` owns `offered_relays: Arc<watch::Sender<Vec<String>>>` (`src/serving.rs:211`), updated by `ServingController::offer_relays` whenever `ServingLayer::publish` detects a change in served-through relays (`src/relays.rs:742`).
  - `tell_offered_relays` (`src/serving.rs:2746-2798`) handles `GET /v1/pairing/offered-relays`: verifies peer enrollment + protocol compatibility, subscribes to `offered_relays` and `pair_back.tellings()`, loops in `stream::unfold` with `tokio::select!`, serializes `OfferedRelays` as one JSON line (`\n`), and skips duplicate lines by comparing raw serialized bytes against `last`.
  - **Clean #507 extension seam:** Adding `offered_direct: Arc<watch::Sender<Vec<Way>>>` (or `Vec<SocketAddr>`) to `ServingController` — driven by `adopt_listener` (listener open/close/move) + a cross-platform interface-change watcher/poller whenever `serving.listener` is open — plugs directly into `tell_offered_relays`'s `tokio::select!`. When `serving.listener` is turned off, `offered_direct` publishes `[]` so peers immediately drop dead direct ways and fall back cleanly to Relays.

---

## 4. Thin Client & iOS Seams

### 4.1 Network Reachability & Foreground/Background Lifecycle

- **Reachability (`ios/ShamanUI/Sources/ShamanUI/NetworkPath.swift:6-18`, `AppFollower.swift:51-55`, `crates/shaman-thin-client/src/lib.rs:434-439`, `reach.rs:52-80`):**
  - `NetworkPath.changes()` wraps `NWPathMonitor()` in an `AsyncStream<Bool>` (`bufferingNewest(1)`) yielding only `path.status == .satisfied`.
  - `AppFollower` forwards every emission to `core.pathChanged(hasPath:)`:
    - `has_path == false`: sets `Network(false)`; `Reaching::send` short-circuits without dialing (`Unreached::NoNetwork`, `reach.rs:294-302`).
    - `has_path == true`: sets `Network(true)` and triggers `self.check()` (`lib.rs:434-439`).
  - **Gap for QUIC migration & mDNS:** Because `NetworkPath` collapses `NWPath` to a single `Bool`, the Rust core cannot distinguish Wi-Fi vs. cellular vs. VPN/wired, nor distinguish a genuine interface change (Wi-Fi → cellular where `status` stays `.satisfied`) from a duplicate callback. Passing a small UniFFI record (e.g., `NetworkPathSnapshot { has_path: bool, uses_wifi: bool, interface_signature: String }`) gives the Rust core an exact trigger for (a) QUIC UDP socket re-bind / path validation and (b) enabling/pausing LAN discovery when off Wi-Fi/Ethernet.
- **Foreground/background transitions (`AppFollower.swift:17-28,45-50`, `BackgroundTime.swift:28-54`, `crates/shaman-thin-client/src/lib.rs:334-347,695-700`, `reach.rs:372-393`):**
  - `cameToFront()` → `ThinClient::came_to_front()` → `self.check()` → `listing.check(check_deadline = 2s)` → `reach::check(...)` → `redeemer.check_connections(name, 2s)`: probes every standing connection with `GET /health` within 2s, keeps answering ones, drops/abandons dead ones, and fires `transport.say_try_now()` twice so SSE readers skip backoff and resume immediately.
  - `leftFront()` → `ThinClient::left_front()`: flushes drafts and aborts in-flight Relay logins, intentionally **not** closing Pairing connections so brief app switches keep streams warm. Meanwhile `BackgroundTime` holds a `UIApplication.beginBackgroundTask` lease only while `core.actsUnderWay()` is `true`.
  - `ThinClient` also subscribes to `redeemer.told_changes()` (`lib.rs:632-652`), calling `remotes.ask_ways_again(&name)` whenever `told_ways` (`lib.rs:784-788`, which inspects the full `stored.remote.ways` list — not just Relays!) changes.

### 4.2 Local Network Permission, `Info.plist`, and Link-Local Filtering

- **Xcode project & Info.plist (`ios/Shaman.xcodeproj/project.xcproj:54-64`, `ios/ShamanTests/InfoTests.swift:5-31`):**
  - The app target uses `GENERATE_INFOPLIST_FILE = YES` (no standalone `Info.plist`).
  - `INFOPLIST_KEY_NSLocalNetworkUsageDescription` is **already set** (`project.xcproj:58`): `"Shaman reaches the servers you pair this phone with on your network."`
  - `NSBonjourServices` is **not set**. Because `NSBonjourServices` is an array of service type strings (e.g., `["_shaman._udp", "_shaman._tcp"]`), Xcode's `INFOPLIST_KEY_*` build settings cannot cleanly represent an array; adding Bonjour browsing requires adding a minimal partial `ios/Shaman/Info.plist` referenced by `INFOPLIST_FILE` (merged with `GENERATE_INFOPLIST_FILE = YES`) and covering it in `InfoTests.swift`.
- **Permission prompt retry window (`crates/shaman-thin-client/src/lib.rs:140-141`, `pairing.rs:318-352`):**
  - Confirming an Invite retries dialing every `500 ms` for `8 s` (`pairing_keeps_dialling`) specifically so tapping "Allow" on iOS's first-time Local Network permission alert succeeds seamlessly.
- **Phone-side way filtering (`crates/shaman-thin-client/src/pairing.rs:472-474`, `reach.rs:399-424`):**
  - `pairing::dialled` already strips IPv6 link-local addresses (`is_unicast_link_local()`) on Invite confirmation and labels them `"not dialled from a phone"` on preview (`pairing.rs:179`).
  - `reach::only_local` (`reach.rs:399-424`) classifies a Remote as LAN-only when every dialled way is `Way::Direct` with a private/ULA/link-local IP (explicitly excluding loopback and CGNAT `100.64.0.0/10` Tailscale). Any new `Way::Host` variant will need handling here (e.g., `.local` or resolved private IP vs. public DNS).

### 4.3 UniFFI Bridge Patterns & `[profile.size]` Constraints

- **UniFFI setup (`crates/shaman-thin-client/Cargo.toml:48-51`, `src/lib.rs:95,524-529`):**
  - Pinned to `uniffi = "=0.32.2"` (`default-features = false`, proc-macro scaffolding, no `uniffi/tokio` feature — `ThinClient` owns a 2-thread Tokio runtime with `enable_all()`).
  - **Foreign callback pattern (ADR-0081):** `#[uniffi::export(with_foreign)] pub trait KeySigner: Send + Sync` (`crates/shaman-thin-client/src/identity.rs:33-41`), implemented in Swift by `EnclaveSigner` (`ios/ShamanUI/Sources/ShamanUI/IdentityKey.swift:83-112`) and wrapped into `shaman_pairing::signer::Signer` via `Crossed` (`identity.rs:67-79`).
  - **Subscription listener pattern:** `watch_*` methods accept `Arc<dyn *Listener>` (`#[uniffi::export(with_foreign)]`) and return `Arc<Subscription>`, adapted to `AsyncStream` in Swift (`LiveCore.swift:35-65`).
  - **Platform-agnostic rule (`ios/AGENTS.md:435-436`):** `cargo nextest run -p shaman-thin-client` runs on Linux, Windows, and macOS CI — no iOS-only crates or Apple bindings belong inside `crates/shaman-thin-client`. An iOS `NWBrowser` implementation therefore belongs in `ios/ShamanUI/` pushing discovered `(fingerprint, addr, port)` updates into `ThinClient` (mirroring `AppFollower` + `NetworkPath`), or behind an optional foreign `LanBrowser` trait (mirroring `KeySigner`).
- **`[profile.size]` & dependency footprint (`Cargo.toml:294-300`, `scripts/build-ios-core.sh:40-60,95-100`, `Cargo.lock`):**
  - Device builds (`aarch64-apple-ios`) compile `shaman-thin-client` as a `staticlib` (`libshaman_thin_client.a`) with `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, linked only against `Security`, `SystemConfiguration`, `CoreFoundation`, and `iconv` (zero C++/OpenSSL native deps; `flate2` uses pure-Rust `miniz_oxide` and `shaman-tls` uses `ring` + pure-Rust `libcrux-ml-kem`).
  - `Cargo.lock:4597-4636` already resolves `quinn 0.11.11` (`quinn-proto`, `quinn-udp`, inactive optional dep of `reqwest 0.12.28`) against the workspace's exact `rustls 0.23.43`, `ring 0.17.14`, `socket2 0.6.5`, and `tokio 1.54.1` — meaning QUIC adds **zero** duplicate TLS, crypto, or async-runtime stacks to the iOS static library. There is no hard numeric CI size gate today, so #1067/#1070 should measure the `[profile.size]` delta of `libshaman_thin_client.a` before committing.

---

## 5. `shaman-relay` & `shaman-relay-protocol` Seams (#505, ADR-0076, ADR-0090)

### 5.1 Wire Protocol & Version Negotiation (`crates/shaman-relay-protocol/src/lib.rs`)

- **Versioning (`:71-186`):** `SPOKEN = &[Version::Unstable(1)]`. `agree(offered, spoken)` chooses the highest shared `Version` or returns `Err(Side)` naming who is behind. Because [#505](https://github.com/jake-tucker/shaman/issues/505) (freezing `Stable(1)`) is held until #1064 completes, protocol changes can land cleanly before the v1 freeze (bumping `Unstable(1)` → `Unstable(2)` or freezing directly as `Stable(1)` once settled).
- **Framing & extensibility (`:52-68,209-426`):**
  - Transport today: WebSocket at `ENDPOINT_PATH = "/connect"` with required `Shaman-Server-Fingerprint` request header (`SERVER_FINGERPRINT_HEADER = "shaman-server-fingerprint"`, ADR-0090).
  - Control messages: JSON text frames bounded by `MAX_MESSAGE_LEN = 64 KiB`.
  - Both `ServerMessage` (`Hello`, `Proof`, `BeginLogin`, `Forget`, `Wait`, `Join { server }`, `Accept { join }`, `ListLogins`, `#[serde(other)] Unrecognized`) and `RelayMessage` (`Challenge { version, nonce, relay }`, `Proven { login }`, `LoginStarted`, `LoginDone`, `Forgotten`, `Waiting`, `Reach { join }`, `Joined`, `Logins`, `Refused`, `#[serde(other)] Unrecognized`) ignore unknown fields and unknown variants (verified by unit tests at `:501-611`).
  - Once `RelayMessage::Joined` is sent to both parties, the WebSocket switches permanently to opaque binary-frame forwarding (`connection.rs:849-937`).

### 5.2 Listener, TLS Hot-Reload, Configuration, and Forwarding (`crates/shaman-relay/src/`)

- **Configuration (`config.rs:67-235,411-417,609-671`):**
  - `ConfigFile` uses `#[serde(deny_unknown_fields)]` (`:213`) and has an exhaustive test macro `every_key!` (`:755-786`) validated against `docs/relay/shaman-relay.toml`.
  - `Listen` (`:411-417`) is mutually exclusive `Listen::Http(SocketAddr)` (behind a reverse proxy; trusts `trusted_proxies` for `X-Forwarded-For`) vs. `Listen::Https(SocketAddr, TlsFiles)` (serves TLS directly).
  - **Optional UDP/QUIC config seam:** Adding an optional UDP/QUIC setting (e.g., `listen_quic: Option<SocketAddr>` or `enable_quic: bool` sharing `listen_https`'s address and `TlsFiles`, plus an optional `public_quic_address` / UDP port if advertised separately) keeps `listen_http` reverse-proxy deployments 100% TCP-only when unset.
- **TLS & hot-reload (`tls.rs:168-281`):**
  - `tls::Certificate` (`:168-258`) loads PEM chain + key via `shaman_tls::https_provider()`, implements `rustls::server::ResolvesServerCert` over an `RwLock<Arc<CertifiedKey>>`, and reloads every 60s (`keep_reloading`, `:262-268`).
  - `tls::server_config` (`:273-281`) currently hardcodes `alpn_protocols = vec![b"http/1.1"]`.
  - **QUIC TLS seam:** A sibling `tls::quic_server_config(certificate: Arc<Certificate>)` (TLS 1.3 only, QUIC/H3 ALPN) can share the exact same `Arc<Certificate>` resolver, inheriting atomic certificate hot-reload for free. Note: in `Listen::Http` mode (behind a TCP-only reverse proxy), `shaman-relay` holds no TLS certificate unless explicitly configured — which naturally matches disabling QUIC unless TLS files are supplied (or using raw UDP only for stateless address reflection if ever desired).
- **Admission, caps, and `Joiner` (`lib.rs:730-885`, `listener.rs:40-108`, `connection.rs:50-198`, `joiner.rs:29-214`):**
  - `Capped<L>` (`listener.rs:40-108`) enforces `connections_at_once` (default `8192`) and `greeting_timeout` (`30s`) ahead of TLS/WebSocket; a QUIC listener can share the same `Arc<Semaphore>` (or dedicated UDP/QUIC budget) and enforce `greeting_timeout` before `Hello`/`Proof`.
  - `Relay` (`connection.rs:50-141`) holds `store`, `standing`, `holdings`, `idle`, `logins`, `joined`, `connection_log`, and `joiner: Joiner<Accepted>`.
  - **`Joiner<T>` (`joiner.rs:29-214`) is already generic over `T`**, and `Holdings` (`standing.rs`), `Joined` caps (`caps.rs`), `one_account` (`connection.rs:771-806`), and `ConnectionLog` (`connection_log.rs`) have **zero WebSocket coupling**.
  - Today `Channel<S>` (`connection.rs:1297-1365`) is generic over `Socket` (`Stream + Sink` of `axum::extract::ws::Message`). Extending the Relay to carry **opaque QUIC packets / datagrams** (ADR-0076's deeper end-to-end QUIC mode) fits cleanly alongside `Joiner<Accepted>` via:
    1. A second join kind (or `Accepted` enum: `Stream(Channel)` vs. `Datagram(...)` / `QuicSession`), keeping `one_account`, `Joined` caps, `Holdings::cut` (instant kill on Account lapse or operator login removal), and `ConnectionLog` accounting intact.
    2. Carrying opaque inner-QUIC packets as QUIC `DATAGRAM` frames (RFC 9221) over each Server's authenticated outer QUIC connection to the Relay (with a small routing prefix / join ID so one outer QUIC connection per Server can multiplex multiple peer joins without opening a new connection per join!), while keeping TCP WebSocket `/connect` as the permanent fallback.
- **Address reflection & NAT signaling seam:**
  - `forwarded::network_address` (`forwarded.rs:95-127`) strips `X-Forwarded-For` to a bare `IpAddr` (no port) for `ConnectionLog`. It cannot observe a client's UDP NAT port behind a TCP proxy.
  - True UDP reflexive address discovery therefore requires the client's **same** UDP socket (used for hole-punching / direct QUIC) to hit the Relay's UDP socket (either via QUIC `OBSERVED_ADDRESS` / a Relay message over a QUIC connection bound to that UDP socket, or a lightweight UDP probe on the Relay's UDP port).
  - NAT hole-punching signaling (exchanging candidate lists + punch timing between two Servers of the same Account) fits directly onto the existing authenticated Relay control channel (`ServerMessage` / `RelayMessage` over `Wait` / `Reach` or a new peer-signaling message), reusing `one_account` authorization so strangers can never probe or learn another Account's reflexive addresses.

### 5.3 Preserving ADR-0090 Per-Account Sharding

- **Current WebSocket sharding contract (`docs/adr/0090-...md`, `connection.rs:207,226-232,329-350`, `crates/shaman-pairing/src/relay/dial.rs:231-234`):**
  - Every Server sends `Shaman-Server-Fingerprint: <blake3-hex>` in the HTTP upgrade request to `/connect`, and the Relay verifies `named == fingerprint(&key)` before challenging (`connection.rs:329-350`).
  - A multi-process sharded Relay (e.g., Cloudflare Durable Objects) maps that fingerprint to its Account shard before upgrading, so all connections and joins for one Account stay in one process in memory.
- **Compatibility constraints for #1071:**
  1. **Control & HTTP/3 `/connect`:** If Relay QUIC runs HTTP/3 (e.g., WebTransport or Extended CONNECT / H3 streams), the client can carry the exact same `Shaman-Server-Fingerprint` HTTP header, preserving ADR-0090 unchanged. If raw QUIC is used instead of HTTP/3, pre-handshake routing at an L4/QUIC edge needs the fingerprint in TLS SNI (or an initial routing token/CID), and the Relay must still verify it against `Hello.key` identically to `connection.rs:329-350`.
  2. **NAT signaling:** Riding the existing Account-sharded control/waiting connection guarantees both Servers of an Account land on the same shard with zero cross-shard chatter.
  3. **UDP address reflection:** Completely stateless (reads packet source `SocketAddr`, returns it) — works on any edge/anycast node without touching the Account directory at all.
  4. **TCP-only / edge-sharded deployments:** Because platforms like Cloudflare Durable Objects currently terminate WebSockets over TCP rather than raw UDP/QUIC, UDP/QUIC on `shaman-relay` must remain **strictly optional** (advertised via `Alt-Svc` or `Challenge` / `Proven` fields per ADR-0076), with automatic silent fallback to WebSocket `/connect` when UDP/QUIC is unadvertised or blocked.
